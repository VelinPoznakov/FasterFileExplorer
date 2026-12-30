use crate::list::verbatim;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_SEQUENTIAL_SCAN};

pub(crate) fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_NO_RECALL.0)
        .open(verbatim(path))
}

/// For reading from front to back.
pub(crate) fn open_sequential(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0 | FILE_FLAG_OPEN_NO_RECALL.0)
        .open(verbatim(path))
}

pub(crate) fn is_cloud_only(file: &File) -> io::Result<bool> {
    let attrs = file.metadata()?.file_attributes();
    Ok(fx_core::Entry::new("".as_ref(), attrs, 0, 0, 0).is_cloud_only())
}

/// Here the flags for opening take care of it.
#[inline(always)]
pub(crate) fn without_downloads<T>(work: impl FnOnce() -> T) -> T {
    work()
}
