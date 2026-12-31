//! NTFS keeps a list of all changes, which says for every file whether it has been written to: also if its size and date
//! are still the same, under whichever of its names, and while a program still has it open. So nothing depends on dates.
use super::file::Stamp;
use crate::index::journal::Journal;
use crate::index::{self, Identity};
use crate::list::{self, DirBuffer, Ids, RawEntry};
use crate::overlapped::Request;
use crate::win::{self, is_win32};
use crate::{read, text};
use fx_core::Entry;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::Arc;
use windows::Win32::Foundation::{ERROR_OPLOCK_NOT_GRANTED, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FILE_BASIC_INFO, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
    FILE_STANDARD_INFO, FileBasicInfo, FileStandardInfo, GetFileInformationByHandleEx,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_REQUEST_FILTER_OPLOCK;

pub(super) use crate::index::{
    Quiet, Reading, has_room, is_elevated, is_paused, is_saving_power, now,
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

/// Which file this is, and its state, without reading it. `None` if somebody has it open: a program that has written to it
/// can do so again without another entry in the list of changes, and then the dates come late as well.
///
/// The way to find out is one made for programs like ours. The others are never refused anything because of it: somebody who
/// opens the file at this very moment just waits until we have closed it again, some microseconds later.
///
/// What cannot be noticed is a program that has mapped the file into its memory, has closed it, and goes on changing it
/// there. Windows itself learns of that when it writes the memory to the drive, and then so do we.
pub(super) fn look(path: &Path) -> io::Result<Option<(u64, Stamp)>> {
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
    // Dropping the request takes it back.
    match asked {
        Ok(()) => state_of(file.raw()).map(Some),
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

/// Which file this is, and its state.
pub(super) fn state(file: &File) -> io::Result<(u64, Stamp)> {
    state_of(HANDLE(file.as_raw_handle()))
}

fn state_of(file: HANDLE) -> io::Result<(u64, Stamp)> {
    let id = index::identity_of(file)?.id;
    let (mut dates, mut sizes) = (FILE_BASIC_INFO::default(), FILE_STANDARD_INFO::default());
    // SAFETY: both structures belong to their class and have the size passed.
    unsafe {
        let len = size_of_val(&dates) as u32;
        GetFileInformationByHandleEx(file, FileBasicInfo, (&raw mut dates).cast(), len)?;
        let len = size_of_val(&sizes) as u32;
        GetFileInformationByHandleEx(file, FileStandardInfo, (&raw mut sizes).cast(), len)?;
    }
    let stamp = Stamp {
        size: sizes.EndOfFile as u64,
        modified: dates.LastWriteTime as u64,
        changed: dates.ChangeTime as u64,
    };
    Ok((id, stamp))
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
        changed: 0,
    };
    Some((identity?, stamp))
}

/// Folders do not say when a file was last changed. The list of changes does.
pub(super) fn is_same(known: &Stamp, now: &Stamp) -> bool {
    (known.size, known.modified) == (now.size, now.modified)
}
