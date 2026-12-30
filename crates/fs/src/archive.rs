//! Browsing and extracting .zip and .7z files, and creating .zip files.
#[cfg(target_os = "macos")]
mod apple_double;
mod compress;
mod extract;
#[cfg_attr(windows, path = "archive/folder/windows.rs")]
#[cfg_attr(target_os = "macos", path = "archive/folder/macos.rs")]
mod folder;
mod index;
mod job;
mod output;
mod plan;
mod sevenzip;
mod temporary;
mod time;

use fx_core::Entry;
use fx_core::ops::{OpHandle, Wake};
use std::io;
use std::path::{Path, PathBuf};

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
///
/// On macOS only names that lead elsewhere are refused, as all others are possible there. The rights of files are kept, but
/// never the bits that lend the rights of their owner. What is stored next to files as `__MACOSX/._name` (resource forks
/// and extended attributes) becomes part of them again, except what would decide whether they are trusted. If that is not
/// possible, it stays a file of its own. In a .7z file they always do.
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
/// On macOS, resource forks and extended attributes are stored the way the programs of the system do it.
///
/// Both operations first remove the temporary files that a killed process of ours has left in the target folder.
/// Those in a folder that was itself being extracted go when something is next extracted or compressed into that one.
pub fn start_compress(sources: Vec<PathBuf>, zip: PathBuf, wake: Wake) -> OpHandle {
    job::start(wake, zip.clone(), move |job| {
        compress::run(job, &sources, &zip)
    })
}

#[cfg(test)]
mod tests;
