use super::Source;
use crate::archive::{apple_double, time};
use crate::read;
use fx_core::entry::ATTR_DIRECTORY;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::time::SystemTime;
use zip::System;
use zip::result::ZipResult;
use zip::write::{FullFileOptions, SimpleFileOptions};

/// Ordinary files only: a pipe would let us wait forever.
pub(super) fn open(path: &Path) -> io::Result<File> {
    read::open(path)
}

/// Wait until the disk or the server has everything. Some cannot tell, which is no error.
pub(super) fn flush(file: &File) -> io::Result<()> {
    let unsupported = |e: &io::Error| {
        matches!(
            e.raw_os_error(),
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOTTY | libc::ENOSYS)
        )
    };
    match file.sync_all() {
        Err(e) if unsupported(&e) => {}
        result => return result,
    }
    // Servers know only the simple way.
    // SAFETY: plain call with a valid descriptor.
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        e if unsupported(&e) => Ok(()),
        e => Err(e),
    }
}

/// Whether this holds nothing but the attributes of the file next to it, with which they are stored anyway.
pub(super) fn belongs_to_another(path: &Path) -> bool {
    let name = path.file_name().map(OsStr::as_bytes);
    let Some(other) = name.and_then(|n| n.strip_prefix(b"._")) else {
        return false;
    };
    let other = path.with_file_name(OsStr::from_bytes(other));
    other.symlink_metadata().is_ok() && open(path).is_ok_and(|file| apple_double::is_storage(&file))
}

/// What only the item itself can tell.
#[derive(Default)]
pub(super) struct Details {
    mode: u32,
    companion: Option<Vec<u8>>,
    /// Size and time of the last change.
    state: Option<(u64, SystemTime)>,
}

impl Details {
    pub fn of(item: &File) -> io::Result<Self> {
        let metadata = item.metadata()?;
        Ok(Self {
            mode: metadata.mode(),
            companion: apple_double::read(item)?,
            state: Some((metadata.len(), metadata.modified()?)),
        })
    }

    /// When it was opened.
    pub fn size(&self) -> u64 {
        self.state.map_or(0, |(size, _)| size)
    }

    /// Whether the item is still as it was. If not, what has been read may be a mixture that never existed.
    pub fn is_current(&self, item: &File) -> io::Result<bool> {
        let metadata = item.metadata()?;
        Ok(self.state == Some((metadata.len(), metadata.modified()?)))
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
