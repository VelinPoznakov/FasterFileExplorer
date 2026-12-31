//! There is no list of changes, but the system itself notes when anything about a file was last changed, to the nanosecond.
//! Programs cannot set that date, and it is up to date while a file is open. So each file is asked for it.
//!
//! What is noticed late is a program that changes a file by way of its memory: only when the system writes that to the drive.
use super::file::Stamp;
use crate::index::At;
use crate::list::{self, DirBuffer, RawEntry};
use crate::{mac, read, text};
use fx_core::Entry;
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

/// In the unit of `now` and of all dates.
pub(super) const SECOND: u64 = 1_000_000_000;
/// Whether `follow` tells of changes.
pub(super) const FOLLOWS: bool = false;

/// A volume and the number of an item on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub volume: u64,
    pub id: u64,
}

impl crate::index::Known {
    pub fn identity(&self, at: At) -> Option<Identity> {
        match at {}
    }
}

pub(super) fn code_page() -> u32 {
    text::ansi().id()
}

pub(super) fn now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.unwrap_or_default().as_nanos() as u64
}

/// Whether the volume is in this computer and keeps the dates that everything here depends on. Others are asked over the
/// network each time, or have dates that are too coarse.
fn is_reliable(folder: &Path) -> bool {
    let Ok(path) = CString::new(folder.as_os_str().as_bytes()) else {
        return false;
    };
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: a terminated string and a buffer of the right type, which is only read after it has been filled in.
    let info = unsafe {
        if libc::statfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
            return false;
        }
        info.assume_init()
    };
    // SAFETY: the system ends the name with a zero.
    let kind = unsafe { CStr::from_ptr(info.f_fstypename.as_ptr()) };
    info.f_flags & libc::MNT_LOCAL as u32 != 0 && [c"apfs", c"hfs"].contains(&kind)
}

/// Where a folder is. `None` if it is not on a reliable volume. The number of a volume can be another one after the next start, so its path stands for it; a file on
/// another volume in the same place would have to agree in its number and in both dates.
pub(super) fn place(folder: &Path) -> Option<Identity> {
    if !is_reliable(folder) {
        return None;
    }
    let id = folder.metadata().ok().filter(Metadata::is_dir)?.ino();
    let path = folder.as_os_str().as_bytes();
    let halves = path.split_at(path.len() / 2);
    let volume = u64::from(crate::checksum::hash(halves.0)) << 32
        | u64::from(crate::checksum::hash(halves.1));
    Some(Identity { volume, id })
}

/// The name of the volume that `state_now` will give for the files below the folder.
pub(super) fn volume_now(folder: &Path, _place: Identity) -> Option<u64> {
    Some(folder.metadata().ok()?.dev())
}

pub(super) fn position(_folder: &Path) -> io::Result<(u64, i64, i64)> {
    Ok((0, 0, 0))
}

pub(super) fn follow(
    _folder: &Path,
    _id: u64,
    from: i64,
    _each: &mut dyn FnMut(u64, u64, bool),
) -> io::Result<i64> {
    Ok(from)
}

/// Shows all items of a folder. Their numbers are only known once they are open.
pub(super) fn list(
    dir: &Path,
    buffer: &mut DirBuffer,
    stop: &dyn Fn() -> bool,
    each: &mut dyn FnMut(&RawEntry<'_>, u64),
) -> io::Result<()> {
    list::enumerate(dir, buffer, stop, &mut |chunk| {
        for item in chunk {
            each(&item, 0);
        }
    })
}

/// A file and its state. Nobody is kept from anything by it.
pub(super) struct Held {
    pub id: u64,
    pub stamp: Stamp,
}

impl Held {
    pub fn settle(&mut self) -> io::Result<()> {
        Ok(())
    }

    pub fn is_in_the_way(&self) -> bool {
        false
    }

    /// Whether `file` is this one, and still in the same state.
    pub fn is(&self, file: &File) -> io::Result<bool> {
        Ok(state_of(&file.metadata()?) == (self.id, self.stamp))
    }
}

/// Which file this is, and its state, without reading it.
pub(super) fn look(path: &Path) -> io::Result<Option<Held>> {
    let (id, stamp) = state_of(&path.symlink_metadata()?);
    Ok(Some(Held { id, stamp }))
}

/// To read the text.
pub(super) fn open(path: &Path) -> io::Result<File> {
    let file = read::open_sequential(path)?;
    if read::is_cloud_only(&file)? {
        return Err(read::cloud_only());
    }
    Ok(file)
}

fn state_of(meta: &Metadata) -> (u64, Stamp) {
    let nanoseconds = |seconds: i64, rest: i64| {
        (seconds.max(0) as u64)
            .saturating_mul(SECOND)
            .saturating_add(rest as u64)
    };
    let stamp = Stamp {
        size: meta.size(),
        modified: nanoseconds(meta.mtime(), meta.mtime_nsec()),
        changed: nanoseconds(meta.ctime(), meta.ctime_nsec()),
        position: 0,
    };
    (meta.ino(), stamp)
}

#[cfg(test)]
pub(super) fn id(file: &File) -> io::Result<u64> {
    Ok(file.metadata()?.ino())
}

/// The state of a file that a search has found, and where it is.
pub(super) fn state_now(
    _file: &Entry,
    path: &Path,
    _identity: Option<Identity>,
) -> Option<(Identity, Stamp)> {
    let meta = path.symlink_metadata().ok().filter(Metadata::is_file)?;
    let (id, stamp) = state_of(&meta);
    let volume = meta.dev();
    Some((Identity { volume, id }, stamp))
}

pub(super) fn is_same(known: &Stamp, now: &Stamp) -> bool {
    known == now
}

pub(super) fn is_elevated() -> bool {
    // SAFETY: no preconditions.
    unsafe { libc::geteuid() == 0 }
}

pub(super) fn is_saving_power() -> bool {
    false
}

/// How many bytes are free. None at all if that cannot be found out.
pub(super) fn free(dir: &Path) -> u64 {
    let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
        return 0;
    };
    // SAFETY: plain numbers, for which zero is valid.
    let mut volume: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a terminated string and a valid out pointer.
    let result = unsafe { libc::statvfs(path.as_ptr(), &mut volume) };
    if result != 0 {
        return 0;
    }
    u64::from(volume.f_bavail).saturating_mul(volume.f_frsize)
}

/// Here an open file is not in the way of anybody.
pub(super) struct Reading;

impl Reading {
    pub fn new(stopped: impl Fn() -> bool) -> Option<Self> {
        (!stopped()).then_some(Self)
    }
}

pub(super) fn is_paused() -> bool {
    false
}

/// Others come first.
pub(super) struct Quiet;

impl Quiet {
    pub fn new() -> Option<Self> {
        mac::work_in_background();
        Some(Self)
    }
}

/// Nobody has to wait for us.
pub(super) struct Loud;

impl Loud {
    pub fn new() -> Option<Self> {
        None
    }
}
