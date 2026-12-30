use crate::list::{child, verbatim};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::core::PCWSTR;

/// A folder in which new items are created. Nothing in here replaces anything.
pub(in crate::archive) struct Folder {
    /// Verbatim.
    path: PathBuf,
}

impl Folder {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: verbatim(path),
        })
    }

    /// The folder at this relative path.
    pub fn below(&self, inner: &Path) -> io::Result<Self> {
        Ok(Self {
            path: child(&self.path, inner.as_os_str()),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether anything has this name.
    pub fn holds(&self, name: &OsStr) -> bool {
        fs::symlink_metadata(child(&self.path, name)).is_ok()
    }

    pub fn holds_folder(&self, name: &OsStr) -> bool {
        child(&self.path, name).is_dir()
    }

    /// New items get the rights of the folder they are in.
    pub fn create_dir(&self, name: &OsStr, _mode: u32) -> io::Result<()> {
        fs::create_dir(child(&self.path, name))
    }

    pub fn create_file(&self, name: &OsStr, _mode: u32) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(child(&self.path, name))
    }

    /// Delete this file, which we have created here. Closed first, as not every disk can delete an open one.
    pub fn discard(&self, name: &OsStr, file: File) {
        drop(file);
        let _ = fs::remove_file(child(&self.path, name));
    }

    /// Bytes available to the user, if known.
    pub fn free_space(&self) -> Option<u64> {
        let mut wide: Vec<u16> = self.path.as_os_str().encode_wide().collect();
        wide.extend([u16::from(b'\\'), 0]);
        let mut free = 0;
        // SAFETY: `wide` is NUL-terminated and `free` a valid out pointer.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }.ok()?;
        Some(free)
    }
}
