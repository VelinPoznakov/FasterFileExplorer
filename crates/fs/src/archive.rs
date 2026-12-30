//! Browsing, extracting and creating .zip files.
#[cfg(windows)]
mod compress;
#[cfg(windows)]
mod extract;
// Parts of these two are only needed for writing.
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod index;
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod job;
#[cfg(windows)]
mod output;
#[cfg(windows)]
mod plan;
#[cfg(windows)]
mod temporary;
mod time;
#[cfg(target_os = "macos")]
mod unsupported;

use fx_core::Entry;
use fx_core::ops::{OpHandle, Wake};
use std::io;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use unsupported::{compress, extract};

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
/// On macOS neither this nor `start_compress` does anything yet but report that.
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

#[cfg(test)]
mod tests;
