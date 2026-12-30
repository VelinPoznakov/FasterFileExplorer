use super::Source;
use crate::archive::{apple_double, time};
use crate::read;
use fx_core::entry::ATTR_DIRECTORY;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use zip::System;
use zip::result::ZipResult;
use zip::write::{FullFileOptions, SimpleFileOptions};

/// Ordinary files only: a pipe would let us wait forever.
pub(super) fn open(path: &Path) -> io::Result<File> {
    read::open(path)
}

/// What only the item itself can tell.
#[derive(Default)]
pub(super) struct Details {
    mode: u32,
    companion: Option<Vec<u8>>,
}

impl Details {
    pub fn of(item: &File) -> io::Result<Self> {
        Ok(Self {
            mode: item.metadata()?.mode(),
            companion: apple_double::read(item)?,
        })
    }

    pub fn of_dir(path: &Path) -> io::Result<Self> {
        let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
        let mut options = OpenOptions::new();
        Self::of(&options.read(true).custom_flags(flags).open(path)?)
    }

    /// Something to be stored next to the item.
    pub fn companion(&mut self) -> Option<Vec<u8>> {
        self.companion.take()
    }

    pub fn describe(&self, source: &Source, options: SimpleFileOptions) -> SimpleFileOptions {
        // Type and rights, without the bits that lend the rights of the owner.
        let mode = match self.mode & 0o170_777 {
            0 if source.is_dir() => 0o040_755,
            0 => 0o100_644,
            mode => mode,
        };
        options
            .system(System::Unix)
            .external_attributes(mode << 16 | source.attrs & ATTR_DIRECTORY)
    }
}

/// The field with the exact times comes from Windows. This one is what the programs of macOS read.
pub(super) fn add_times(
    options: FullFileOptions<'static, 'static>,
    modified: u64,
) -> ZipResult<FullFileOptions<'static, 'static>> {
    match time::to_unix(modified) {
        Some(seconds) => options.with_extended_timestamp(Some(seconds), None, None),
        None => Ok(options),
    }
}
