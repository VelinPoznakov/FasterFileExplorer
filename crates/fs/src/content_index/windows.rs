//! NTFS keeps a list of all changes, which says for every file whether it has been written to: also if its size and date
//! are still the same, and under whichever of its names. For a file changed by way of the memory of a program that is so as
//! soon as Windows has written it to the drive: see `look`. So nothing depends on dates.
use super::file::Stamp;
use crate::index;
pub(super) use crate::index::Identity;
use crate::index::journal::Journal;
use crate::list::{self, DirBuffer, Ids, RawEntry};
use crate::overlapped::Request;
use crate::win::{self, Handle, is_win32};
use crate::{read, text};
use fx_core::Entry;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::Arc;
use windows::Win32::Foundation::{
    ERROR_OPLOCK_NOT_GRANTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    FILE_BASIC_INFO, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
    FILE_STANDARD_INFO, FileBasicInfo, FileStandardInfo, GetFileInformationByHandleEx,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{FSCTL_READ_FILE_USN_DATA, FSCTL_REQUEST_FILTER_OPLOCK};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, GetThreadPriority, INFINITE, OpenThread,
    RegisterWaitForSingleObject, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_HIGHEST,
    THREAD_SET_INFORMATION, UnregisterWaitEx, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE,
    WaitForSingleObject,
};

pub(super) use crate::index::{
    Loud, Quiet, Reading, free, is_elevated, is_paused, is_saving_power, now,
};

/// In the unit of `now` and of all dates.
pub(super) const SECOND: u64 = 10_000_000;
/// Whether `follow` tells of changes.
pub(super) const FOLLOWS: bool = true;

pub(super) fn code_page() -> u32 {
    text::ansi().id()
}

/// Where a folder is. `None` if there is no reliable list of changes for it.
pub(super) fn place(folder: &Path) -> Option<Identity> {
    index::locate(folder)
}

/// The name of the volume that `state_now` will give for the files below the folder.
pub(super) fn volume_now(_folder: &Path, place: Identity) -> Option<u64> {
    Some(place.volume)
}

/// The list of changes: which one it is, where it begins, and where the next change will be.
pub(super) fn position(folder: &Path) -> io::Result<(u64, i64, i64)> {
    let journal = Journal::open(folder)?;
    Ok((journal.id, journal.first, journal.next))
}

/// Shows all changes since `from`: the item, the folder it is in, and whether it is a folder itself. Returns where to go on
/// next time. After an error some are lost, and there is no telling which.
pub(super) fn follow(
    folder: &Path,
    id: u64,
    from: i64,
    each: &mut dyn FnMut(u64, u64, bool),
) -> io::Result<i64> {
    let journal = Journal::open(folder)?;
    if !journal.reaches(id, from) {
        return Err(io::ErrorKind::NotFound.into());
    }
    journal.read(from, &mut |c| each(c.item, c.folder, c.is_folder))
}

/// Shows all items of a folder with their numbers.
pub(super) fn list(
    dir: &Path,
    buffer: &mut DirBuffer,
    stop: &dyn Fn() -> bool,
    each: &mut dyn FnMut(&RawEntry<'_>, u64),
) -> io::Result<()> {
    list::enumerate_with(dir, Ids::With, buffer, stop, &mut |chunk| {
        for item in chunk {
            each(&item, item.id);
        }
    })
}

/// A file that nobody else has open. As long as this exists, everybody who wants to do something with the file that does not
/// go together with us is made to wait instead of being refused: for changing it, for having it alone, for renaming a folder
/// it is in. So `is_in_the_way` has to be asked often, and all of our handles closed then, this one as the last.
pub(super) struct Held {
    pub id: u64,
    pub stamp: Stamp,
    /// The request completes when somebody is waiting. Only `None` while being dropped.
    open: Option<(Arc<Handle>, Request<()>)>,
    alarm: Option<Alarm>,
    /// The priority of this thread before any alarm.
    priority: i32,
    /// Until there is an alarm, this is not a thread that yields to all others.
    loud: Option<Loud>,
}

impl Held {
    /// To be called before anything that takes time. From now on this thread is a quiet one again until somebody waits.
    /// Whoever has begun to wait just before that is only noticed by asking `is_in_the_way`.
    pub fn settle(&mut self) -> io::Result<()> {
        let (_, request) = self.open.as_ref().ok_or(io::ErrorKind::NotFound)?;
        self.alarm = Some(Alarm::new(request.event())?);
        self.loud = None;
        Ok(())
    }

    pub fn is_in_the_way(&self) -> bool {
        self.open.as_ref().is_none_or(|(_, request)| {
            // SAFETY: the event belongs to the request.
            unsafe { WaitForSingleObject(request.event(), 0) == WAIT_OBJECT_0 }
        })
    }

    /// Whether `file` is this one, and still in the same state.
    pub fn is(&self, file: &File) -> io::Result<bool> {
        let (ours, _) = self.open.as_ref().ok_or(io::ErrorKind::NotFound)?;
        Ok(id(file)? == self.id && stamp(ours)? == self.stamp)
    }
}

/// Puts this thread before others at the moment when an event is signalled. On a busy computer a quiet thread does not get
/// the processor for seconds, and could not even find out that somebody is waiting for it.
struct Alarm {
    wait: HANDLE,
    /// Used by the system until `wait` is over.
    _thread: Handle,
}

unsafe extern "system" fn wake(thread: *mut c_void, _timed_out: u8) {
    // SAFETY: the handle is open until the wait has been taken back.
    let _ = unsafe { SetThreadPriority(HANDLE(thread), THREAD_PRIORITY_HIGHEST) };
}

impl Alarm {
    /// The event has to exist longer than this.
    fn new(event: HANDLE) -> io::Result<Self> {
        let mut wait = HANDLE::default();
        // SAFETY: a valid out pointer; the function gets the handle, which stays open until `drop` is through.
        unsafe {
            let thread = OpenThread(THREAD_SET_INFORMATION, false, GetCurrentThreadId())?;
            let thread = Handle::new(thread);
            RegisterWaitForSingleObject(
                &mut wait,
                event,
                Some(wake),
                Some(thread.raw().0),
                INFINITE,
                WT_EXECUTEINWAITTHREAD | WT_EXECUTEONLYONCE,
            )?;
            Ok(Self {
                wait,
                _thread: thread,
            })
        }
    }
}

impl Drop for Alarm {
    fn drop(&mut self) {
        // SAFETY: from `new`. Returns when the function is not running and will not run any more.
        let _ = unsafe { UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE)) };
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // Between taking back the request and closing the file, others would be refused.
        let _loud = Loud::new();
        if self.alarm.take().is_some() {
            // It may have gone off when the thread was not a quiet one any more, and would then have changed it for good.
            // SAFETY: the pseudo handle of the current thread is always valid.
            let _ =
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(self.priority)) };
        }
        self.open = None;
    }
}

/// Which file this is, and its state, without reading it. `None` if somebody has it open: a program that has written to it
/// can do so again without another entry in the list of changes, and then the dates come late as well.
///
/// The way to find out is one made for programs like ours: see `Held`.
///
/// What is noticed late is a program that has mapped the file into its memory, has closed it, and goes on changing it there.
/// No date tells of that, neither then nor later. The list of changes does, but only when Windows writes the memory to the
/// drive, which can take some seconds, or until the program flushes or ends. Until then, a search may leave out such a file
/// although it has what is wanted; without the index, it would see the memory of the other program.
pub(super) fn look(path: &Path) -> io::Result<Option<Held>> {
    let loud = Loud::new();
    // SAFETY: as in `drop`.
    let priority = unsafe { GetThreadPriority(GetCurrentThread()) };
    let flags = FILE_FLAG_OVERLAPPED | FILE_FLAG_OPEN_NO_RECALL;
    let file = Arc::new(win::open_existing(path, FILE_READ_ATTRIBUTES.0, flags)?);
    let mut request = Request::new(file.clone(), ())?;
    // SAFETY: one request without any data.
    let asked = unsafe {
        request.start(|file, _, overlapped| {
            DeviceIoControl(
                file,
                FSCTL_REQUEST_FILTER_OPLOCK,
                None,
                0,
                None,
                0,
                None,
                Some(overlapped),
            )
        })
    };
    match asked {
        Ok(()) => Ok(Some(Held {
            id: index::identity_of(file.raw())?.id,
            stamp: stamp(&file)?,
            open: Some((file, request)),
            alarm: None,
            priority,
            loud,
        })),
        Err(e) if is_win32(&e, &[ERROR_OPLOCK_NOT_GRANTED]) => Ok(None),
        Err(e) => Err(e),
    }
}

/// To read the text.
pub(super) fn open(path: &Path) -> io::Result<File> {
    let file = read::open_sequential(path)?;
    if read::is_cloud_only(&file)? {
        return Err(read::cloud_only());
    }
    Ok(file)
}

pub(super) fn id(file: &File) -> io::Result<u64> {
    Ok(index::identity_of(HANDLE(file.as_raw_handle()))?.id)
}

fn stamp(file: &Arc<Handle>) -> io::Result<Stamp> {
    let (mut dates, mut sizes) = (FILE_BASIC_INFO::default(), FILE_STANDARD_INFO::default());
    // SAFETY: both structures belong to their class and have the size passed.
    unsafe {
        let len = size_of_val(&dates) as u32;
        GetFileInformationByHandleEx(file.raw(), FileBasicInfo, (&raw mut dates).cast(), len)?;
        let len = size_of_val(&sizes) as u32;
        GetFileInformationByHandleEx(file.raw(), FileStandardInfo, (&raw mut sizes).cast(), len)?;
    }
    Ok(Stamp {
        size: sizes.EndOfFile as u64,
        modified: dates.LastWriteTime as u64,
        changed: dates.ChangeTime as u64,
        position: position_of(file)?,
    })
}

/// Where the last change of the file is in the list of changes. Zero if there is none in it.
fn position_of(file: &Arc<Handle>) -> io::Result<i64> {
    // Enough for a USN_RECORD_V2 with the longest name.
    const WORDS: usize = 80;
    let mut request = Request::new(file.clone(), [0u64; WORDS])?;
    // SAFETY: the output is plain numbers and has the size passed.
    unsafe {
        request.start(|file, record, overlapped| {
            DeviceIoControl(
                file,
                FSCTL_READ_FILE_USN_DATA,
                None,
                0,
                Some(record.cast()),
                (WORDS * 8) as u32,
                None,
                Some(overlapped),
            )
        })
    }?;
    let (len, record) = request.finish()?;
    if len < 60 || (record[0] >> 32) as u16 != 2 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(record[3] as i64)
}

/// The state of a file that a search has found, and where it is.
pub(super) fn state_now(
    file: &Entry,
    _path: &Path,
    identity: Option<Identity>,
) -> Option<(Identity, Stamp)> {
    let stamp = Stamp {
        size: file.size,
        modified: file.modified,
        ..Stamp::default()
    };
    Some((identity?, stamp))
}

/// Folders do not say when a file was last changed. The list of changes does.
pub(super) fn is_same(known: &Stamp, now: &Stamp) -> bool {
    (known.size, known.modified) == (now.size, now.modified)
}
