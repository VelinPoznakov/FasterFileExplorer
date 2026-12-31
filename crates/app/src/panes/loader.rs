//! Background work of a pane: listing a location (streamed), re-listing or re-reading parts of it, sorting big lists.
//! The UI thread only ever swaps finished results in.
use super::merge;
use super::pool;
use super::tagged;
use super::util::Watched;
use crossbeam_channel::{Receiver, Sender, unbounded};
use fx_core::format::now_filetime;
use fx_core::i18n::{tr_msg, trf};
use fx_core::ops::Wake;
use fx_core::tags::Tags;
use fx_core::view::{ViewModel, ViewSpec, build_view};
use fx_core::{CancelToken, Entry, Location};
use fx_fs::search::SearchOptions;
use fx_fs::watch::{DirWatcher, WatchEvent};
use fx_shell::{places, system};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf, is_separator};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Lists up to this size are sorted on the UI thread: faster than a round trip through a worker.
pub const INLINE: usize = 3000;
pub const MAX_RESULTS: usize = 100_000;
/// More changed names than this are cheaper to handle by listing the folder again.
const MAX_TOUCHED: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    NotFound,
    Denied,
    Disconnected,
    /// The location is a file, not a folder.
    File,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailKind,
    pub text: String,
    /// The path leads into an archive: show this instead.
    pub redirect: Option<Location>,
}

impl Failure {
    pub fn other(text: String) -> Self {
        Self {
            kind: FailKind::Other,
            text,
            redirect: None,
        }
    }
    fn from_io(path: &Path, e: &io::Error) -> Self {
        let shown = path.display();
        let (kind, text) = match (e.raw_os_error(), e.kind()) {
            // ERROR_NOT_READY, BAD_NETPATH, NETWORK_UNREACHABLE, UNEXP_NET_ERR, NETNAME_DELETED, SEM_TIMEOUT, HOST_UNREACHABLE,
            // DEVICE_NOT_CONNECTED, NO_SUCH_DEVICE
            (Some(21 | 53 | 1231 | 59 | 64 | 121 | 1232 | 1167 | 433), _) => (
                FailKind::Disconnected,
                trf(
                    "{path} is not available. Check that the drive or network is connected.",
                    &[("path", &shown)],
                ),
            ),
            (_, io::ErrorKind::PermissionDenied) => (
                FailKind::Denied,
                trf(
                    "You don't have permission to open {path}.",
                    &[("path", &shown)],
                ),
            ),
            // BAD_NET_NAME, INVALID_NAME
            (Some(67 | 123), _) | (_, io::ErrorKind::NotFound) => (
                FailKind::NotFound,
                trf(
                    "{path} could not be found. It may have been moved, renamed or deleted.",
                    &[("path", &shown)],
                ),
            ),
            _ => (
                FailKind::Other,
                trf(
                    "{path} could not be opened: {error}",
                    &[("path", &shown), ("error", &tr_msg(&e.to_string()))],
                ),
            ),
        };
        Self {
            kind,
            text,
            redirect: None,
        }
    }
}

/// `\\server` without a share: lists shares instead of files.
pub fn is_server(path: &Path) -> bool {
    let Some(s) = path.to_str() else { return false };
    let Some(rest) = s.strip_prefix(r"\\") else {
        return false;
    };
    let rest = rest.trim_end_matches('\\');
    !rest.is_empty() && !rest.contains(['\\', '/', '?']) && rest != "."
}

/// Everything except searches, delivered in one or more batches.
fn list(
    loc: &Location,
    cancel: &CancelToken,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> Result<(), Failure> {
    match loc {
        Location::Folder(dir) if is_server(dir) => {
            let shares = places::server_shares(dir).map_err(Failure::other)?;
            let entry = |p: places::Place| {
                let name = p
                    .path
                    .file_name()
                    .map_or_else(|| share_name(&p.path), OsString::from);
                Entry::new(&name, fx_core::entry::ATTR_DIRECTORY, 0, 0, 0)
            };
            on_batch(shares.into_iter().map(entry).collect());
            Ok(())
        }
        Location::Folder(dir) => match fx_fs::list::list_dir(dir, cancel, on_batch) {
            Ok(()) => Ok(()),
            Err(e) => {
                let is_file = |p: &Path| fx_fs::list::stat(p).is_ok_and(|e| !e.is_dir());
                let mut failure = Failure::from_io(dir, &e);
                if is_file(dir) {
                    failure = Failure {
                        kind: FailKind::File,
                        ..Failure::other(trf("{path} is a file.", &[("path", &dir.display())]))
                    };
                }
                let resolved = loc.clone().resolve_archive(&is_file);
                failure.redirect = Some(resolved).filter(|l| l != loc);
                Err(failure)
            }
        },
        Location::Archive { zip, inner } => {
            on_batch(fx_fs::archive::list(zip, inner).map_err(|e| Failure::from_io(zip, &e))?);
            Ok(())
        }
        Location::RecycleBin => {
            on_batch(places::recycle_bin().map_err(Failure::other)?);
            Ok(())
        }
        Location::Home | Location::ThisPc | Location::Network | Location::Search { .. } => Ok(()),
    }
}

/// `file_name` is `None` for share roots such as `\\server\share`.
fn share_name(path: &Path) -> OsString {
    let s = path.to_string_lossy();
    s.trim_end_matches('\\')
        .rsplit('\\')
        .next()
        .unwrap_or_default()
        .into()
}

pub fn build(entries: &[Entry], spec: &ViewSpec) -> ViewModel {
    let type_name = crate::kinds::of;
    build_view(
        entries,
        spec,
        now_filetime(),
        system::utc_offset_secs(),
        &type_name,
    )
}

/// Entries and the view made of them belong together, always.
pub struct Snapshot {
    pub entries: Arc<Vec<Entry>>,
    pub view: ViewModel,
    pub spec: ViewSpec,
}

pub enum Msg {
    /// Empty: changes of this folder can't be watched.
    Watching(Watched),
    Snapshot(Snapshot),
    /// The end. One message with the last entries, so that nobody sees them as a partial listing.
    Done {
        last: Option<Snapshot>,
        result: Result<(), Failure>,
        found: Found,
    },
}

/// A listing or search in progress. Dropping it cancels the work.
pub struct Load {
    cancel: CancelToken,
    pub started: Instant,
    pub rx: Receiver<Msg>,
    pub scanned: Arc<AtomicU64>,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
impl Load {
    /// A load whose messages come from a test.
    pub fn manual() -> (Self, Sender<Msg>) {
        let (tx, rx) = unbounded();
        let (cancel, started, scanned) = (CancelToken::new(), Instant::now(), Arc::default());
        (
            Self {
                cancel,
                started,
                rx,
                scanned,
            },
            tx,
        )
    }
}

/// Accumulates batches and publishes sorted snapshots at growing intervals, so the total effort stays linear-ish.
struct Collector<'a> {
    acc: Vec<Entry>,
    spec: &'a ViewSpec,
    tx: &'a Sender<Msg>,
    wake: &'a Wake,
    cancel: &'a CancelToken,
    late: Option<&'a LateWake>,
    stage: Stage,
    last: Instant,
    interval: Duration,
}

impl Collector<'_> {
    fn add(&mut self, batch: Vec<Entry>) {
        self.acc.extend(batch);
        // Without a window, sorting a part of the list only delays the whole.
        if self.acc.is_empty() || self.late.is_some_and(|l| !l.is_connected()) {
            return;
        }
        match self.stage {
            // Most folders arrive in one piece: wait for a sign that there is more.
            Stage::Empty => self.stage = Stage::Waiting,
            Stage::Waiting => {
                self.stage = Stage::Streaming;
                self.publish();
            }
            Stage::Streaming if self.last.elapsed() >= self.interval => self.publish(),
            Stage::Streaming => {}
        }
    }
    fn publish(&mut self) {
        if self.cancel.is_cancelled() {
            return;
        }
        let begin = Instant::now();
        // The receiver is gone after a navigation: nothing to do.
        let _ = self.tx.send(Msg::Snapshot(self.snapshot(self.acc.clone())));
        (self.wake)();
        let pause = (self.interval * 2).max(begin.elapsed() * 4);
        self.interval = pause.min(Duration::from_secs(2));
        self.last = Instant::now();
    }
    fn snapshot(&self, entries: Vec<Entry>) -> Snapshot {
        let view = build(&entries, self.spec);
        Snapshot {
            entries: Arc::new(entries),
            view,
            spec: self.spec.clone(),
        }
    }
    fn finish(mut self, result: Result<(), Failure>, found: Found) {
        if self.cancel.is_cancelled() {
            return;
        }
        // From now on this list only sits in memory.
        self.acc.shrink_to_fit();
        let all = std::mem::take(&mut self.acc);
        let last = Some(self.snapshot(all));
        let _ = self.tx.send(Msg::Done {
            last,
            result,
            found,
        });
        (self.wake)();
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Empty,
    Waiting,
    Streaming,
}

/// What a search has to say about itself.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// There are more results.
    pub truncated: bool,
    /// So many folders could not be read.
    pub unread: u64,
    /// Items with tags that do not exist any more.
    pub gone: Vec<PathBuf>,
}

pub struct Request {
    pub loc: Location,
    pub spec: ViewSpec,
    pub watch: Option<Sender<WatchEvent>>,
    /// Set if nobody can look at results yet.
    pub late: Option<LateWake>,
    pub tags: Arc<Tags>,
}

/// Wakes a user interface that does not exist yet when the work begins.
#[derive(Clone, Default)]
pub struct LateWake(Arc<Mutex<Bell>>);

#[derive(Default)]
struct Bell {
    ui: Option<Wake>,
    /// Somebody rang before there was one.
    rung: bool,
}

impl LateWake {
    pub fn wake(&self) -> Wake {
        let bell = self.0.clone();
        Arc::new(move || {
            let mut bell = bell.lock();
            bell.rung = true;
            let ui = bell.ui.clone();
            // It may do anything, so not while we hold the lock.
            drop(bell);
            if let Some(ui) = ui {
                ui();
            }
        })
    }
    pub fn connect(&self, ui: Wake) {
        let mut bell = self.0.lock();
        bell.ui = Some(ui.clone());
        let rung = bell.rung;
        drop(bell);
        if rung {
            ui();
        }
    }
    fn is_connected(&self) -> bool {
        self.0.lock().ui.is_some()
    }
}

pub fn start(mut req: Request, wake: Wake) -> Load {
    let (tx, rx) = unbounded();
    let cancel = CancelToken::new();
    let scanned = Arc::new(AtomicU64::new(0));
    let load = Load {
        cancel: cancel.clone(),
        started: Instant::now(),
        rx,
        scanned: scanned.clone(),
    };
    pool::run(move || {
        if let (Some(events), Location::Folder(dir)) = (req.watch.take(), &req.loc) {
            // Watch before listing, so that nothing that changes in between is missed.
            let _ = tx.send(Msg::Watching(watch(dir, events, wake.clone())));
        }
        let mut c = Collector {
            acc: Vec::new(),
            spec: &req.spec,
            tx: &tx,
            wake: &wake,
            cancel: &cancel,
            late: req.late.as_ref(),
            stage: Stage::Empty,
            last: Instant::now(),
            interval: Duration::from_millis(80),
        };
        if let Location::Search { root, query } = &req.loc {
            // A drive that is not connected is no "nothing found".
            let missing = root.as_ref().filter(|dir| !is_server(dir)).and_then(|dir| {
                let e = fx_fs::list::stat(dir).err()?;
                Some(Failure::from_io(dir, &e))
            });
            if let Some(failure) = missing {
                c.finish(Err(failure), Found::default());
                return;
            }
            let found = search(root.as_deref(), query, &req, &cancel, &scanned, &mut c);
            c.finish(Ok(()), found);
        } else {
            let result = list(&req.loc, &cancel, &mut |batch| c.add(batch));
            c.finish(result, Found::default());
        }
    });
    load
}

fn search(
    root: Option<&Path>,
    query: &str,
    Request { spec, tags, .. }: &Request,
    cancel: &CancelToken,
    scanned: &AtomicU64,
    c: &mut Collector,
) -> Found {
    let query = tags.parse_query(query, now_filetime(), system::utc_offset_secs());
    if query.is_empty() {
        return Found::default();
    }
    if !query.tags.is_empty() {
        let gone = tagged::find(root, &query, tags, cancel, scanned, &mut |b| c.add(b));
        return Found {
            gone,
            ..Default::default()
        };
    }
    let roots = match root {
        Some(r) => vec![r.to_path_buf()],
        None => {
            let fixed = |d: &places::Drive| d.kind == places::DriveKind::Fixed;
            places::drives()
                .into_iter()
                .filter(fixed)
                .map(|d| d.root)
                .collect()
        }
    };
    let excluded = !query.without_tags.is_empty() && !tags.is_empty();
    let opts = SearchOptions {
        include_hidden: spec.show_hidden,
        include_system: spec.show_system,
        max_results: MAX_RESULTS,
    };
    let (tx, rx) = unbounded::<Vec<Entry>>();
    std::thread::scope(|s| {
        let worker = s.spawn(|| {
            // `tx` must be dropped when the search ends, or the loop below would never finish.
            let tx = tx;
            fx_fs::search::search(&roots, &query, opts, cancel, scanned, &|mut batch| {
                if excluded {
                    let none = Path::new("");
                    batch.retain(|e| query.matches_tags(tags.of(&e.path(none))));
                }
                let _ = tx.send(batch);
            })
        });
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(batch) => c.add(batch),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => c.add(Vec::new()),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
        let stats = worker.join().unwrap_or_default();
        Found {
            truncated: stats.truncated,
            unread: stats.inaccessible_dirs,
            gone: Vec::new(),
        }
    })
}

fn watch(dir: &Path, events: Sender<WatchEvent>, wake: Wake) -> Watched {
    if is_server(dir) {
        return Watched(None);
    }
    let watcher = DirWatcher::new(dir, move |event| {
        let _ = events.send(event);
        wake();
    });
    Watched(watcher.ok())
}

/// What has to be brought up to date in a listing that is already shown.
#[derive(Default)]
pub struct Pending {
    pub view: bool,
    pub relist: bool,
    /// Leaf names in the folder that may have changed.
    pub touched: HashSet<OsString>,
    /// Search results: (old path, new path) of items that were renamed, moved or deleted (old == new).
    pub paths: Vec<(PathBuf, PathBuf)>,
    pub watch: Option<Sender<WatchEvent>>,
    /// The tags have changed, and the results of this search depend on them.
    pub tags: Option<Arc<Tags>>,
}

impl Pending {
    pub fn any(&self) -> bool {
        self.view
            || self.relist
            || self.watch.is_some()
            || self.tags.is_some()
            || !self.touched.is_empty()
            || !self.paths.is_empty()
    }
}

pub struct Update {
    /// New entries and, for every old index, the new one (`merge::GONE` if removed). `None`: only the view changed.
    pub entries: Option<(Arc<Vec<Entry>>, Vec<u32>)>,
    pub view: ViewModel,
    pub spec: ViewSpec,
    pub fail: Option<Failure>,
    pub watcher: Option<Watched>,
    /// Items with tags that do not exist any more.
    pub gone: Vec<PathBuf>,
}

pub struct Job {
    cancel: CancelToken,
    pub rx: Receiver<Update>,
}

#[cfg(test)]
impl Job {
    pub fn manual() -> (Self, Sender<Update>) {
        let (tx, rx) = unbounded();
        let cancel = CancelToken::new();
        (Self { cancel, rx }, tx)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub fn start_job(
    loc: Location,
    base: Arc<Vec<Entry>>,
    mut todo: Pending,
    spec: ViewSpec,
    wake: Wake,
) -> Job {
    let (tx, rx) = unbounded();
    let cancel = CancelToken::new();
    let job = Job {
        cancel: cancel.clone(),
        rx,
    };
    pool::run(move || {
        let watcher = match (todo.watch, &loc) {
            (Some(events), Location::Folder(dir)) => Some(watch(dir, events, wake.clone())),
            _ => None,
        };
        let mut fail = None;
        let touched = match &loc {
            Location::Folder(dir) if !todo.relist && !todo.touched.is_empty() => {
                let few = todo.touched.len() <= MAX_TOUCHED;
                few.then(|| stat_names(dir, todo.touched))
                    .flatten()
                    .or_else(|| {
                        todo.relist = true;
                        None
                    })
            }
            _ => None,
        };
        let mut gone = Vec::new();
        let merged = if let (Some(tags), Location::Search { root, query }) = (&todo.tags, &loc) {
            let query = tags.parse_query(query, now_filetime(), system::utc_offset_secs());
            let (scanned, mut all) = (AtomicU64::new(0), Vec::new());
            gone = tagged::find(root.as_deref(), &query, tags, &cancel, &scanned, &mut |b| {
                all.extend(b)
            });
            merge::results(&base, all)
        } else if todo.relist {
            let mut all = Vec::new();
            match list(&loc, &cancel, &mut |b| all.extend(b)) {
                Ok(()) if !cancel.is_cancelled() => merge::all(&base, all),
                Ok(()) => None,
                Err(f) => {
                    fail = Some(f);
                    None
                }
            }
        } else if let Some(touched) = touched {
            merge::names(&base, touched)
        } else if !todo.paths.is_empty() {
            let changes = todo
                .paths
                .into_iter()
                .map(|(old, new)| (old, stat_result(&new).ok()));
            merge::paths(&base, changes.collect())
        } else {
            None
        };
        if !cancel.is_cancelled() {
            let entries = merged.map(|(v, map)| (Arc::new(v), map));
            let view = build(entries.as_ref().map_or(&base, |(v, _)| v), &spec);
            let _ = tx.send(Update {
                entries,
                view,
                spec,
                fail,
                watcher,
                gone,
            });
        }
        wake();
    });
    job
}

/// `None` if single names are not enough to tell what has happened, so that the folder has to be read as a whole.
fn stat_names(dir: &Path, names: HashSet<OsString>) -> Option<HashMap<OsString, Option<Entry>>> {
    let mut out = HashMap::with_capacity(names.len());
    for name in names {
        let path = join(dir, &name);
        match named(|| fx_fs::list::stat(&path)) {
            Ok(e) if e.os_name() == name => {
                out.insert(name, Some(e));
            }
            // Renamed "a" to "A", or both exist (in a folder that tells them apart)?
            Ok(e) if merge::key(e.os_name()) == merge::key(&name) => return None,
            Ok(e) => {
                // An 8.3 alias or similar: the requested name itself is not in the folder.
                out.entry(name).or_insert(None);
                out.insert(e.os_name().to_owned(), Some(e));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                out.entry(name).or_insert(None);
            }
            // Locked or inaccessible at this moment: keep showing what we have.
            Err(_) => {}
        }
    }
    Some(out)
}

/// `stat` takes what it can't find by name for the root of a share, whose name is the whole path. That also happens to an
/// item that appears at this very moment; the next look finds it properly.
fn named(mut stat: impl FnMut() -> io::Result<Entry>) -> io::Result<Entry> {
    for _ in 0..5 {
        let entry = stat()?;
        if !entry
            .os_name()
            .as_encoded_bytes()
            .contains(&(MAIN_SEPARATOR as u8))
        {
            return Ok(entry);
        }
    }
    // Neither there nor missing: keep showing what we have.
    Err(io::ErrorKind::WouldBlock.into())
}

/// Entry of a search result at its (new) place, with `parent` set.
pub fn stat_result(path: &Path) -> io::Result<Entry> {
    let mut e = named(|| fx_fs::list::stat(path))?;
    e.parent = path.parent().map(Arc::from);
    Ok(e)
}

/// Like `Path::join`, but never lets the leaf name replace the folder.
pub fn join(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let mut s = OsString::from(dir);
    let last = s.as_encoded_bytes().last();
    if last.is_some_and(|b| !is_separator(char::from(*b))) {
        s.push(MAIN_SEPARATOR_STR);
    }
    s.push(name);
    PathBuf::from(s)
}

/// Closest ancestor that still exists. May block on slow drives.
pub fn nearest_existing(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .skip(1)
        .find(|p| fx_fs::list::stat(p).is_ok_and(|e| e.is_dir()))
        .map(Path::to_path_buf)
}

pub fn scanned(load: &Load) -> u64 {
    load.scanned.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_that_appears_while_being_looked_up_keeps_its_own_name() {
        let entry = |name: &str| Ok(Entry::new(name.as_ref(), 0, 0, 0, 0));
        let whole = format!("dir{MAIN_SEPARATOR}new.txt");
        let mut answers = [entry(&whole), entry("new.txt")].into_iter();
        let found = named(|| answers.next().unwrap()).unwrap();
        assert_eq!(found.os_name(), "new.txt");
        assert!(named(|| entry(&whole)).is_err());
    }

    #[test]
    fn a_name_that_changed_its_case_needs_the_whole_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Now.txt"), "x").unwrap();
        let ask = |name: &str| stat_names(dir.path(), HashSet::from([name.into()]));
        assert!(ask("now.txt").is_none());
        assert!(ask("Now.txt").unwrap()[&OsString::from("Now.txt")].is_some());
        assert!(ask("gone").unwrap()[&OsString::from("gone")].is_none());
    }
}
