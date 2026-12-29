//! Replacing the program at a start, and going back.
//!
//! The rules behind the order of the steps:
//! * There is always a working program under the usual name. Where the drive has hard links, the new version takes over the
//!   name in one step. On FAT there is a moment without it; a crash right then leaves the old version as "x.previous.exe",
//!   which puts itself back when it is started.
//! * What is about to happen is written down before it happens (`state::Change`).
//! * The new version counts as good only when its window has drawn something. Until then the old process waits, and takes over
//!   again if the new one ends or hangs.
//! * Closing a window gives up the shared name (`window_closed`), because the process itself may linger for seconds after that.
use crate::config::{Config, Names, Role, Step, role_of};
use crate::manifest::Version;
use crate::stage::{self, Staged};
use crate::state::{Change, Kept, State};
use crate::win::{self, Token, Waited};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

const TRIAL: &str = "--update-trial=";
const MAX_ATTEMPTS: u32 = 3;
/// Starts of a new version that did not get as far as its first picture.
const MAX_STARTS: u32 = 2;

/// What the window should tell the user after the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Updated {
        version: String,
        notes: Vec<String>,
    },
    /// The new version did not start; this one is running again.
    RolledBack {
        failed: String,
    },
}

/// What to do with this start of the program.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Continue(Option<Notice>),
    /// Another version has taken over.
    Exit,
}

/// Work for the time after the first picture.
struct After {
    config: Config,
    confirm: bool,
    clean: bool,
}

struct Session {
    /// Held while this process has or will have a window.
    window: Option<Token>,
    /// Name of the event the old version waits for.
    trial: Option<String>,
    after: Option<After>,
}

static SESSION: Mutex<Session> = Mutex::new(Session {
    window: None,
    trial: None,
    after: None,
});

fn session() -> MutexGuard<'static, Session> {
    SESSION.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number that the old version gave this start.
fn trial_of(arg: &OsStr) -> Option<&str> {
    let id = arg.to_str()?.strip_prefix(TRIAL)?;
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

fn event_name(config: &Config, id: &str) -> String {
    config.name(&format!("trial-{id}"))
}

pub fn at_start(config: &Config, args: &[OsString]) -> Start {
    let trial = args.iter().find_map(|a| trial_of(a));
    let (window, alone) = Token::join(&config.name("window"));
    {
        let mut session = session();
        session.window = window;
        // Even when this version itself cannot update: otherwise the old one would end it.
        session.trial = trial.map(|id| event_name(config, id));
    }
    if config.hands_off() {
        return Start::Continue(None);
    }
    let Ok(state) = State::load(config) else {
        return Start::Continue(None);
    };
    if role_of(&config.exe) != Role::Program {
        return started_by_hand(config, &state, alone, args);
    }
    let start = Starting {
        config,
        names: Names::of(&config.exe),
        args,
        child: trial.is_some(),
        alone,
    };
    if let Some(change) = state.change(&config.exe) {
        if change.to == config.version {
            return start.as_new(change);
        }
        match start.as_old(change) {
            Settled::Done(notice) => return Start::Continue(notice),
            Settled::TryAgain => {}
        }
    } else if state.install(&config.exe).is_some_and(|i| i.leftovers) {
        after(config, |a| a.clean = true);
    }
    if alone && !start.child && stage::is_staged(config) && config.check_place().is_ok() {
        // It may have been changed above.
        let state = State::load(config).unwrap_or(state);
        if let Some(start) = start.switch(&state) {
            return start;
        }
    }
    Start::Continue(None)
}

/// The window has drawn its first picture: the version works.
pub fn first_frame() -> Option<JoinHandle<()>> {
    let (trial, after) = {
        let mut session = session();
        (session.trial.take(), session.after.take())
    };
    if let Some(name) = trial {
        win::signal(&name);
    }
    let after = after?;
    std::thread::Builder::new()
        .name("update-after".into())
        .spawn(move || after.run())
        .ok()
}

/// The window is closed. From now on another start may replace the program, however long this process still takes.
pub fn window_closed() {
    session().window = None;
}

fn after(config: &Config, set: impl FnOnce(&mut After)) {
    let mut session = session();
    set(session.after.get_or_insert_with(|| After {
        config: config.clone(),
        confirm: false,
        clean: false,
    }));
}

impl After {
    fn run(self) {
        if self.confirm {
            (self.config.reached)(Step::Confirming);
            // A full disk or a virus scanner may be in the way for a moment. If it never works, the next start tries again.
            for _ in 0..5 {
                if self.confirm().is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        } else if self.clean {
            clean(&self.config);
        }
        let done = Kept::Staged
            .read(&self.config)
            .is_none_or(|m| m.version <= self.config.version);
        if done {
            stage::discard(&self.config);
        }
    }

    fn confirm(&self) -> io::Result<()> {
        let own = self.config.version;
        State::update(&self.config, |state| {
            let install = state.install_mut(&self.config.exe);
            // The previous version stays until the next start, in case the new one has other faults.
            install.leftovers |= install.change.is_some();
            if let Some(change) = install.change.take()
                && change.to != own
            {
                // Published under a wrong number. Without this it would be installed again and again.
                state.refuse(change.to);
            }
        })
    }
}

/// Remove what is left of an update that is over.
fn clean(config: &Config) -> bool {
    let names = Names::of(&config.exe);
    let gone = [&names.previous, &names.new].map(|p| win::remove(p).is_ok());
    gone == [true; 2]
        && State::update(config, |s| s.install_mut(&config.exe).leftovers = false).is_ok()
}

enum Settled {
    Done(Option<Notice>),
    /// The change was interrupted before anything was replaced.
    TryAgain,
}

struct Starting<'a> {
    config: &'a Config,
    names: Names,
    args: &'a [OsString],
    /// Started by the old version, which is waiting.
    child: bool,
    /// No other window.
    alone: bool,
}

impl Starting<'_> {
    fn reached(&self, step: Step) {
        (self.config.reached)(step);
    }

    fn update(&self, change: impl FnOnce(&mut State)) -> io::Result<()> {
        State::update(self.config, change)
    }

    /// This is the new version and has not been confirmed yet.
    fn as_new(&self, change: &Change) -> Start {
        let config = self.config;
        if self.alone && !self.child && (change.undo || change.starts >= MAX_STARTS) {
            if let Some(start) = self.go_back_from_new(change) {
                return start;
            }
            // The old version is gone, so this one has to do.
        } else if self.alone || self.child {
            // If this cannot be written, the start is just not counted.
            let _ = self.update(|s| {
                if let Some(c) = &mut s.install_mut(&config.exe).change {
                    c.starts = c.starts.saturating_add(1);
                }
            });
            self.reached(Step::Counted);
        }
        after(config, |a| a.confirm = true);
        let notes = Kept::Staged
            .read(config)
            .filter(|m| m.version == config.version)
            .map(|m| m.notes)
            .unwrap_or_default();
        let version = config.version.to_string();
        Start::Continue(Some(Notice::Updated { version, notes }))
    }

    /// This is not the version that should be here by now.
    fn as_old(&self, change: &Change) -> Settled {
        let config = self.config;
        if self.child {
            // Published under a wrong number; `confirm` takes care of it.
            after(config, |a| a.confirm = true);
            return Settled::Done(None);
        }
        if !self.alone {
            return Settled::Done(None);
        }
        let gone = [&self.names.previous, &self.names.new].map(|p| win::remove(p).is_ok());
        let gone = gone == [true; 2];
        let interrupted = change.from == config.version && !change.undo;
        if interrupted && change.attempts < MAX_ATTEMPTS {
            return if gone {
                Settled::TryAgain
            } else {
                Settled::Done(None)
            };
        }
        let settled = self.update(|s| {
            if interrupted || change.undo {
                s.refuse(change.to);
            }
            let install = s.install_mut(&config.exe);
            install.change = None;
            install.leftovers = !gone;
        });
        if change.undo && change.from == config.version && settled.is_ok() {
            stage::discard(config);
            return Settled::Done(Some(rolled_back(change.to)));
        }
        Settled::Done(None)
    }

    /// Put the downloaded version in the place of this one and start it. `None`: go on as if nothing had been.
    fn switch(&self, state: &State) -> Option<Start> {
        let config = self.config;
        if !win::may_replace(&config.exe) || stage::foreign_file(config, state).is_some() {
            return None;
        }
        // Reads the whole program, hence last.
        let staged = stage::open_staged(config, state)?;
        let to = staged.manifest.version;
        if !config.wanted() && state.asked != Some(to) {
            return None;
        }
        // Not foreign, so they are ours. They are still in use when an older process has not ended yet.
        win::remove(&self.names.previous).ok()?;
        win::remove(&self.names.new).ok()?;
        let attempts = state
            .change(&config.exe)
            .filter(|c| c.to == to)
            .map_or(0, |c| c.attempts);
        self.update(|s| {
            let install = s.install_mut(&config.exe);
            install.leftovers = false;
            install.change = Some(Change {
                from: config.version,
                to,
                attempts: attempts + 1,
                starts: 0,
                undo: false,
            });
        })
        .ok()?;
        self.reached(Step::Noted);
        let replaced = self.copy_next_to_program(staged).and_then(|new| {
            exchange(config, &new, &self.names.exe, &self.names.previous).map(|()| new)
        });
        let Ok(new) = replaced else {
            // `exchange` leaves this version in its place. What cannot be removed now is removed at the next start.
            let _ = win::remove(&self.names.new);
            return None;
        };
        self.reached(Step::Replaced);
        Some(self.try_out(new, to))
    }

    /// The result cannot be changed by anybody while it is open, and its content has been checked after that began.
    fn copy_next_to_program(&self, mut staged: Staged) -> io::Result<File> {
        let path = &self.names.new;
        let mut new = win::create(path, true, false)?;
        self.reached(Step::Created);
        io::Seek::rewind(&mut staged.file)?;
        io::copy(&mut staged.file, &mut new)?;
        new.sync_all()?;
        // Windows does not start a file that is open for writing.
        drop(new);
        let mut new = win::patiently(|| win::hold(path, true))?;
        let (sha256, size) = win::digest(&mut new)?;
        if size != staged.manifest.size || sha256 != staged.manifest.sha256 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.reached(Step::Copied);
        Ok(new)
    }

    /// Start the new version and wait for its first picture. `new` keeps the file as it was checked until it runs.
    fn try_out(&self, new: File, to: Version) -> Start {
        let config = self.config;
        let trial = win::nonce()
            .ok()
            .and_then(|id| Some((Token::alone(&event_name(config, &id))?, id)));
        if let Some((event, id)) = trial
            && let Ok(mut child) = win::patiently(|| self.start_program(Some(&id)))
        {
            drop(new);
            self.reached(Step::Started);
            if win::wait_for(&event, &child, config.trial) == Waited::Signalled {
                window_closed();
                return Start::Exit;
            }
            end(&mut child);
            // In the very last moment.
            if win::is_signalled(&event) && self.start_program(None).is_ok() {
                window_closed();
                return Start::Exit;
            }
        } else {
            drop(new);
        }
        self.go_back_from_old(to);
        Start::Continue(Some(rolled_back(to)))
    }

    fn start_program(&self, trial: Option<&str>) -> io::Result<Child> {
        let child = Command::new(&self.names.exe)
            .args(self.args.iter().filter(|a| trial_of(a).is_none()))
            .args(trial.map(|id| format!("{TRIAL}{id}")))
            .spawn()?;
        win::allow_foreground(child.id());
        Ok(child)
    }

    fn note_undo(&self, to: Version) {
        // Without the note the files are still put back, only the version might be tried once more.
        let _ = self.update(|s| {
            s.refuse(to);
            if let Some(change) = &mut s.install_mut(&self.names.exe).change {
                change.undo = true;
            }
        });
        self.reached(Step::UndoNoted);
    }

    /// The new version has failed and its process is gone. This process, the old version, goes on as the window.
    fn go_back_from_old(&self, to: Version) {
        self.note_undo(to);
        stage::discard(self.config);
        if self.put_back(true).is_err() {
            // The note stays, so that whichever version starts next tries again.
            return;
        }
        self.reached(Step::Restored);
        let gone = win::remove(&self.names.new).is_ok();
        let _ = self.update(|s| {
            let install = s.install_mut(&self.names.exe);
            install.change = None;
            install.leftovers = !gone;
        });
    }

    /// This is the new version, and it has failed before. The old one shows the message and tidies up.
    fn go_back_from_new(&self, change: &Change) -> Option<Start> {
        self.names.previous.exists().then_some(())?;
        self.note_undo(change.to);
        self.put_back(false).ok()?;
        self.reached(Step::Restored);
        window_closed();
        self.start_program(None).ok()?;
        Some(Start::Exit)
    }

    /// Bring the previous version back to its name. `directly`: the version there is not running.
    fn put_back(&self, directly: bool) -> io::Result<()> {
        let Names { exe, previous, new } = &self.names;
        let old = win::patiently(|| win::hold(previous, true))?;
        if directly && win::patiently(|| win::rename(&old, exe, true)).is_ok() {
            return Ok(());
        }
        // Another window runs it, or this process does: it needs a name as long as it is running.
        win::remove(new)?;
        exchange(self.config, &old, exe, new)
    }
}

fn rolled_back(failed: Version) -> Notice {
    Notice::RolledBack {
        failed: failed.to_string(),
    }
}

/// Let `source` take over the name `exe`, whose current file gets the name `aside`. When this fails, everything is as before.
fn exchange(config: &Config, source: &File, exe: &Path, aside: &Path) -> io::Result<()> {
    if config.links && std::fs::hard_link(exe, aside).is_ok() {
        (config.reached)(Step::Linked);
        if win::patiently(|| win::rename(source, exe, true)).is_ok() {
            return Ok(());
        }
        win::remove(aside)?;
    }
    win::patiently(|| win::rename_path(exe, aside, false))?;
    (config.reached)(Step::MovedAway);
    let moved = win::patiently(|| win::rename(source, exe, false));
    if moved.is_err() && win::patiently(|| win::rename_path(aside, exe, false)).is_err() {
        // Somebody holds the file; a copy will do.
        std::fs::copy(aside, exe)?;
    }
    moved
}

/// End a process that has not shown a window and therefore cannot have begun anything.
fn end(child: &mut Child) {
    let _ = child.kill();
    for _ in 0..100 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// "x.previous.exe" or "x.new.exe". Normally just another copy of the program. While a change is unfinished it means that
/// "x.exe" is missing or does not work.
fn started_by_hand(config: &Config, state: &State, alone: bool, args: &[OsString]) -> Start {
    let names = Names::of_copy(&config.exe);
    let missing = !names.exe.exists();
    let previous = role_of(&config.exe) == Role::Previous;
    let Some(change) = state.change(&names.exe).filter(|_| alone) else {
        return Start::Continue(None);
    };
    let start = Starting {
        config,
        names,
        args,
        child: false,
        alone,
    };
    let done = if missing {
        win::rename_path(&config.exe, &start.names.exe, false)
    } else if previous {
        start.note_undo(change.to);
        start.put_back(true)
    } else {
        return Start::Continue(None);
    };
    if done.is_ok() {
        window_closed();
        if start.start_program(None).is_ok() {
            return Start::Exit;
        }
    }
    Start::Continue(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::tests::World;
    use std::time::Instant;

    #[test]
    fn number_of_a_trial() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(trial_of(format!("{TRIAL}{id}").as_ref()), Some(id));
        for other in ["", id, TRIAL, "--update-trial=..\\x", "--update-trial"] {
            assert_eq!(trial_of(other.as_ref()), None, "{other}");
        }
    }

    /// cargo test --release -p fx_update -- --ignored --nocapture cost
    #[test]
    #[ignore = "measurement"]
    fn cost_of_a_normal_start() {
        let w = World::new();
        let measure = |what: &str| {
            let mut times: Vec<_> = (0..200)
                .map(|_| {
                    let start = Instant::now();
                    let config = Config {
                        dir: w.config.dir.clone(),
                        scope: w.config.scope.clone(),
                        ..Config::of_this_program()
                    };
                    assert_eq!(at_start(&config, &[]), Start::Continue(None));
                    let time = start.elapsed();
                    window_closed();
                    time
                })
                .collect();
            times.sort_unstable();
            println!("{what}: median {:?}, slowest {:?}", times[100], times[199]);
        };
        measure("without any state");
        State::update(&w.config, |s| s.tried = 1).unwrap();
        measure("with a state");
    }
}
