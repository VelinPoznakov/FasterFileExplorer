use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use system::{Session, Stop, is_missing};

#[cfg_attr(windows, path = "watch/windows.rs")]
#[cfg_attr(target_os = "macos", path = "watch/macos.rs")]
mod system;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEvent {
    /// Coalesced (about 100 ms window, but at most 500 ms late under a constant stream of changes).
    /// Leaf names that were created, removed, renamed or modified: the UI re-stats just these.
    Changed(Vec<OsString>),
    /// Too much happened: re-list the folder.
    Overflow,
    /// The folder itself is gone (deleted, renamed away, drive removed).
    Gone,
}

/// Non-recursive watcher on one folder. Dropping it stops the thread and releases the folder promptly; it must never
/// prevent the folder from being renamed or deleted.
pub struct DirWatcher {
    path: PathBuf,
    stop: Arc<Stop>,
    /// Disconnected when the thread has released everything.
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl DirWatcher {
    /// Changes made after this returns are reported. `on_event` is called on the watcher's own thread; after `Gone`
    /// there are no more events.
    pub fn new(path: &Path, on_event: impl Fn(WatchEvent) + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(Stop::new()?);
        let (ready_tx, ready) = bounded(1);
        let (done_tx, done) = bounded::<()>(0);
        let worker = Worker {
            path: path.to_path_buf(),
            stop: stop.clone(),
            on_event: Box::new(on_event),
        };
        // The first request is made on the thread as well: Windows cancels requests whose thread has ended.
        let thread = std::thread::Builder::new()
            .name("fx-watch".into())
            .spawn(move || {
                let _done = done_tx;
                worker.run(&ready_tx);
            })?;
        ready
            .recv()
            .unwrap_or_else(|_| Err(io::Error::other("the watcher thread ended unexpectedly")))?;
        Ok(Self {
            path: path.to_path_buf(),
            stop,
            done,
            thread: Some(thread),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop.signal();
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Dropped from inside `on_event`: the thread ends as soon as the callback returns.
        if thread.thread().id() == std::thread::current().id() {
            return;
        }
        // A dead network server can delay the cancellation. The thread owns all it needs, so it may finish on its own.
        if self.done.recv_timeout(Duration::from_millis(250)) == Err(RecvTimeoutError::Disconnected)
        {
            let _ = thread.join();
        }
    }
}

const QUIET: Duration = Duration::from_millis(100);
const MAX_DELAY: Duration = Duration::from_millis(500);
/// Beyond this a new listing is cheaper than looking at each item.
const MAX_NAMES: usize = 1000;
/// How often to look whether the folder still exists on file systems without opportunistic locks.
const POLL: Duration = Duration::from_secs(2);
/// Time for a pending rename or deletion to go through after we have let go of the folder.
const YIELD: Duration = Duration::from_millis(50);
const REOPEN_ATTEMPTS: u32 = 5;

#[derive(Default)]
struct Pending {
    names: Vec<OsString>,
    seen: HashSet<OsString>,
    overflow: bool,
    /// First and latest change.
    span: Option<(Instant, Instant)>,
}

impl Pending {
    fn touch(&mut self) {
        let now = Instant::now();
        self.span = Some((self.span.map_or(now, |s| s.0), now));
    }

    fn overflow(&mut self) {
        *self = Self {
            overflow: true,
            span: self.span,
            ..Self::default()
        };
        self.touch();
    }

    fn add(&mut self, name: OsString) {
        self.touch();
        if self.overflow || !self.seen.insert(name.clone()) {
            return;
        }
        self.names.push(name);
        if self.names.len() > MAX_NAMES {
            self.overflow();
        }
    }

    fn due(&self) -> Option<Instant> {
        self.span
            .map(|(first, latest)| (latest + QUIET).min(first + MAX_DELAY))
    }

    fn take(&mut self) -> WatchEvent {
        let all = std::mem::take(self);
        if all.overflow {
            WatchEvent::Overflow
        } else {
            WatchEvent::Changed(all.names)
        }
    }
}

struct Worker {
    path: PathBuf,
    stop: Arc<Stop>,
    on_event: Box<dyn Fn(WatchEvent) + Send>,
}

enum End {
    Stop,
    /// Somebody wants to rename or delete the folder or a parent: let go of it, then look what became of it.
    Yield,
    /// The file system reported an error.
    Failed,
}

impl Worker {
    fn run(&self, ready: &Sender<io::Result<()>>) {
        let mut session = match Session::open(&self.path) {
            Ok(s) => s,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        let _ = ready.send(Ok(()));
        let mut failures = 0;
        loop {
            let started = Instant::now();
            let end = session.run(self);
            drop(session);
            match end {
                End::Stop => return,
                End::Yield => {}
                End::Failed => {
                    // A server which accepts the request and then fails it right away must not keep us busy forever.
                    failures = if started.elapsed() > Duration::from_secs(60) {
                        1
                    } else {
                        failures + 1
                    };
                    if failures > 3 {
                        (self.on_event)(WatchEvent::Gone);
                        return;
                    }
                }
            }
            match self.reopen() {
                Some(Ok(s)) => session = s,
                Some(Err(_)) => {
                    (self.on_event)(WatchEvent::Gone);
                    return;
                }
                None => return,
            }
            // Nobody was watching for a moment.
            (self.on_event)(WatchEvent::Overflow);
        }
    }

    /// `None` = stopped meanwhile.
    fn reopen(&self) -> Option<io::Result<Session>> {
        for attempt in 0.. {
            if self.stop.wait(YIELD * (1 << attempt)) {
                return None;
            }
            match Session::open(&self.path) {
                // For instance "access denied" while a deletion is still pending.
                Err(e) if attempt + 1 < REOPEN_ATTEMPTS && !is_missing(&e) => {}
                result => return Some(result),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests;
