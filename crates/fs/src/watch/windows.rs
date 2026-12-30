//! Watching with ReadDirectoryChangesW, on a handle opened with full sharing.
//!
//! An open handle normally keeps every *parent* folder from being renamed, too. Therefore the watcher holds an
//! opportunistic lock: the file system announces such an operation and lets it wait until the handle is closed.
use super::{End, POLL, Pending, Worker};
use crate::list;
use crate::overlapped::{Request, event};
use crate::win::{self, Handle, is_win32};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::Arc;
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

/// Tells the thread to end.
pub(super) struct Stop(Handle);

impl Stop {
    pub fn new() -> io::Result<Self> {
        event().map(Self)
    }

    pub fn signal(&self) {
        // SAFETY: the event handle is alive. This cannot fail for a valid event.
        let _ = unsafe { SetEvent(self.0.raw()) };
    }

    /// False if nobody has called `signal` within this time.
    pub fn wait(&self, time: Duration) -> bool {
        // SAFETY: the event handle is alive.
        unsafe {
            WaitForMultipleObjects(&[self.0.raw()], false, time.as_millis() as u32) != WAIT_TIMEOUT
        }
    }
}

pub(super) fn is_missing(e: &io::Error) -> bool {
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
pub(super) struct Session {
    changes: Request<[u32; BUFFER_WORDS]>,
    oplock: Option<Request<REQUEST_OPLOCK_OUTPUT_BUFFER>>,
}

impl Session {
    pub fn open(path: &Path) -> io::Result<Self> {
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

    pub fn run(&mut self, worker: &Worker) -> End {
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
                worker.stop.0.raw(),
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
mod tests {
    use super::*;

    #[test]
    fn name_parser() {
        let mut units: Vec<u16> = Vec::new();
        for (next, name) in [(20u16, "ab"), (0, "xyz")] {
            units.extend([next, 0, 1, 0, name.len() as u16 * 2, 0]);
            units.extend(name.encode_utf16());
            units.resize(units.len().next_multiple_of(2), 0);
            if next != 0 {
                units.resize(usize::from(next) / 2, 0);
            }
        }
        let words: Vec<u32> = units
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[a, b]| u32::from(a) | u32::from(b) << 16)
            .collect();
        assert_eq!(names(&words, words.len() * 4), ["ab", "xyz"]);
        assert!(names(&words, 10).is_empty());
        assert_eq!(names(&words, 24), ["ab"]);
        assert!(names(&[], 0).is_empty());
    }
}
