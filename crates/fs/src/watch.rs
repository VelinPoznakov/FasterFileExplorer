use crate::list;
use crate::overlapped::{Request, event};
use crate::win::{self, Handle, is_win32};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND, ERROR_NOTIFY_ENUM_DIR, ERROR_PATH_NOT_FOUND,
    WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    ReadDirectoryChangesW,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_HANDLE, OPLOCK_LEVEL_CACHE_READ,
    REQUEST_OPLOCK_CURRENT_VERSION, REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_INPUT_FLAG_ACK,
    REQUEST_OPLOCK_INPUT_FLAG_REQUEST, REQUEST_OPLOCK_OUTPUT_BUFFER,
};
use windows::Win32::System::Threading::{SetEvent, WaitForMultipleObjects};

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

/// Non-recursive watcher on one folder (ReadDirectoryChangesW). Dropping it stops the thread and closes the handle
/// promptly; it must never prevent the folder from being renamed or deleted (open with full sharing).
///
/// An open handle normally keeps every *parent* folder from being renamed, too. Therefore the watcher holds an
/// opportunistic lock: the file system announces such an operation and lets it wait until the handle is closed.
pub struct DirWatcher {
    path: PathBuf,
    stop: Arc<Handle>,
    /// Disconnected when the thread has released everything.
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl DirWatcher {
    /// Changes made after this returns are reported. `on_event` is called on the watcher's own thread; after `Gone`
    /// there are no more events.
    pub fn new(path: &Path, on_event: impl Fn(WatchEvent) + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(event()?);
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
        // SAFETY: the event handle is alive. This cannot fail for a valid event.
        let _ = unsafe { SetEvent(self.stop.raw()) };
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
    stop: Arc<Handle>,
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
            if self.wait_stop(YIELD * (1 << attempt)) {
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

    fn wait_stop(&self, time: Duration) -> bool {
        // SAFETY: the event handle is alive.
        unsafe {
            WaitForMultipleObjects(&[self.stop.raw()], false, time.as_millis() as u32)
                != WAIT_TIMEOUT
        }
    }
}

fn is_missing(e: &io::Error) -> bool {
    is_win32(
        e,
        &[
            ERROR_FILE_NOT_FOUND,
            ERROR_PATH_NOT_FOUND,
            ERROR_BAD_NETPATH,
        ],
    )
}

const BUFFER_WORDS: usize = 64 * 1024 / 4;

/// The open folder with its pending requests. Each request keeps the handle alive and is
/// cancelled and awaited when dropped.
struct Session {
    changes: Request<[u32; BUFFER_WORDS]>,
    oplock: Option<Request<REQUEST_OPLOCK_OUTPUT_BUFFER>>,
}

impl Session {
    fn open(path: &Path) -> io::Result<Self> {
        let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;
        let dir = Arc::new(win::open_existing(path, FILE_LIST_DIRECTORY.0, flags)?);
        list::ensure_dir(&dir)?;
        // Before anything else, so that a rename from now on is noticed.
        let mut oplock = Request::new(dir.clone(), REQUEST_OPLOCK_OUTPUT_BUFFER::default())?;
        let oplock = arm(&mut oplock).is_ok().then_some(oplock);
        let mut session = Self {
            changes: Request::new(dir, [0; BUFFER_WORDS])?,
            oplock,
        };
        session.listen()?;
        // It may have been renamed between opening and arming.
        if let Err(e) = list::stat(path)
            && is_missing(&e)
        {
            return Err(e);
        }
        Ok(session)
    }

    fn listen(&mut self) -> io::Result<()> {
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_CREATION;
        // SAFETY: one overlapped call with the given pointers; the buffer is DWORD-aligned and has the size passed.
        unsafe {
            self.changes.start(|dir, buffer, overlapped| {
                ReadDirectoryChangesW(
                    dir,
                    buffer.cast(),
                    size_of::<[u32; BUFFER_WORDS]>() as u32,
                    false,
                    filter,
                    None,
                    Some(overlapped),
                    None,
                )
            })
        }
    }

    fn run(&mut self, worker: &Worker) -> End {
        let mut pending = Pending::default();
        loop {
            let now = Instant::now();
            if pending.due().is_some_and(|due| due <= now) {
                (worker.on_event)(pending.take());
                continue;
            }
            let poll = if self.oplock.is_none() {
                Some(now + POLL)
            } else {
                None
            };
            let timeout = match pending.due().into_iter().chain(poll).min() {
                Some(at) => (at - now).as_millis() as u32 + 1,
                None => u32::MAX,
            };
            // The first signalled one wins: stopping and letting go come before a possibly endless stream of changes.
            let events = [
                worker.stop.raw(),
                self.oplock
                    .as_ref()
                    .map_or(self.changes.event(), Request::event),
                self.changes.event(),
            ];
            let events = if self.oplock.is_some() {
                &events[..]
            } else {
                &events[..2]
            };
            // SAFETY: all handles are alive and distinct.
            let signalled = unsafe { WaitForMultipleObjects(events, false, timeout) };
            if signalled == WAIT_FAILED {
                return End::Failed;
            }
            if signalled == WAIT_TIMEOUT {
                if self.oplock.is_none() && list::stat(&worker.path).is_err_and(|e| is_missing(&e))
                {
                    return End::Yield;
                }
                continue;
            }
            match signalled.0 - WAIT_OBJECT_0.0 {
                0 => return End::Stop,
                1 if self.oplock.is_some() => {
                    if !self.oplock_broken() {
                        return End::Yield;
                    }
                }
                _ => {
                    match self.changes.finish() {
                        // Nothing fits into the buffer.
                        Ok((0, _)) => pending.overflow(),
                        Ok((bytes, buffer)) => {
                            for name in names(buffer, bytes) {
                                pending.add(name);
                            }
                        }
                        Err(e) if is_win32(&e, &[ERROR_NOTIFY_ENUM_DIR]) => pending.overflow(),
                        Err(_) => return End::Failed,
                    }
                    if self.listen().is_err() {
                        return End::Failed;
                    }
                }
            }
        }
    }

    /// False if the handle has to be closed. Mere changes of the content also break the lock; then it is taken again.
    fn oplock_broken(&mut self) -> bool {
        let Some(oplock) = &mut self.oplock else {
            return true;
        };
        match oplock.finish() {
            Ok((_, out)) if out.NewOplockLevel != 0 => {
                return out.NewOplockLevel & OPLOCK_LEVEL_CACHE_HANDLE != 0;
            }
            Ok(_) => {}
            Err(_) => {
                self.oplock = None;
                return true;
            }
        }
        let rearmed = request_oplock(oplock, 0, REQUEST_OPLOCK_INPUT_FLAG_ACK)
            .and_then(|()| oplock.finish().map(|_| ()))
            .and_then(|()| arm(oplock));
        if rearmed.is_err() {
            self.oplock = None;
        }
        true
    }
}

fn arm(oplock: &mut Request<REQUEST_OPLOCK_OUTPUT_BUFFER>) -> io::Result<()> {
    let level = OPLOCK_LEVEL_CACHE_READ | OPLOCK_LEVEL_CACHE_HANDLE;
    request_oplock(oplock, level, REQUEST_OPLOCK_INPUT_FLAG_REQUEST)
}

fn request_oplock(
    oplock: &mut Request<REQUEST_OPLOCK_OUTPUT_BUFFER>,
    level: u32,
    flags: u32,
) -> io::Result<()> {
    let input = REQUEST_OPLOCK_INPUT_BUFFER {
        StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
        StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
        RequestedOplockLevel: level,
        Flags: flags,
    };
    // SAFETY: one overlapped call with the given pointers and matching sizes. The input is copied during the call.
    unsafe {
        oplock.start(|dir, output, overlapped| {
            DeviceIoControl(
                dir,
                FSCTL_REQUEST_OPLOCK,
                Some((&raw const input).cast()),
                size_of_val(&input) as u32,
                Some(output.cast()),
                size_of::<REQUEST_OPLOCK_OUTPUT_BUFFER>() as u32,
                None,
                Some(overlapped),
            )
        })
    }
}

/// Leaf names in a chain of FILE_NOTIFY_INFORMATION records.
fn names(buffer: &[u32], bytes: usize) -> Vec<OsString> {
    let units: Vec<u16> = buffer
        .iter()
        .flat_map(|w| [*w as u16, (*w >> 16) as u16])
        .take(bytes / 2)
        .collect();
    let dword =
        |at: usize| Some(usize::from(*units.get(at)?) | usize::from(*units.get(at + 1)?) << 16);
    let mut out = Vec::new();
    let mut at = 0;
    // Offsets in UTF-16 units: 0 = next, 2 = action, 4 = name length in bytes, 6 = name.
    while let (Some(next), Some(len)) = (dword(at), dword(at + 4)) {
        let Some(name) = units.get(at + 6..at + 6 + len / 2) else {
            break;
        };
        out.push(OsString::from_wide(name));
        if next == 0 {
            break;
        }
        at += next / 2;
    }
    out
}

#[cfg(test)]
mod tests;
