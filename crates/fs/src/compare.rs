//! Reads two folders at the same time to find out what is different between them. Nothing is changed.
#[cfg(windows)]
use crate::index;
use crate::index::{At, Buffers, Known};
use crate::list::{self, RawEntry};
use crate::read;
use crate::walk::{self, Visitor};
use fx_core::compare::{
    Clock, Comparison, Found, Item, Kind, Side, State, TOP, Tree, Why, is_mark, is_part, pair,
};
use fx_core::location::is_same_or_inside;
use fx_core::{CancelToken, Entry};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Of every drive its own, and nothing that anybody would want to copy.
const OF_THE_DRIVE: [&str; 7] = [
    "$RECYCLE.BIN",
    "System Volume Information",
    ".Trashes",
    ".Spotlight-V100",
    ".fseventsd",
    ".DocumentRevisions-V100",
    ".TemporaryItems",
];

/// For the user to see that something happens.
#[derive(Debug, Default)]
pub struct Progress {
    pub items: AtomicU64,
    /// Of the files whose contents are compared: how much has been read, and how much there is.
    pub read: AtomicU64,
    pub to_read: AtomicU64,
}

/// Why two folders cannot be compared.
#[derive(Debug)]
pub enum Refusal {
    Cancelled,
    /// Both are the same folder.
    Same,
    /// The folder on this side is inside the other one.
    Inside(Side),
    Unreadable(Side, io::Error),
}

/// Compares two folders with everything in them. `contents`: also read the files that have the same size.
pub fn compare(
    left: &Path,
    right: &Path,
    clock: Clock,
    contents: bool,
    progress: &Progress,
    cancel: &CancelToken,
) -> Result<Comparison, Refusal> {
    let read = |side, path: &Path| -> Result<(PathBuf, PathBuf), Refusal> {
        let unreadable = |e| Refusal::Unreadable(side, e);
        let is_dir = std::fs::metadata(list::verbatim(path)).map(|m| m.is_dir());
        if !is_dir.map_err(unreadable)? {
            return Err(unreadable(io::ErrorKind::NotADirectory.into()));
        }
        let root = list::verbatim(path);
        // Some drives of other makers do not know their own paths.
        let real = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        Ok((root, real))
    };
    let (left_root, left_real) = read(Side::Left, left)?;
    let (right_root, right_real) = read(Side::Right, right)?;
    let tells = identities_tell(&left_real, &right_real);
    let is_in = |inner: &Path, outer: &Path| {
        is_same_or_inside(inner, outer) || (tells && is_known_to_be_in(inner, outer))
    };
    match (
        is_in(&left_real, &right_real),
        is_in(&right_real, &left_real),
    ) {
        (true, true) => return Err(Refusal::Same),
        (true, false) => return Err(Refusal::Inside(Side::Left)),
        (false, true) => return Err(Refusal::Inside(Side::Right)),
        (false, false) => {}
    }
    let roots = [left_root, right_root];
    let (known, places) = Known::below(&roots);
    let reader = Reader {
        known,
        clock,
        progress,
        cancel,
        tree: Mutex::default(),
        failed: Mutex::default(),
    };
    let [a, b] = roots.clone();
    let place = |n: usize| places.get(n).copied().flatten();
    let first = Pair {
        parent: TOP,
        left: Some((a, place(0))),
        right: Some((b, place(1))),
    };
    walk::run(&reader, vec![first]);
    if cancel.is_cancelled() {
        return Err(Refusal::Cancelled);
    }
    if let Some((side, error)) = reader.failed.into_inner() {
        return Err(Refusal::Unreadable(side, error));
    }
    let mut tree = reader.tree.into_inner();
    if contents {
        compare_contents(&mut tree, &roots, clock, progress, cancel);
    }
    if cancel.is_cancelled() {
        return Err(Refusal::Cancelled);
    }
    Ok(Comparison::new(left.to_owned(), right.to_owned(), tree))
}

/// The copy of a whole drive has the same numbers as the drive itself. Two folders on drives of this computer have their
/// real paths to tell them apart; it is only on the way over the network that these say nothing.
#[cfg(windows)]
fn identities_tell(left: &Path, right: &Path) -> bool {
    use std::path::{Component, Prefix};
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::Win32::System::WindowsProgramming::DRIVE_REMOTE;
    use windows::core::HSTRING;
    let is_remote = |path: &Path| match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let root = HSTRING::from(format!("{}:\\", char::from(letter)));
                // SAFETY: valid string.
                unsafe { GetDriveTypeW(&root) == DRIVE_REMOTE }
            }
            _ => false,
        },
        _ => false,
    };
    is_remote(left) || is_remote(right)
}

/// Every volume that is there has a number of its own.
#[cfg(not(windows))]
fn identities_tell(_: &Path, _: &Path) -> bool {
    true
}

/// The same folder can have paths that have nothing in common, for example that of a share of this computer.
fn is_known_to_be_in(inner: &Path, outer: &Path) -> bool {
    let Some(outer) = identity(outer) else {
        return false;
    };
    inner.ancestors().any(|dir| identity(dir) == Some(outer))
}

#[cfg(windows)]
fn identity(folder: &Path) -> Option<index::Identity> {
    use crate::win::open_existing;
    use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    let handle = open_existing(folder, 0, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
    // Some servers have no numbers for their folders.
    index::identity(&handle)
        .ok()
        .filter(|i| ![0, u64::MAX].contains(&i.id))
}

#[cfg(not(windows))]
fn identity(folder: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let facts = std::fs::metadata(folder).ok()?;
    Some((facts.dev(), facts.ino()))
}

struct Reader<'a> {
    known: Known,
    clock: Clock,
    progress: &'a Progress,
    cancel: &'a CancelToken,
    tree: Mutex<Tree>,
    /// One of the two folders themselves cannot be read.
    failed: Mutex<Option<(Side, io::Error)>>,
}

type Folder = (PathBuf, Option<At>);

/// A folder on both sides, or on one of them.
struct Pair {
    parent: u32,
    left: Option<Folder>,
    right: Option<Folder>,
}

#[derive(Default)]
struct Listing {
    items: Vec<(OsString, Found)>,
    places: HashMap<OsString, At>,
}

impl Listing {
    fn folder(&self, dir: &Path, item: &Item, side: Side) -> Option<Folder> {
        item.on(side)?;
        let name = item.name_on(side);
        Some((list::child(dir, name), self.places.get(name).copied()))
    }
}

fn found(raw: &RawEntry) -> Found {
    let is_folder = raw.is_dir();
    Found {
        kind: match () {
            () if raw.is_link() => Kind::Link,
            () if is_folder => Kind::Folder,
            () => Kind::File,
        },
        online: Entry::new("".as_ref(), raw.attrs, 0, 0, 0).is_cloud_only(),
        size: if is_folder { 0 } else { raw.size },
        modified: raw.modified,
    }
}

impl Reader<'_> {
    fn read(
        &self,
        folder: Option<&Folder>,
        is_root: bool,
        buffers: &mut Buffers,
    ) -> io::Result<Listing> {
        let mut all = Listing::default();
        let Some((dir, at)) = folder else {
            return Ok(all);
        };
        self.known
            .enumerate(dir, *at, buffers, &|| self.stopped(), &mut |chunk| {
                for raw in chunk {
                    let name = raw.os_name();
                    if is_root && OF_THE_DRIVE.iter().any(|n| name.eq_ignore_ascii_case(n)) {
                        continue;
                    }
                    let found = found(&raw);
                    if found.kind == Kind::File && is_mark(&name, found.size) {
                        continue;
                    }
                    if found.kind == Kind::Folder
                        && let Some(at) = self.known.child(*at, &raw)
                    {
                        all.places.insert(name.clone(), at);
                    }
                    all.items.push((name, found));
                }
            })?;
        if cfg!(target_os = "macos") {
            let names: HashSet<OsString> = all.items.iter().map(|i| i.0.clone()).collect();
            let exists = |name: &OsStr| names.contains(name);
            all.items.retain(|(name, _)| !is_part(name, &exists));
        }
        self.progress
            .items
            .fetch_add(all.items.len() as u64, Relaxed);
        Ok(all)
    }
}

impl Visitor for Reader<'_> {
    type Task = Pair;
    type Local = Buffers;

    fn local(&self) -> Buffers {
        Buffers::new()
    }

    fn run(&self, task: Pair, buffers: &mut Buffers, spawn: &mut dyn FnMut(&mut Vec<Pair>)) {
        let is_root = task.parent == TOP;
        let mut listings =
            [(Side::Left, &task.left), (Side::Right, &task.right)].map(|(side, folder)| match self
                .read(folder.as_ref(), is_root, buffers)
            {
                Ok(listing) => Some(listing),
                Err(error) => {
                    if is_root {
                        self.failed.lock().get_or_insert((side, error));
                    }
                    None
                }
            });
        // Half a listing looks like one in which things are missing.
        if self.stopped() {
            return;
        }
        let [Some(left), Some(right)] = &mut listings else {
            if !is_root {
                let mut tree = self.tree.lock();
                tree.set(task.parent, State::Unknown(Why::Unreadable));
            }
            return;
        };
        let items = pair(
            std::mem::take(&mut left.items),
            std::mem::take(&mut right.items),
            self.clock,
        );
        let mut folders: Vec<Pair> = Vec::new();
        for (n, item) in items.iter().enumerate() {
            if !item.is_folder()
                || !matches!(item.state, State::Both | State::OnlyLeft | State::OnlyRight)
            {
                continue;
            }
            let below = |listing: &Listing, folder: &Option<Folder>, side| {
                listing.folder(&folder.as_ref()?.0, item, side)
            };
            folders.push(Pair {
                parent: n as u32,
                left: below(left, &task.left, Side::Left),
                right: below(right, &task.right, Side::Right),
            });
        }
        let first = self.tree.lock().add(task.parent, items);
        for folder in &mut folders {
            folder.parent += first;
        }
        // The last one is taken first.
        folders.reverse();
        spawn(&mut folders);
    }

    fn flush(&self, _: &mut Buffers) {}

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// More would only make a hard disk jump to and fro.
const READERS: usize = 4;
const BUFFER: usize = 1 << 20;

fn compare_contents(
    tree: &mut Tree,
    roots: &[PathBuf; 2],
    clock: Clock,
    progress: &Progress,
    cancel: &CancelToken,
) {
    let mut files = Vec::new();
    let mut online = Vec::new();
    for (n, item) in tree.items().iter().enumerate() {
        let (State::Same | State::Different(_), Some(left), Some(right)) =
            (item.state, &item.left, &item.right)
        else {
            continue;
        };
        if left.size != right.size || left.size == 0 {
            // Two empty files are the same, whatever their dates.
            if left.size == right.size {
                files.push((n as u32, 0, false));
            }
        } else if left.online || right.online {
            online.push(n as u32);
        } else {
            files.push((n as u32, left.size, true));
        }
    }
    for n in online {
        tree.set(n, State::Unknown(Why::Online));
    }
    let bytes = files.iter().map(|f| f.1).sum();
    progress.to_read.store(bytes, Relaxed);
    let results = {
        let checker = Checker {
            tree,
            roots,
            clock,
            progress,
            cancel,
            results: Mutex::default(),
        };
        files.reverse();
        walk::run_on(&checker, files, READERS);
        checker.results.into_inner()
    };
    for (n, state) in results {
        tree.set(n, state);
    }
}

struct Checker<'a> {
    tree: &'a Tree,
    roots: &'a [PathBuf; 2],
    clock: Clock,
    progress: &'a Progress,
    cancel: &'a CancelToken,
    results: Mutex<Vec<(u32, State)>>,
}

impl Checker<'_> {
    fn path(&self, n: u32, side: Side) -> PathBuf {
        let root = &self.roots[usize::from(side == Side::Right)];
        let names = self.tree.names(n, side);
        names.fold(root.clone(), |dir, name| list::child(&dir, name))
    }

    /// `None`: cancelled.
    fn are_same(&self, n: u32, buffers: &mut [Vec<u8>; 2]) -> io::Result<Option<bool>> {
        let open = |side| {
            let file = read::open_sequential(&self.path(n, side))?;
            match read::is_cloud_only(&file)? {
                true => Err(read::cloud_only()),
                false => Ok(file),
            }
        };
        let (mut left, mut right) = (open(Side::Left)?, open(Side::Right)?);
        let [a, b] = buffers;
        loop {
            if self.stopped() {
                return Ok(None);
            }
            let (x, y) = (fill(&mut left, a)?, fill(&mut right, b)?);
            self.progress.read.fetch_add(x as u64, Relaxed);
            if a[..x] != b[..y] {
                return Ok(Some(false));
            }
            if x == 0 {
                return Ok(Some(true));
            }
        }
    }
}

/// Less than a full buffer only at the end.
fn fill(file: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

impl Visitor for Checker<'_> {
    /// Item, size, and whether there is anything to read.
    type Task = (u32, u64, bool);
    type Local = [Vec<u8>; 2];

    fn local(&self) -> Self::Local {
        [vec![0; BUFFER], vec![0; BUFFER]]
    }

    fn run(
        &self,
        (n, _, has_contents): Self::Task,
        buffers: &mut Self::Local,
        _: &mut dyn FnMut(&mut Vec<Self::Task>),
    ) {
        let same = if has_contents {
            self.are_same(n, buffers)
        } else {
            Ok(Some(true))
        };
        let state = match same {
            Ok(None) => return,
            Ok(Some(true)) => State::Same,
            Ok(Some(false)) => {
                let item = &self.tree.items()[n as usize];
                let date = |side| item.on(side).map_or(0, |f| f.modified);
                State::Different(self.clock.newer(date(Side::Left), date(Side::Right)))
            }
            Err(_) => State::Unknown(Why::Unreadable),
        };
        self.results.lock().push((n, state));
    }

    fn flush(&self, _: &mut Self::Local) {}

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

#[cfg(test)]
mod tests;
