use super::Source;
use crate::list::verbatim;
use crate::win::is_win32;
use fx_core::entry::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::SystemTime;
use windows::Win32::Foundation::{ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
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

/// Wait until the disk or the server has everything. Some cannot tell, which is no error.
pub(super) fn flush(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Err(e) if is_win32(&e, &[ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED]) => Ok(()),
        result => result,
    }
}

/// Only macOS has such files.
pub(super) fn belongs_to_another(_: &Path) -> bool {
    false
}

/// What only the item itself can tell.
#[derive(Default)]
pub(super) struct Details {
    /// Size and time of the last change.
    state: Option<(u64, SystemTime)>,
}

impl Details {
    pub fn of(item: &File) -> io::Result<Self> {
        let state = Some(state(item)?);
        Ok(Self { state })
    }

    /// The listing of its folder says everything about it.
    pub fn of_dir(_: &Path) -> io::Result<Self> {
        Ok(Self::default())
    }

    /// When it was opened.
    pub fn size(&self) -> u64 {
        self.state.map_or(0, |(size, _)| size)
    }

    /// Whether the item is still as it was. If not, what has been read may be a mixture that never existed.
    pub fn is_current(&self, item: &File) -> io::Result<bool> {
        Ok(self.state == Some(state(item)?))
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

/// Not the "change time": it also moves when only the attributes, the name or a stream change, which virus scanners and
/// programs for synchronisation do to files that others are reading.
fn state(item: &File) -> io::Result<(u64, SystemTime)> {
    let metadata = item.metadata()?;
    Ok((metadata.len(), metadata.modified()?))
}

/// Times that other programs understand better than the exact ones.
pub(super) fn add_times(
    options: FullFileOptions<'static, 'static>,
    _: u64,
) -> ZipResult<FullFileOptions<'static, 'static>> {
    Ok(options)
}
