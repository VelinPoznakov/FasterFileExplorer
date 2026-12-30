use super::{PREFIX, SUFFIX, new_name};
use crate::archive::folder::Folder;
use crate::list::{child, find};
use crate::win::is_win32;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, FILETIME, GENERIC_WRITE,
    HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_ON_CLOSE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
    FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS, FILE_FLAG_DELETE_ON_CLOSE,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_INFO_BY_HANDLE_CLASS, FILE_READ_ATTRIBUTES,
    FILE_RENAME_INFO, FileDispositionInfo, FileDispositionInfoEx, FileRenameInfo,
    SetFileInformationByHandle,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// A new file. It is removed when this is dropped, unless it has got its final name. Both go through the handle it was
/// created with, so they always mean this very file and cannot be refused later.
pub(in crate::archive) struct Temporary {
    path: PathBuf,
    file: File,
    placed: bool,
}

impl Temporary {
    pub fn create(folder: &Folder, _mode: u32) -> io::Result<Self> {
        let path = child(folder.path(), OsStr::new(&new_name()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .open(&path)?;
        Ok(Self {
            path,
            file,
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
    pub fn place(&mut self, folder: &Folder, name: &OsStr) -> io::Result<()> {
        let to = child(folder.path(), name);
        let name: Vec<u16> = to.as_os_str().encode_wide().collect();
        let size = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + (name.len() + 1) * 2;
        let words = size.max(size_of::<FILE_RENAME_INFO>()).div_ceil(8);
        let mut buffer = vec![0u64; words];
        // SAFETY: the zeroed, aligned buffer has room for the structure with the whole name and its terminator.
        let result = unsafe {
            let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
            (*info).FileNameLength = (name.len() * 2) as u32;
            let target = (&raw mut (*info).FileName).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), target, name.len());
            SetFileInformationByHandle(
                HANDLE(self.file.as_raw_handle()),
                FileRenameInfo,
                info.cast(),
                (words * 8) as u32,
            )
        };
        match result.map_err(io::Error::from) {
            // This is what Windows says when a folder has that name.
            Err(e) if is_win32(&e, &[ERROR_ACCESS_DENIED]) && to.symlink_metadata().is_ok() => {
                Err(io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS.0 as i32))
            }
            Err(e) => Err(e),
            Ok(()) => {
                self.placed = true;
                Ok(())
            }
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.placed {
            dispose(&self.file);
        }
    }
}

/// A new file under its final name, which Windows removes as soon as it is closed, unless `keep` was called before. Windows
/// also closes it when this process is killed. Unlike a temporary name this costs next to nothing.
///
/// Others can open the file meanwhile if they do not mind that it may be deleted, and whether it goes or stays does not depend
/// on them. Only `can_keep` tells whether the disk supports this. After a power failure an unfinished file can be left, as
/// with every other way that does not wait for the disk.
pub(in crate::archive) struct Vanishing {
    path: PathBuf,
    file: File,
}

impl Vanishing {
    /// Fails with `AlreadyExists` instead of replacing anything.
    pub fn create(folder: &Folder, name: &OsStr) -> io::Result<Self> {
        let path = child(folder.path(), name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(&path)?;
        Ok(Self { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// The content is complete. After an error the file is gone.
    pub fn keep(self) -> io::Result<()> {
        // "On close" without "delete" takes back what the file was created with.
        let info = FILE_DISPOSITION_INFO_EX {
            Flags: FILE_DISPOSITION_FLAG_ON_CLOSE,
        };
        // SAFETY: a live structure that belongs to the class, with its size.
        unsafe {
            SetFileInformationByHandle(
                HANDLE(self.file.as_raw_handle()),
                FileDispositionInfoEx,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        }?;
        Ok(())
    }

    /// Whether files in `folder` can be kept: not on FAT and exFAT, and not on every server. Tried with a file of its own.
    pub fn can_keep(folder: &Folder) -> bool {
        let Ok(trial) = Self::create(folder, OsStr::new(&new_name())) else {
            return false;
        };
        // For removing it afterwards. Where that is not allowed, the trial must not leave anything behind.
        let Ok(second) = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .open(trial.path())
        else {
            return false;
        };
        let path = trial.path.clone();
        let kept = trial.keep().is_ok() && path.symlink_metadata().is_ok();
        dispose(&second);
        kept
    }
}

/// Delete an open file. There is nothing to be done about a failure.
fn dispose(file: &File) {
    let set = |class: FILE_INFO_BY_HANDLE_CLASS, info: *const core::ffi::c_void, size: usize| {
        // SAFETY: both callers below pass a live structure that belongs to the class, with its size.
        unsafe {
            SetFileInformationByHandle(HANDLE(file.as_raw_handle()), class, info, size as u32)
        }
    };
    let flags = FILE_DISPOSITION_FLAG_DELETE.0
        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0;
    let modern = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(flags),
    };
    if set(
        FileDispositionInfoEx,
        (&raw const modern).cast(),
        size_of_val(&modern),
    )
    .is_err()
    {
        // FAT, exFAT, many servers.
        let classic = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let _ = set(
            FileDispositionInfo,
            (&raw const classic).cast(),
            size_of_val(&classic),
        );
    }
}

/// What could be left behind by a process of ours, by its name.
pub(super) fn candidates(folder: &Folder) -> Vec<OsString> {
    find(folder.path(), &format!("{PREFIX}*{SUFFIX}")).unwrap_or_default()
}

/// Delete a file, but nothing else that has its name.
pub(super) fn remove(folder: &Folder, name: &OsStr) {
    let opened = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(child(folder.path(), name));
    if let Ok(file) = opened
        && file.metadata().is_ok_and(|m| m.is_file())
    {
        dispose(&file);
    }
}

pub(super) fn computer() -> Option<Vec<u8>> {
    Some(std::env::var_os("COMPUTERNAME")?.into_encoded_bytes())
}

pub(super) fn this_process_started() -> Option<u64> {
    // SAFETY: the pseudo handle of the current process is always valid.
    started(unsafe { GetCurrentProcess() })
}

fn started(process: HANDLE) -> Option<u64> {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exit, kernel, user] = &mut other;
    // SAFETY: valid handle, and pointers to live locals.
    unsafe { GetProcessTimes(process, &mut created, exit, kernel, user) }.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Whether the process that was started then no longer exists. In doubt no.
pub(super) fn is_gone(process: u32, start: u64) -> bool {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: no pointers involved.
    match unsafe { OpenProcess(access, false, process) } {
        Ok(handle) => {
            let handle = crate::win::Handle::new(handle);
            // Another process that has got the number of ours, or ours after its end while somebody still refers to it.
            started(handle.raw()).is_some_and(|now| now != start)
                // SAFETY: the handle is open and allows waiting.
                || unsafe { WaitForSingleObject(handle.raw(), 0) } == WAIT_OBJECT_0
        }
        // "Invalid parameter" means that there is no such process.
        Err(e) => is_win32(&e.into(), &[ERROR_INVALID_PARAMETER]),
    }
}
