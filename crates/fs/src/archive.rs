//! Browsing, extracting and creating .zip files.
mod compress;
mod extract;
mod index;
mod job;
mod plan;
mod temporary;
mod time;

use fx_core::Entry;
use fx_core::ops::{OpHandle, Wake};
use fx_core::rename::unique_name;
use fx_core::text::name_key;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use zip::result::ZipError;

/// Items directly inside `inner` ("" = root). Folders that exist only implicitly are synthesised.
/// Paths inside the archive are '/' separated. Names that are not UTF-8 are read in the system's OEM code page.
/// Items whose path contains `..` are not listed. The parsed directory of recently used archives is cached, so walking
/// through a big one is quick.
pub fn list(zip: &Path, inner: &str) -> io::Result<Vec<Entry>> {
    index::open(zip)?.folder(inner)
}

/// Start extracting on a new thread. `entries` = inner paths (folders recursive), `None` = all. When entries are given,
/// their leaf names land directly in `dest_dir`. Security: refuses entries escaping `dest_dir` (absolute paths, `..`, drive
/// letters, ADS `:`, reserved names) and reports them as errors. Never overwrites: collisions get "name (2).ext".
/// Password-protected entries are reported as errors. Partial output files are removed on failure/cancel, and larger files
/// have a temporary name until they are complete, so that not even a killed process leaves something that looks finished.
/// Records `Created` for each top-level item created.
///
/// A missing `dest_dir` is created; then the topmost created folder is the only record, as it contains all the rest.
/// Symbolic links are not created but reported. The "downloaded from the internet" mark of the archive is passed on.
pub fn start_extract(
    zip: PathBuf,
    dest_dir: PathBuf,
    entries: Option<Vec<String>>,
    wake: Wake,
) -> OpHandle {
    job::start(wake, dest_dir.clone(), move |job| {
        extract::run(job, &zip, &dest_dir, entries.as_deref())
    })
}

/// Start compressing files/folders (recursive, links not followed, empty folders kept, timestamps kept, zip64 when needed)
/// into a new .zip. Written to a temp name and renamed when complete; an existing target gets a "(2)" name instead.
/// Unreadable items and links are reported as errors while the rest is still compressed.
/// Both operations first remove the temporary files that a killed process of ours has left in the target folder.
/// Those in a folder that was itself being extracted go when something is next extracted or compressed into that one.
pub fn start_compress(sources: Vec<PathBuf>, zip: PathBuf, wake: Wake) -> OpHandle {
    job::start(wake, zip.clone(), move |job| {
        compress::run(job, &sources, &zip)
    })
}

/// Error text for users.
fn message(error: &ZipError) -> String {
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
fn create_unique<T>(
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
struct Unfinished {
    path: PathBuf,
    keep: bool,
}

impl Unfinished {
    fn new(path: &Path) -> Self {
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
fn is_disk_full(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
    )
}

#[cfg(test)]
mod tests;
