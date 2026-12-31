//! What extracting and compressing have in common: new files that never replace others, and errors.
use super::folder::Folder;
use crate::list::child;
use fx_core::rename::unique_name;
use fx_core::text::name_key;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::mem::ManuallyDrop;
use std::path::PathBuf;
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

/// Run `create` with `name`, or with "name (2)" and so on as long as the name is taken in `folder`. `create` must fail
/// with `AlreadyExists` instead of overwriting.
pub(super) fn create_unique<T>(
    folder: &Folder,
    name: &str,
    is_dir: bool,
    mut create: impl FnMut(&OsStr) -> io::Result<T>,
) -> io::Result<(String, T)> {
    const ATTEMPTS: usize = 100;
    let mut taken = vec![];
    let mut candidate = name.to_owned();
    loop {
        match create(OsStr::new(&candidate)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && taken.len() < ATTEMPTS => {
                taken.push(name_key(&candidate));
                candidate = unique_name(name, is_dir, &|n| {
                    taken.contains(&name_key(n)) || folder.holds(OsStr::new(n))
                });
            }
            result => return result.map(|value| (candidate, value)),
        }
    }
}

/// A new file under its final name. It is removed when this is dropped, unless it is finished.
pub(super) struct Unfinished<'a> {
    folder: &'a Folder,
    name: String,
    pub file: ManuallyDrop<File>,
    finished: bool,
}

impl<'a> Unfinished<'a> {
    pub fn new(folder: &'a Folder, name: String, file: File) -> Self {
        Self {
            folder,
            name,
            file: ManuallyDrop::new(file),
            finished: false,
        }
    }

    pub fn path(&self) -> PathBuf {
        child(self.folder.path(), OsStr::new(&self.name))
    }

    /// Returns the name.
    pub fn finish(mut self) -> String {
        self.finished = true;
        std::mem::take(&mut self.name)
    }
}

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        // SAFETY: it is taken only here, and nothing can use it afterwards.
        let file = unsafe { ManuallyDrop::take(&mut self.file) };
        if !self.finished {
            self.folder.discard(OsStr::new(&self.name), file);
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

/// Read until the buffer is full or the item ends (then the checksum has been verified).
pub(super) fn fill(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buffer.len() {
        match source.read(&mut buffer[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(len)
}
