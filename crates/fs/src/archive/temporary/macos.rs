use super::{PREFIX, SUFFIX, new_name};
use crate::archive::folder::Folder;
use crate::list::{DirBuffer, enumerate};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// A new file. It is removed when this is dropped, unless it has got its final name.
pub(in crate::archive) struct Temporary {
    folder: Folder,
    name: String,
    path: PathBuf,
    file: File,
    placed: bool,
}

impl Temporary {
    pub fn create(folder: &Folder, mode: u32) -> io::Result<Self> {
        let folder = folder.try_clone()?;
        let name = new_name();
        Ok(Self {
            file: folder.create_file(name.as_ref(), mode)?,
            path: folder.path().join(&name),
            folder,
            name,
            placed: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// Give the file its final name in the folder it is in. Fails with `AlreadyExists` instead of replacing anything.
    pub fn place(&mut self, _: &Folder, name: &OsStr) -> io::Result<()> {
        self.folder.rename(self.name.as_ref(), name)?;
        self.placed = true;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.placed {
            let _ = self.folder.remove(self.name.as_ref(), 0);
        }
    }
}

/// What could be left behind by a process of ours, by its name.
pub(super) fn candidates(folder: &Folder) -> Vec<OsString> {
    let mut names = Vec::new();
    let _ = enumerate(
        folder.path(),
        &mut DirBuffer::new(),
        &|| false,
        &mut |chunk| {
            names.extend(
                chunk
                    .filter(|e| {
                        e.name.starts_with(PREFIX.as_bytes()) && e.name.ends_with(SUFFIX.as_bytes())
                    })
                    .map(|e| e.os_name()),
            )
        },
    );
    names
}

/// Delete a file, but nothing else that has its name.
pub(super) fn remove(folder: &Folder, name: &OsStr) {
    let is_file = |facts: libc::stat| facts.st_mode & libc::S_IFMT == libc::S_IFREG;
    if folder.facts(name).is_ok_and(is_file) {
        let _ = folder.remove(name, 0);
    }
}

/// Unlike its name, which changes with the network it is in, this number stays.
pub(super) fn computer() -> Option<Vec<u8>> {
    let mut id = [0u8; 16];
    let patience = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: room for the 16 bytes of the number, and a valid time.
    (unsafe { libc::gethostuuid(id.as_mut_ptr(), &patience) } == 0).then(|| id.to_vec())
}

pub(super) fn this_process_started() -> Option<u64> {
    started(libc::pid_t::try_from(std::process::id()).ok()?)
}

/// In microseconds. `None` for processes of other users, too.
fn started(process: libc::pid_t) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: room for the structure, which is read only if it has been filled completely.
    let info = unsafe {
        let filled = libc::proc_pidinfo(
            process,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        if filled != size {
            return None;
        }
        info.assume_init()
    };
    info.pbi_start_tvsec
        .checked_mul(1_000_000)?
        .checked_add(info.pbi_start_tvusec)
}

/// Whether the process that was started then no longer exists. In doubt no.
pub(super) fn is_gone(process: u32, start: u64) -> bool {
    // There are no higher numbers.
    let Ok(process) = libc::pid_t::try_from(process) else {
        return true;
    };
    // SAFETY: signal 0 is not sent, it only asks whether there is such a process.
    let exists = unsafe { libc::kill(process, 0) } == 0
        || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    // Another process may have got the number of ours.
    !exists || started(process).is_some_and(|now| now != start)
}
