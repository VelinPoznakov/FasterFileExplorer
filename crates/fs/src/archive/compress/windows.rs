use super::Source;
use crate::list::verbatim;
use fx_core::entry::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows::Win32::Storage::FileSystem::FILE_FLAG_SEQUENTIAL_SCAN;
use zip::System;
use zip::result::ZipResult;
use zip::write::{FullFileOptions, SimpleFileOptions};

pub(super) fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0)
        .open(verbatim(path))
}

/// Only macOS has such files.
pub(super) fn belongs_to_another(_: &Path) -> bool {
    false
}

/// What only the item itself can tell: nothing that the listing of its folder does not say.
#[derive(Default)]
pub(super) struct Details(());

impl Details {
    pub fn of(_: &File) -> io::Result<Self> {
        Ok(Self(()))
    }

    pub fn of_dir(_: &Path) -> io::Result<Self> {
        Ok(Self(()))
    }

    /// Not looked at here.
    pub fn is_current(&self, _: &File) -> io::Result<bool> {
        Ok(true)
    }

    /// Something to be stored next to the item.
    pub fn companion(&mut self) -> Option<Vec<u8>> {
        None
    }

    pub fn describe(&self, source: &Source, options: SimpleFileOptions) -> SimpleFileOptions {
        let kept = ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_DIRECTORY | ATTR_ARCHIVE;
        options
            .system(System::Dos)
            .external_attributes(source.attrs & kept)
    }
}

/// Times that other programs understand better than the exact ones.
pub(super) fn add_times(
    options: FullFileOptions<'static, 'static>,
    _: u64,
) -> ZipResult<FullFileOptions<'static, 'static>> {
    Ok(options)
}
