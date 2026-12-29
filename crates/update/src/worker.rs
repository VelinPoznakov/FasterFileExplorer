//! The thread that looks for a new version once a day, and what the settings show about it.
use crate::config::{Config, Inactive};
use crate::http::Fetch;
use crate::manifest::Version;
use crate::network;
use crate::stage::{self, Look, Obstacle, Outcome, Permission};
use crate::state::{State, now};
use fx_core::cancel::CancelToken;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The waiting is looked after this often, because it does not go on while the PC sleeps.
const LONGEST_WAIT: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing known yet.
    Idle,
    Checking,
    Downloading {
        version: Version,
        percent: u8,
    },
    Done(Outcome),
}

/// The one message that is worth interrupting the user for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByHand {
    pub version: Version,
    pub obstacle: Obstacle,
}

struct Report {
    status: Status,
    /// Last successful check, in seconds since 1970; 0 = never.
    checked: u64,
    news: Option<ByHand>,
}

struct Shared {
    report: Mutex<Report>,
    automatic: AtomicBool,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn report(&self) -> MutexGuard<'_, Report> {
        self.report.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn show(&self, status: Status) {
        let mut report = self.report();
        if report.status != status {
            report.status = status;
            drop(report);
            (self.wake)();
        }
    }
    fn automatic(&self) -> bool {
        self.automatic.load(Ordering::Acquire)
    }
}

enum Command {
    CheckNow,
    DownloadNow,
    /// Automatic updates were switched on or off.
    Switched,
}

/// Lives in the window. Dropping it stops everything, without waiting for it.
pub struct Updater {
    config: Arc<Config>,
    fetch: Arc<dyn Fetch>,
    metered: fn() -> bool,
    shared: Arc<Shared>,
    /// Of the thread, which exists only once there is something to do.
    commands: Option<Sender<Command>>,
    cancel: Arc<Mutex<CancelToken>>,
}

impl Updater {
    /// `automatic`: look by itself, some time after the start. Otherwise nothing at all happens without a click.
    pub fn new(automatic: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let fetch = Arc::new(Config::client());
        let config = Config::of_this_program();
        Self::with(config, fetch, network::is_metered, automatic, wake)
    }

    pub fn with(
        config: Config,
        fetch: Arc<dyn Fetch>,
        metered: fn() -> bool,
        automatic: bool,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let status = match config.inactive {
            Some(why) => Status::Done(Outcome::Unavailable(why)),
            None => Status::Idle,
        };
        let mut updater = Self {
            config: Arc::new(config),
            fetch,
            metered,
            shared: Arc::new(Shared {
                report: Mutex::new(Report {
                    status,
                    checked: 0,
                    news: None,
                }),
                automatic: AtomicBool::new(automatic),
                wake: Box::new(wake),
            }),
            commands: None,
            cancel: Arc::default(),
        };
        if automatic {
            updater.start(updater.config.first_check);
        }
        updater
    }

    pub fn inactive(&self) -> Option<Inactive> {
        self.config.inactive
    }
    pub fn status(&self) -> Status {
        self.shared.report().status.clone()
    }
    /// Seconds since 1970.
    pub fn last_checked(&self) -> Option<u64> {
        Some(self.shared.report().checked).filter(|t| *t > 0)
    }
    pub fn take_news(&self) -> Option<ByHand> {
        self.shared.report().news.take()
    }

    pub fn check_now(&mut self) {
        self.send(Command::CheckNow);
    }
    /// Also on a metered connection.
    pub fn download_now(&mut self) {
        self.send(Command::DownloadNow);
    }
    /// Switched off: whatever is going on is stopped and a downloaded version is deleted.
    pub fn set_automatic(&mut self, on: bool) {
        if self.shared.automatic.swap(on, Ordering::AcqRel) != on {
            if !on {
                self.cancel_current();
            }
            self.send(Command::Switched);
        }
    }

    fn cancel_current(&self) {
        let mut cancel = self.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *cancel).cancel();
    }

    fn send(&mut self, command: Command) {
        if self.config.inactive.is_some() {
            return;
        }
        if self.commands.is_none() {
            self.start(LONGEST_WAIT);
        }
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn start(&mut self, first: Duration) {
        if self.config.inactive.is_some() {
            return;
        }
        let (commands, receiver) = channel();
        let thread = Thread {
            config: self.config.clone(),
            fetch: self.fetch.clone(),
            metered: self.metered,
            shared: self.shared.clone(),
            cancel: self.cancel.clone(),
        };
        // Without the thread there are no updates, but everything else works.
        let started = std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || thread.run(&receiver, first));
        self.commands = started.ok().map(|_| commands);
    }
}

impl Drop for Updater {
    fn drop(&mut self) {
        self.cancel_current();
    }
}

struct Thread {
    config: Arc<Config>,
    fetch: Arc<dyn Fetch>,
    metered: fn() -> bool,
    shared: Arc<Shared>,
    cancel: Arc<Mutex<CancelToken>>,
}

impl Thread {
    fn run(&self, commands: &Receiver<Command>, first: Duration) {
        let mut wait = first;
        loop {
            match commands.recv_timeout(wait) {
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => self.look_if_due(),
                Ok(Command::CheckNow) if self.shared.automatic() => {
                    self.look(true, Permission::Unmetered);
                }
                Ok(Command::CheckNow) => {
                    self.look(true, Permission::Nothing);
                }
                Ok(Command::DownloadNow) => {
                    if let Outcome::Ready(version) = self.look(false, Permission::Everything) {
                        // Only matters when automatic updates are off; then the user can click again.
                        let _ = State::update(&self.config, |s| s.asked = Some(version));
                    }
                }
                Ok(Command::Switched) if self.shared.automatic() => self.look_if_due(),
                Ok(Command::Switched) => {
                    let _ = State::update(&self.config, |s| s.asked = None);
                    stage::discard(&self.config);
                    self.shared.show(Status::Idle);
                }
            }
            wait = self.next_wait();
        }
    }

    /// Clicks are always served; without them nothing happens while automatic updates are off.
    fn next_wait(&self) -> Duration {
        let due = State::load(&self.config).map_or(LONGEST_WAIT.as_secs(), |s| s.due_in(now()));
        // Not at once, even if the state cannot be written.
        Duration::from_secs(due).clamp(Duration::from_secs(60), LONGEST_WAIT)
    }

    fn look_if_due(&self) {
        if !self.shared.automatic() {
            return;
        }
        let Ok(state) = State::load(&self.config) else {
            return;
        };
        if state.due_in(now()) == 0 {
            self.look(true, Permission::Unmetered);
            return;
        }
        // Not due, but there may be something to say or to finish.
        let waiting = |status: &Status| matches!(status, Status::Done(Outcome::Available { .. }));
        let status = self.shared.report().status.clone();
        if status != Status::Idle && !waiting(&status) {
            return;
        }
        let outcome = self.look(false, Permission::Nothing);
        if waiting(&Status::Done(outcome)) && !state.failed && !(self.metered)() {
            self.look(false, Permission::Unmetered);
        }
    }

    fn look(&self, ask: bool, permission: Permission) -> Outcome {
        let cancel = self
            .cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if ask {
            self.shared.show(Status::Checking);
        }
        let look = Look {
            config: &self.config,
            fetch: &*self.fetch,
            metered: &self.metered,
            cancel: &cancel,
            progress: &|version, done, all| {
                let percent = (done.min(all) * 100 / all.max(1)) as u8;
                self.shared.show(Status::Downloading { version, percent });
            },
        };
        let outcome = if ask {
            look.check_and_stage(permission)
        } else {
            look.resume(permission)
        };
        self.tell(&outcome);
        if let Ok(state) = State::load(&self.config) {
            self.shared.report().checked = state.checked;
        }
        self.shared.show(match outcome.clone() {
            Outcome::Cancelled => Status::Idle,
            outcome => Status::Done(outcome),
        });
        outcome
    }

    /// Once per version, and only what the user can do something about.
    fn tell(&self, outcome: &Outcome) {
        let Outcome::ByHand(version, obstacle) = outcome else {
            return;
        };
        let news = State::update(&self.config, |s| s.told.replace(*version) != Some(*version));
        if news.unwrap_or(false) {
            self.shared.report().news = Some(ByHand {
                version: *version,
                obstacle: obstacle.clone(),
            });
            (self.shared.wake)();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::tests::World;
    use std::time::Instant;

    fn updater(w: &World, metered: fn() -> bool, automatic: bool) -> Updater {
        let mut config = w.config.clone();
        config.first_check = Duration::from_millis(50);
        Updater::with(
            config,
            Arc::new(w.server.client()),
            metered,
            automatic,
            || (),
        )
    }

    fn wait(u: &Updater, wanted: impl Fn(&Status) -> bool) {
        let start = Instant::now();
        while !wanted(&u.status()) {
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "{:?}",
                u.status()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    const V3: Version = Version(0, 3, 0);
    const READY: Status = Status::Done(Outcome::Ready(V3));

    #[test]
    fn looks_by_itself_once() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        let u = updater(&w, || false, true);
        assert_eq!((u.status(), u.last_checked()), (Status::Idle, None));
        wait(&u, |s| *s == READY);
        assert!(u.last_checked().is_some());
        assert_eq!(w.asked_for().len(), 2);
        // Another window knows without asking again.
        let other = updater(&w, || false, true);
        wait(&other, |s| *s == READY);
        assert_eq!(w.asked_for().len(), 2);
    }

    #[test]
    fn off_means_off() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        let mut u = updater(&w, || false, false);
        std::thread::sleep(Duration::from_millis(300));
        assert!(u.commands.is_none() && w.asked_for().is_empty() && !w.config.dir.exists());
        // A click asks, but does not download.
        u.check_now();
        wait(&u, |s| matches!(s, Status::Done(Outcome::Available { .. })));
        assert_eq!(w.asked_for().len(), 1);
        u.download_now();
        wait(&u, |s| *s == READY);
        let start = Instant::now();
        while State::load(&w.config).unwrap().asked != Some(V3) {
            assert!(start.elapsed() < Duration::from_secs(120));
        }
    }

    #[test]
    fn switching_off_forgets_the_download() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        let mut u = updater(&w, || false, true);
        wait(&u, |s| *s == READY);
        u.set_automatic(false);
        wait(&u, |s| *s == Status::Idle);
        assert!(!w.config.dir.join("staged.exe").exists());
        assert!(!w.config.dir.join("staged.json").exists());
        let asked = w.asked_for().len();
        u.set_automatic(true);
        wait(&u, |s| *s == READY);
        // Not due yet, so only the program was fetched again.
        assert_eq!(w.asked_for().len(), asked + 1);
    }

    #[test]
    fn metered_connection_waits_for_a_click() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        let mut u = updater(&w, || true, true);
        wait(&u, |s| matches!(s, Status::Done(Outcome::Available { .. })));
        assert_eq!(w.asked_for(), ["/update.json"]);
        u.download_now();
        wait(&u, |s| *s == READY);
    }

    #[test]
    fn tells_only_once() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        std::fs::write(w.config.exe.with_file_name("X.new.exe"), "mine").unwrap();
        let by_hand = |s: &Status| matches!(s, Status::Done(Outcome::ByHand(..)));
        let u = updater(&w, || false, true);
        wait(&u, by_hand);
        assert_eq!(u.take_news().unwrap().version, V3);
        assert_eq!(u.take_news(), None);
        let other = updater(&w, || false, true);
        wait(&other, by_hand);
        assert_eq!(other.take_news(), None);
    }

    #[test]
    fn failures_are_quiet_and_rare() {
        let w = World::new();
        let u = updater(&w, || false, true);
        wait(&u, |s| matches!(s, Status::Done(Outcome::Failed(_))));
        assert_eq!(u.take_news(), None);
        let other = updater(&w, || false, true);
        wait(&other, |s| matches!(s, Status::Done(_)));
        assert_eq!(w.asked_for().len(), 1);
    }
}
