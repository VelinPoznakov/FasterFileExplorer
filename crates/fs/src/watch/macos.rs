//! Watching with FSEvents. It reports what happens at any depth below a folder; everything deeper is dropped here.
//!
//! No handle to the folder is kept, so it can be renamed, deleted and ejected at any time.
use super::{End, MAX_NAMES, POLL, Pending, Worker};
use crate::mac::{self, CFIndex, CFTypeRef};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, never, select_biased};
use parking_lot::Mutex;
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

/// Tells the thread to end.
pub(super) struct Stop {
    /// Dropped by `signal`, which disconnects `signalled`.
    sender: Mutex<Option<Sender<()>>>,
    signalled: Receiver<()>,
}

impl Stop {
    pub fn new() -> io::Result<Self> {
        let (sender, signalled) = bounded(0);
        Ok(Self {
            sender: Mutex::new(Some(sender)),
            signalled,
        })
    }

    pub fn signal(&self) {
        self.sender.lock().take();
    }

    /// False if nobody has called `signal` within this time.
    pub fn wait(&self, time: Duration) -> bool {
        self.signalled.recv_timeout(time) == Err(RecvTimeoutError::Disconnected)
    }
}

pub(super) fn is_missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Volume and number of the folder that a path leads to.
type Identity = (u64, u64);

pub(super) struct Session {
    _stream: Stream,
    changes: Receiver<Change>,
    folder: Identity,
    /// On volumes of other computers, whose changes are not reported: when an item last came or went.
    remote: Option<SystemTime>,
}

impl Session {
    pub fn open(path: &Path) -> io::Result<Self> {
        let info = fs::metadata(path)?;
        if !info.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let (sender, changes) = crossbeam_channel::unbounded();
        let stream = Stream::start(real_path(path)?, sender)?;
        // It may have been renamed meanwhile.
        if identity(path)? != (info.dev(), info.ino()) {
            return Err(io::Error::other("The folder has just been replaced"));
        }
        Ok(Self {
            _stream: stream,
            changes,
            folder: (info.dev(), info.ino()),
            remote: if is_local(path) {
                None
            } else {
                Some(info.modified()?)
            },
        })
    }

    pub fn run(&mut self, worker: &Worker) -> End {
        let mut pending = Pending::default();
        loop {
            let now = Instant::now();
            if pending.due().is_some_and(|due| due <= now) {
                (worker.on_event)(pending.take());
                continue;
            }
            let poll = self.remote.map(|_| now + POLL);
            let timer = match pending.due().into_iter().chain(poll).min() {
                Some(at) => crossbeam_channel::at(at),
                None => never(),
            };
            // The first one that is ready wins: stopping comes before a possibly endless stream of changes.
            select_biased! {
                recv(worker.stop.signalled) -> _ => return End::Stop,
                recv(self.changes) -> change => {
                    let Ok(change) = change else {
                        return End::Failed;
                    };
                    let more = self.changes.try_iter().take(MAX_NAMES);
                    for change in std::iter::once(change).chain(more) {
                        match change {
                            Change::Name(name) => pending.add(name),
                            Change::Overflow => pending.overflow(),
                            Change::Folder { path } => {
                                if identity(&worker.path).ok() != Some(self.folder) {
                                    return End::Yield;
                                }
                                if path {
                                    pending.overflow();
                                }
                            }
                        }
                    }
                }
                recv(timer) -> _ => if self.remote.is_some() && pending.due().is_none() {
                    let modified = fs::metadata(&worker.path).and_then(|m| m.modified());
                    match modified {
                        Ok(at) if Some(at) == self.remote => {}
                        Ok(at) => {
                            self.remote = Some(at);
                            pending.overflow();
                        }
                        Err(_) => return End::Yield,
                    }
                },
            }
        }
    }
}

fn identity(path: &Path) -> io::Result<Identity> {
    fs::metadata(path).map(|m| (m.dev(), m.ino()))
}

fn is_local(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return true;
    };
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: NUL-terminated path; the structure is only read after the call has filled it.
    unsafe {
        libc::statfs(path.as_ptr(), info.as_mut_ptr()) != 0
            || info.assume_init().f_flags & libc::MNT_LOCAL as u32 != 0
    }
}

/// The path as the system spells it, without links: that is how changes are reported.
fn real_path(path: &Path) -> io::Result<CString> {
    let folder = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_EVTONLY)
        .open(path)?;
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes including the zero byte.
    if unsafe { libc::fcntl(folder.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let path = CStr::from_bytes_until_nul(&buffer).map_err(io::Error::other)?;
    Ok(path.to_owned())
}

#[derive(Debug, PartialEq, Eq)]
enum Change {
    Name(std::ffi::OsString),
    Overflow,
    /// The folder itself is concerned, or (`path`) one of those it is in.
    Folder {
        path: bool,
    },
}

const MUST_SCAN_SUB_DIRS: u32 = 0x1;
const USER_DROPPED: u32 = 0x2;
const KERNEL_DROPPED: u32 = 0x4;
const HISTORY_DONE: u32 = 0x10;
const ROOT_CHANGED: u32 = 0x20;
const UNMOUNT: u32 = 0x80;
const ITEM_CREATED: u32 = 0x100;
const ITEM_REMOVED: u32 = 0x200;
const ITEM_RENAMED: u32 = 0x800;

/// What an event means for the items of `root`.
fn change(root: &[u8], path: &[u8], flags: u32) -> Option<Change> {
    /// Where the volume with the user's files is mounted; its folders also appear in the root.
    const DATA: &[u8] = b"/System/Volumes/Data";
    if flags & HISTORY_DONE != 0 {
        return None;
    }
    if flags & (ROOT_CHANGED | UNMOUNT) != 0 {
        return Some(Change::Folder { path: true });
    }
    let inside = below(root, path).or_else(|| below(root, path.strip_prefix(DATA)?));
    let Some(inside) = inside else {
        // A folder further up, or the same one in another spelling.
        return Some(Change::Overflow);
    };
    let come_or_gone = flags & (ITEM_CREATED | ITEM_REMOVED | ITEM_RENAMED) != 0;
    if inside.is_empty() {
        return if flags & (MUST_SCAN_SUB_DIRS | USER_DROPPED | KERNEL_DROPPED) != 0 {
            Some(Change::Overflow)
        } else {
            come_or_gone.then_some(Change::Folder { path: false })
        };
    }
    let mut parts = inside.splitn(3, |&b| b == b'/');
    let name = parts.next()?;
    match (parts.next(), parts.next()) {
        (None, _) => {}
        // The date of a folder changes with every item that comes or goes in it.
        (Some(_), None) if come_or_gone => {}
        _ => return None,
    }
    Some(Change::Name(OsStr::from_bytes(name).to_owned()))
}

/// The part of `path` below `root`, empty for the folder itself.
fn below<'a>(root: &[u8], path: &'a [u8]) -> Option<&'a [u8]> {
    let root = root.strip_suffix(b"/").unwrap_or(root);
    let rest = path.strip_prefix(root)?;
    if rest.is_empty() {
        return Some(rest);
    }
    let rest = rest.strip_prefix(b"/")?;
    Some(rest.strip_suffix(b"/").unwrap_or(rest))
}

#[repr(C)]
struct FSEventStreamContext {
    version: CFIndex,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

type Callback = extern "C" fn(
    stream: *const c_void,
    info: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const u32,
    ids: *const u64,
);

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: CFTypeRef,
        callback: Callback,
        context: *const FSEventStreamContext,
        paths: CFTypeRef,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> *mut c_void;
    fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut c_void);
    fn FSEventStreamStart(stream: *mut c_void) -> u8;
    fn FSEventStreamStop(stream: *mut c_void);
    fn FSEventStreamInvalidate(stream: *mut c_void);
    fn FSEventStreamRelease(stream: *mut c_void);
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
}

struct Context {
    root: CString,
    changes: Sender<Change>,
}

/// A running stream of events. They arrive on a queue of their own.
struct Stream {
    stream: *mut c_void,
    queue: *mut c_void,
    /// From `Box::into_raw`; `on_events` reads it.
    context: *mut Context,
    started: bool,
}

impl Stream {
    fn start(root: CString, changes: Sender<Change>) -> io::Result<Self> {
        const SINCE_NOW: u64 = u64::MAX;
        const NO_DEFER: u32 = 0x2;
        const WATCH_ROOT: u32 = 0x4;
        const FILE_EVENTS: u32 = 0x10;
        /// Seconds. `Pending` collects for longer; this only keeps the number of calls down.
        const LATENCY: f64 = 0.03;
        let failed = || io::Error::other("Watching this folder is not possible");
        let paths = mac::path_array(&root).ok_or_else(failed)?;
        let context = Box::into_raw(Box::new(Context { root, changes }));
        let info = FSEventStreamContext {
            version: 0,
            info: context.cast(),
            retain: std::ptr::null(),
            release: std::ptr::null(),
            copy_description: std::ptr::null(),
        };
        // SAFETY: valid objects and pointers. The structure is copied; `context` lives until the stream is gone, see `drop`.
        let mut stream = unsafe {
            Self {
                stream: FSEventStreamCreate(
                    std::ptr::null(),
                    on_events,
                    &info,
                    paths.raw(),
                    SINCE_NOW,
                    LATENCY,
                    NO_DEFER | WATCH_ROOT | FILE_EVENTS,
                ),
                queue: dispatch_queue_create(c"fx-watch".as_ptr(), std::ptr::null()),
                context,
                started: false,
            }
        };
        if stream.stream.is_null() || stream.queue.is_null() {
            return Err(failed());
        }
        // SAFETY: both have just been created, and a stream is started once, after it has got its queue.
        stream.started = unsafe {
            FSEventStreamSetDispatchQueue(stream.stream, stream.queue);
            FSEventStreamStart(stream.stream) != 0
        };
        if stream.started {
            Ok(stream)
        } else {
            Err(failed())
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        extern "C" fn nothing(_: *mut c_void) {}
        // SAFETY: we own all of these. No call of `on_events` begins after the stream has been invalidated, and once
        // the queue has got to our own (empty) work, none is running either; then nobody uses `context` any more.
        unsafe {
            if !self.stream.is_null() {
                if self.started {
                    FSEventStreamStop(self.stream);
                }
                if !self.queue.is_null() {
                    FSEventStreamInvalidate(self.stream);
                }
            }
            if !self.queue.is_null() {
                dispatch_sync_f(self.queue, std::ptr::null_mut(), nothing);
            }
            if !self.stream.is_null() {
                FSEventStreamRelease(self.stream);
            }
            if !self.queue.is_null() {
                dispatch_release(self.queue);
            }
            drop(Box::from_raw(self.context));
        }
    }
}

extern "C" fn on_events(
    _: *const c_void,
    info: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const u32,
    _: *const u64,
) {
    if count == 0 {
        return;
    }
    // SAFETY: `info` is the context of a stream that still exists; both arrays have `count` elements, and the paths are
    // NUL-terminated strings, as no other form was asked for.
    unsafe {
        let context = &*info.cast::<Context>();
        let paths = std::slice::from_raw_parts(paths.cast::<*const c_char>(), count);
        let flags = std::slice::from_raw_parts(flags, count);
        for (path, flags) in paths.iter().zip(flags) {
            let path = CStr::from_ptr(*path).to_bytes();
            if let Some(change) = change(context.root.as_bytes(), path, *flags) {
                // Fails when the watcher is about to end.
                let _ = context.changes.send(change);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{DirWatcher, WatchEvent};
    use std::os::unix::fs::symlink;

    #[test]
    fn meaning_of_events() {
        const MODIFIED: u32 = 0x1000;
        let name = |n: &str| Some(Change::Name(n.into()));
        let folder = |path| Some(Change::Folder { path });
        for (root, path, flags, expected) in [
            ("/a/b", "/a/b/x", MODIFIED, name("x")),
            ("/a/b", "/a/b/x/", ITEM_CREATED, name("x")),
            ("/a/b", "/a/b/x/y", ITEM_REMOVED, name("x")),
            ("/a/b", "/a/b/x/y", MODIFIED, None),
            ("/a/b", "/a/b/x/y/z", ITEM_CREATED, None),
            ("/a/b", "/a/b", MODIFIED, None),
            ("/a/b", "/a/b", ITEM_RENAMED, folder(false)),
            ("/a/b", "/a/b", ROOT_CHANGED, folder(true)),
            ("/a/b", "/a/b/", MUST_SCAN_SUB_DIRS, Some(Change::Overflow)),
            ("/a/b", "/a", MUST_SCAN_SUB_DIRS, Some(Change::Overflow)),
            ("/a/b", "/a/bc", MODIFIED, Some(Change::Overflow)),
            ("/a/b", "/a/b", HISTORY_DONE, None),
            ("/a/b", "/System/Volumes/Data/a/b/x", MODIFIED, name("x")),
            ("/", "/x", MODIFIED, name("x")),
            ("/", "/x/y/z", MODIFIED, None),
        ] {
            let got = change(root.as_bytes(), path.as_bytes(), flags);
            assert_eq!(got, expected, "{path} in {root}, {flags:#x}");
        }
    }

    #[test]
    fn a_folder_can_be_watched_through_a_link() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        symlink("real", t.path().join("link")).unwrap();
        let (sender, events) = crossbeam_channel::unbounded();
        let _watcher = DirWatcher::new(&t.path().join("link"), move |e| {
            let _ = sender.send(e);
        })
        .unwrap();
        fs::write(t.path().join("real/и\u{306}"), b"").unwrap();
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event, WatchEvent::Changed(vec!["и\u{306}".into()]));
    }

    #[test]
    fn stop_is_noticed_at_once() {
        let stop = Stop::new().unwrap();
        assert!(!stop.wait(Duration::from_millis(1)));
        stop.signal();
        assert!(stop.wait(Duration::from_secs(60)));
    }
}
