use crate::content::{Buffers, Needles};
use crate::content_index::Filter;
use crate::index::{At, Buffers as Listings, Known};
use crate::list::{self, Chunk, RawEntry};
use crate::walk::{self, Visitor};
use fx_core::query::Query;
use fx_core::text::name_key;
use fx_core::{CancelToken, Entry};
use std::collections::HashSet;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct SearchOptions {
    pub include_hidden: bool,
    /// Items that are both hidden and system ("protected operating system files"). Needs `include_hidden` as well.
    pub include_system: bool,
    /// Stop after this many hits.
    pub max_results: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchStats {
    pub scanned: u64,
    pub matched: u64,
    pub inaccessible_dirs: u64,
    /// There are more hits than `max_results`.
    pub truncated: bool,
}

const BATCH: usize = 256;
const BATCH_INTERVAL: Duration = Duration::from_millis(50);
/// Files whose content one thread reads before it looks for other work.
const FILES_PER_TASK: usize = 16;

/// Parallel recursive search. Entries carry `parent`. Never follows symlinks/junctions, never reads cloud-only files,
/// reads file content only when all metadata terms match. `content` search handles UTF-8 and UTF-16 (BOM) text, skips
/// binaries, is case-insensitive and streams large files with bounded memory (matches may straddle chunk borders).
/// `on_batch` is called from several threads, roughly every 50 ms per thread or 256 hits; `scanned` is updated live.
/// Roots are always entered, even if they are links or hidden; folders reachable from several roots are searched once.
pub fn search(
    roots: &[PathBuf],
    query: &Query,
    opts: SearchOptions,
    cancel: &CancelToken,
    scanned: &AtomicU64,
    on_batch: &(dyn Fn(Vec<Entry>) + Sync),
) -> SearchStats {
    let filter = |roots: &[PathBuf], needles: &Needles| Filter::new(roots, needles);
    let known = |roots: &[PathBuf], numbered| match numbered {
        true => Known::numbered(roots),
        false => Known::below(roots),
    };
    search_in(known, filter, roots, query, opts, cancel, scanned, on_batch)
}

/// `known`: finds out what is known about the folders below the roots, and if asked to, where everything is. `filter`: the
/// same for the contents of files.
#[expect(clippy::too_many_arguments, reason = "only `search` and tests call it")]
pub(crate) fn search_in(
    known: impl FnOnce(&[PathBuf], bool) -> (Known, Vec<Option<At>>),
    filter: impl FnOnce(&[PathBuf], &Needles) -> Option<Filter>,
    roots: &[PathBuf],
    query: &Query,
    opts: SearchOptions,
    cancel: &CancelToken,
    scanned: &AtomicU64,
    on_batch: &(dyn Fn(Vec<Entry>) + Sync),
) -> SearchStats {
    let mut keys = HashSet::new();
    let roots: Vec<PathBuf> = roots
        .iter()
        .filter(|r| keys.insert(path_key(r)))
        .cloned()
        .collect();
    let needles = Needles::new(query.content.iter().map(String::as_str));
    let filter = filter(&roots, &needles);
    let (known, places) = known(&roots, filter.is_some());
    let tasks: Vec<Task> = roots
        .iter()
        .zip(places)
        .map(|(r, at)| Task::Folder(Arc::from(r.as_path()), at))
        .collect();
    if tasks.len() < 2 {
        keys.clear();
    }
    let searcher = Searcher {
        starts: &roots,
        query,
        needles,
        filter,
        dated: query.has_date(),
        opts,
        cancel,
        roots: keys,
        known,
        scanned,
        own_scanned: AtomicU64::new(0),
        hits: AtomicU64::new(0),
        inaccessible: AtomicU64::new(0),
        full: AtomicBool::new(false),
        on_batch,
    };
    walk::run(&searcher, tasks);
    SearchStats {
        scanned: searcher.own_scanned.into_inner(),
        matched: searcher.hits.into_inner().min(opts.max_results as u64),
        inaccessible_dirs: searcher.inaccessible.into_inner(),
        truncated: searcher.full.into_inner(),
    }
}

/// `Query::matches_meta` for an entry with its name as it is on the drive.
pub fn matches_meta(query: &Query, entry: &Entry) -> bool {
    #[cfg(target_os = "macos")]
    if let Some(name) = crate::mac::composed(&entry.name) {
        return query.matches_meta(&Entry {
            name: name.into(),
            ..entry.clone()
        });
    }
    query.matches_meta(entry)
}

/// The `content` terms of a query, for files that were not found by a search.
pub struct Contents {
    needles: Needles,
    buffers: Buffers,
}

impl Contents {
    /// `None` if the query does not ask for any content.
    pub fn new(query: &Query) -> Option<Self> {
        let needles = Needles::new(query.content.iter().map(String::as_str));
        (!needles.is_empty()).then(|| Self {
            needles,
            buffers: Buffers::new(),
        })
    }
    /// `file` must have its `parent`. Like a search, this never fetches a file from the cloud.
    pub fn match_in(&mut self, file: &Entry, cancel: &CancelToken) -> bool {
        if file.is_dir() || file.is_link() || file.is_cloud_only() {
            return false;
        }
        let path = file.path(Path::new(""));
        let stop = || cancel.is_cancelled();
        self.needles
            .all_in(&path, &mut self.buffers, &stop)
            .unwrap_or(false)
    }
}

/// Equal for different spellings of the same path. Folders are never entered twice, so links need not be resolved.
fn path_key(path: &Path) -> String {
    name_key(
        list::verbatim(path)
            .to_string_lossy()
            .trim_end_matches(MAIN_SEPARATOR),
    )
}

enum Task {
    Folder(Arc<Path>, Option<At>),
    /// The metadata terms match, the content has to be looked at.
    Files(Vec<(Entry, Option<At>)>),
}

struct Searcher<'a> {
    starts: &'a [PathBuf],
    query: &'a Query,
    needles: Needles,
    /// What is known about the contents of files.
    filter: Option<Filter>,
    /// Whether the query asks for dates.
    dated: bool,
    opts: SearchOptions,
    cancel: &'a CancelToken,
    /// `path_key`s of the roots if there are several: each is walked once on its own, never as part of another one.
    roots: HashSet<String>,
    known: Known,
    scanned: &'a AtomicU64,
    own_scanned: AtomicU64,
    /// Also counts the hits beyond the limit.
    hits: AtomicU64,
    inaccessible: AtomicU64,
    full: AtomicBool,
    on_batch: &'a (dyn Fn(Vec<Entry>) + Sync),
}

struct Local {
    dir: Listings,
    content: Buffers,
    hits: Vec<Entry>,
    sent: Instant,
}

impl Searcher<'_> {
    fn is_visible(&self, raw: &RawEntry) -> bool {
        use fx_core::entry::{ATTR_HIDDEN, ATTR_SYSTEM};
        if raw.attrs & ATTR_HIDDEN == 0 {
            return true;
        }
        self.opts.include_hidden && (self.opts.include_system || raw.attrs & ATTR_SYSTEM == 0)
    }

    fn folder(
        &self,
        dir: Arc<Path>,
        at: Option<At>,
        local: &mut Local,
        spawn: &mut dyn FnMut(&mut Vec<Task>),
    ) {
        let Local {
            dir: buffer,
            hits,
            sent,
            ..
        } = local;
        let mut tasks = Vec::new();
        let mut files = Vec::new();
        // What is shown always comes from the drive: NTFS does not tell the index when it brings the size of a file up to date
        // that a program keeps open.
        let mut look_again = false;
        let mut take = |chunk: Chunk<'_>, look_again: &mut bool| {
            let from_index = chunk.is_known();
            let mut count = 0;
            for raw in chunk {
                count += 1;
                if !self.is_visible(&raw) {
                    continue;
                }
                let mut entry = raw.to_entry();
                if raw.is_dir() && !raw.is_link() {
                    let path = list::child(&dir, entry.os_name());
                    if self.roots.is_empty() || !self.roots.contains(&path_key(&path)) {
                        let at = self.known.child(at, &raw);
                        tasks.push(Task::Folder(path.into(), at));
                    }
                }
                // Nobody tells the index when the date of a folder changes.
                let undated = from_index && self.dated && raw.is_dir();
                if !(self.matches(&entry) || undated && self.query.may_match(&entry)) {
                    continue;
                }
                if from_index {
                    *look_again = true;
                    tasks.clear();
                    return;
                }
                if self.needles.is_empty() {
                    entry.parent = Some(dir.clone());
                    self.hit(entry, hits);
                } else if !raw.is_dir() && !raw.is_link() && !entry.is_cloud_only() {
                    entry.parent = Some(dir.clone());
                    files.push((entry, self.known.child(at, &raw)));
                    if files.len() == FILES_PER_TASK {
                        tasks.push(Task::Files(std::mem::take(&mut files)));
                    }
                }
            }
            self.scanned.fetch_add(count, Ordering::Relaxed);
            self.own_scanned.fetch_add(count, Ordering::Relaxed);
            if !files.is_empty() {
                tasks.push(Task::Files(std::mem::take(&mut files)));
            }
            spawn(&mut tasks);
            self.send_if_due(hits, sent);
        };
        let stop = || self.stopped();
        let mut result = self
            .known
            .enumerate(&dir, at, buffer, &stop, &mut |c| take(c, &mut look_again));
        if look_again {
            result = self
                .known
                .enumerate_drive(&dir, at, buffer, &stop, &mut |c| take(c, &mut look_again));
        }
        // One that has been deleted in the meantime is not missed, except if it is where the search begins.
        if result.is_err_and(|e| {
            e.kind() != io::ErrorKind::NotFound || self.starts.iter().any(|s| **s == *dir)
        }) {
            self.inaccessible.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn matches(&self, entry: &Entry) -> bool {
        matches_meta(self.query, entry)
    }

    fn hit(&self, entry: Entry, hits: &mut Vec<Entry>) {
        if self.hits.fetch_add(1, Ordering::Relaxed) < self.opts.max_results as u64 {
            hits.push(entry);
        } else {
            self.full.store(true, Ordering::Relaxed);
        }
    }

    fn send_if_due(&self, hits: &mut Vec<Entry>, sent: &mut Instant) {
        if hits.len() >= BATCH || (!hits.is_empty() && sent.elapsed() >= BATCH_INTERVAL) {
            (self.on_batch)(std::mem::take(hits));
            *sent = Instant::now();
        }
    }
}

impl Visitor for Searcher<'_> {
    type Task = Task;
    type Local = Local;

    fn local(&self) -> Local {
        // The first hits of a search are sent right after the first folder.
        let sent = Instant::now()
            .checked_sub(BATCH_INTERVAL)
            .unwrap_or_else(Instant::now);
        Local {
            dir: Listings::new(),
            content: Buffers::new(),
            hits: Vec::new(),
            sent,
        }
    }

    fn run(&self, task: Task, local: &mut Local, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        match task {
            Task::Folder(dir, at) => self.folder(dir, at, local, spawn),
            Task::Files(files) => {
                for (file, at) in files {
                    if self.stopped() {
                        break;
                    }
                    // Unreadable files are simply no hits.
                    let path = file.path(Path::new(""));
                    let is_ruled_out = self.filter.as_ref().is_some_and(|filter| {
                        filter.rules_out(&file, &path, at.and_then(|at| self.known.identity(at)))
                    });
                    if !is_ruled_out
                        && self
                            .needles
                            .all_in(&path, &mut local.content, &|| self.stopped())
                            .unwrap_or(false)
                    {
                        self.hit(file, &mut local.hits);
                    }
                    self.send_if_due(&mut local.hits, &mut local.sent);
                }
            }
        }
    }

    fn flush(&self, local: &mut Local) {
        if !local.hits.is_empty() && !self.cancel.is_cancelled() {
            (self.on_batch)(std::mem::take(&mut local.hits));
            local.sent = Instant::now();
        }
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.full.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests;
