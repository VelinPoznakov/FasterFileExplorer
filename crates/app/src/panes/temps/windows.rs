use fx_core::entry::{ATTR_HIDDEN, ATTR_READONLY, ATTR_REPARSE_POINT, ATTR_SYSTEM};
use fx_shell::launch::set_attributes;
use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub fn base() -> PathBuf {
    std::env::temp_dir().join("FasterFileExplorer")
}

pub fn protect(file: &Path) -> io::Result<()> {
    set_attributes(file, ATTR_READONLY, 0).map_err(io::Error::other)
}

pub fn hide(list: &Path) {
    let _ = set_attributes(list, ATTR_HIDDEN, 0);
}

/// Windows refuses to rewrite a hidden file.
pub fn show(list: &Path) {
    let _ = set_attributes(list, 0, ATTR_HIDDEN);
}

/// Nobody can change or delete the list while this is open.
pub fn lock(list: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(1).open(list)
}

pub fn is_locked(list: &Path) -> bool {
    in_use(list)
}

/// Some program has the file open.
pub fn in_use(file: &Path) -> bool {
    match OpenOptions::new().read(true).share_mode(0).open(file) {
        Ok(_) => false,
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

pub fn modified(m: &Metadata) -> u64 {
    m.last_write_time()
}

/// desktop.ini and lock files of programs are nobody's work.
pub fn is_clutter(_: &OsStr, m: &Metadata) -> bool {
    m.file_attributes() & (ATTR_HIDDEN | ATTR_SYSTEM) != 0
}

pub fn is_link(m: &Metadata) -> bool {
    m.file_attributes() & ATTR_REPARSE_POINT != 0
}
