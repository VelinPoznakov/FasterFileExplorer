use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use fx_core::{CancelToken, Entry};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf, is_separator};
use std::time::{Duration, Instant};

#[cfg_attr(windows, path = "list/windows.rs")]
#[cfg_attr(target_os = "macos", path = "list/macos.rs")]
mod system;

#[cfg(windows)]
pub(crate) use system::Chunk;
pub(crate) use system::{DirBuffer, enumerate};
#[cfg(windows)]
pub(crate) use system::{Ids, ensure_dir, enumerate_with, find};
pub use system::{stat, verbatim};

/// Entries in the first batch: about a screenful, so the UI can paint right away.
const FIRST_BATCH: usize = 256;
const MAX_BATCH: usize = 4096;
/// Later batches are sent at least this often while entries keep coming.
const BATCH_INTERVAL: Duration = Duration::from_millis(16);

/// Enumerate a folder with large-buffer directory queries (one syscall per few hundred entries, no per-file stat).
/// First batch is delivered as early as possible (<= 256 entries), later ones may be larger. Skips `.`/`..`.
/// Works with long paths (> 260), UNC paths, drive roots, folder symlinks/junctions and names that are invalid UTF-16.
/// Returns Ok early when cancelled.
pub fn list_dir(
    path: &Path,
    cancel: &CancelToken,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> io::Result<()> {
    let mut pending: Vec<Entry> = Vec::with_capacity(FIRST_BATCH);
    let mut limit = FIRST_BATCH;
    let mut last_sent = Instant::now();
    let mut send = |pending: &mut Vec<Entry>, limit: &mut usize, last_sent: &mut Instant| {
        *limit = MAX_BATCH;
        on_batch(std::mem::replace(pending, Vec::with_capacity(1024)));
        *last_sent = Instant::now();
    };
    let result = enumerate(
        path,
        &mut DirBuffer::new(),
        &|| cancel.is_cancelled(),
        &mut |chunk| {
            let bulk = chunk.is_bulk();
            for raw in chunk {
                pending.push(raw.to_entry());
                if pending.len() >= limit {
                    send(&mut pending, &mut limit, &mut last_sent);
                }
            }
            if !pending.is_empty()
                && (bulk && limit == FIRST_BATCH || last_sent.elapsed() >= BATCH_INTERVAL)
            {
                send(&mut pending, &mut limit, &mut last_sent);
            }
        },
    );
    if !pending.is_empty() && !cancel.is_cancelled() {
        on_batch(pending);
    }
    result
}

/// Convenience: whole listing at once.
pub fn read_all(path: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    list_dir(path, &CancelToken::new(), &mut |b| out.extend(b))?;
    Ok(out)
}

/// One directory record, borrowed from the query buffer: lets traversals skip the allocations of an `Entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawEntry<'a> {
    pub name: &'a [system::Unit],
    pub attrs: u32,
    pub size: u64,
    pub modified: u64,
    pub created: u64,
    pub reparse_tag: u32,
    /// The number that NTFS has given to the item. 0 = not asked for.
    #[cfg(windows)]
    pub id: u64,
}

impl RawEntry<'_> {
    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }

    /// Stands for another item (symlink, junction, container link): never entered by recursive traversals. Cloud
    /// placeholders are not links.
    pub fn is_link(&self) -> bool {
        const NAME_SURROGATE: u32 = 0x2000_0000;
        self.attrs & ATTR_REPARSE_POINT != 0 && self.reparse_tag & NAME_SURROGATE != 0
    }
}

/// `dir` joined with an on-disk name, which may contain anything (`Path::join` would interpret it).
pub(crate) fn child(dir: &Path, name: &OsStr) -> PathBuf {
    let mut path = OsString::with_capacity(dir.as_os_str().len() + 1 + name.len());
    path.push(dir);
    if dir
        .as_os_str()
        .as_encoded_bytes()
        .last()
        .is_some_and(|&b| !is_separator(b.into()))
    {
        path.push(MAIN_SEPARATOR_STR);
    }
    path.push(name);
    PathBuf::from(path)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod race_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// The watcher asks for items at the very moment they come and go.
    #[test]
    fn stat_never_returns_a_path_as_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("blink.txt");
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let _ = std::fs::write(&file, b"x");
                    let _ = std::fs::remove_file(&file);
                }
            });
            let end = Instant::now() + Duration::from_millis(700);
            let mut wrong = None;
            while wrong.is_none() && Instant::now() < end {
                wrong = stat(&file).ok().filter(|e| &*e.name != "blink.txt");
            }
            stop.store(true, Ordering::Relaxed);
            assert!(wrong.is_none(), "{wrong:?}");
        });
    }
}
