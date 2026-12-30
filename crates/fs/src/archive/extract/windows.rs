use crate::archive::folder::Folder;
use crate::list;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES};

/// Windows remembers in an alternate stream that a file comes from the internet and warns before running it. The
/// content of a downloaded archive is just as suspicious as the archive.
pub(super) struct Mark(Vec<u8>);

fn mark_path(file: &Path) -> PathBuf {
    let mut path = list::verbatim(file).into_os_string();
    path.push(":Zone.Identifier");
    path.into()
}

impl Mark {
    pub fn of(zip: &Path) -> Option<Self> {
        let mut mark = Vec::new();
        File::open(mark_path(zip))
            .ok()?
            .take(64 * 1024)
            .read_to_end(&mut mark)
            .ok()?;
        Some(Self(mark))
    }

    /// Before there is any content: too early here.
    pub fn begin(&self, _: &File, _: &str) -> io::Result<()> {
        Ok(())
    }

    /// When all the content is there.
    pub fn complete(&self, file: &Path) {
        // Not possible on FAT, which is no reason to fail.
        let _ = fs::write(mark_path(file), &self.0);
    }
}

pub(super) fn create_dir(
    parent: &Folder,
    name: &OsStr,
    mode: u32,
    _: Option<&Mark>,
) -> io::Result<()> {
    parent.create_dir(name, mode)
}

/// For changing its times.
pub(super) fn dir_handle(folder: &Folder) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(folder.path())
}
