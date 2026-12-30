//! What extracting and compressing have in common: new files that never replace others, and errors.
use fx_core::rename::unique_name;
use fx_core::text::name_key;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use zip::result::ZipError;

/// Error text for users.
pub(super) fn message(error: &ZipError) -> String {
    match error {
        ZipError::Io(e) => e.to_string(),
        ZipError::UnsupportedArchive(ZipError::PASSWORD_REQUIRED) | ZipError::InvalidPassword => {
            "The item is password-protected".into()
        }
        ZipError::CompressionMethodNotSupported(_) => {
            "The compression method is not supported".into()
        }
        other => other.to_string(),
    }
}

/// Run `create` with `dir\name`, or with "name (2)" and so on as long as the name is taken. `create` must fail with
/// `AlreadyExists` instead of overwriting.
pub(super) fn create_unique<T>(
    dir: &Path,
    name: &str,
    is_dir: bool,
    mut create: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(String, T)> {
    const ATTEMPTS: usize = 100;
    let mut taken = vec![];
    let mut candidate = name.to_owned();
    loop {
        match create(&crate::list::child(dir, OsStr::new(&candidate))) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && taken.len() < ATTEMPTS => {
                taken.push(name_key(&candidate));
                candidate = unique_name(name, is_dir, &|n| {
                    taken.contains(&name_key(n))
                        || std::fs::symlink_metadata(crate::list::child(dir, OsStr::new(n))).is_ok()
                });
            }
            result => return result.map(|value| (candidate, value)),
        }
    }
}

/// Removes an unfinished file unless told otherwise. Must be dropped after the file has been closed.
pub(super) struct Unfinished {
    pub path: PathBuf,
    pub keep: bool,
}

impl Unfinished {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            keep: false,
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Whether going on makes no sense because there is no space left.
pub(super) fn is_disk_full(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    )
}
