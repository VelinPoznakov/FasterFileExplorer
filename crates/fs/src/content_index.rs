//! Remembers which words may be in the text files of some folders that the user has chosen, so that a search for text need
//! not read all of them.
//!
//! It only ever says which files *cannot* contain what is wanted. All others are read as they are without it, and so is
//! every file of which it is not certain that it still is as it was when it was indexed. So the results are the same with
//! and without it, but for one thing: what a program writes to a file by way of its memory (a mapping) is noticed only when
//! the system writes it to the drive. How a changed file is noticed depends on the system: see `system`.
//!
//! For each file there is a number for every three characters in a row (see `grams`), and no text. Names are not needed
//! either: files are known by the numbers that the file system gives them.
//!
//! The index is read from its file when a search begins, one piece at a time. What stays in memory is 8 bytes for each file
//! and folder, about 0.1 MB for 10,000 files; during a search it is up to 0.3 MB more, and during an update up to 2 MB.
mod build;
mod chosen;
mod file;
mod grams;
mod keeper;
#[cfg_attr(windows, path = "content_index/windows.rs")]
#[cfg_attr(target_os = "macos", path = "content_index/macos.rs")]
mod system;

pub use chosen::{choose, forget};
pub use keeper::{Status, start, status, stop};

use crate::content::Needles;
use crate::list;
use file::{Header, Index, Stamp};
use fx_core::Entry;
use fx_core::text::name_key;
use grams::Wanted;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use system::Identity;

/// The index files in one folder.
pub(crate) struct Store {
    dir: PathBuf,
    folders: Vec<Folder>,
    /// Files changed in this time before now are left for later: two changes one after the other may have the same date.
    too_fresh: u64,
    /// Bytes for all index files.
    room: u64,
    /// Folders of the program itself, which are not indexed.
    own: Vec<PathBuf>,
}

/// One that the user has chosen.
struct Folder {
    path: PathBuf,
    state: Mutex<Option<State>>,
    /// As the last look at it has found it.
    status: Mutex<Status>,
    /// Files looked at so far while an index is being made.
    done: AtomicU64,
}

/// What is known about an index file and about what has happened since it was written.
struct State {
    header: Header,
    len: u64,
    /// Sorted.
    files: Vec<u64>,
    /// Those that are read anyway, so that it does not matter whether they change. Sorted.
    always: Vec<u64>,
    /// Sorted.
    folders: Vec<u64>,
    /// Up to here the changes are known.
    next: i64,
    /// Files in the index that may have changed.
    changed: Arc<HashSet<u64>>,
    /// Items that have changed in the folders and are not in the index.
    new: HashSet<u64>,
}

impl State {
    fn load(index: &mut Index, stop: &dyn Fn() -> bool) -> io::Result<Self> {
        let mut files = Vec::with_capacity(index.header.files.min(1 << 20) as usize);
        let mut always = Vec::new();
        let mut folders = index.read(stop, &mut |record| match record.bits {
            Some(_) => files.push(record.id),
            None => always.push(record.id),
        })?;
        files.sort_unstable();
        always.sort_unstable();
        folders.sort_unstable();
        Ok(Self {
            header: index.header,
            len: index.len,
            files,
            always,
            folders,
            next: index.header.next,
            changed: Arc::default(),
            new: HashSet::new(),
        })
    }

    /// Catch up. After an error nothing of this is any good.
    fn follow(&mut self, folder: &Path) -> io::Result<()> {
        let changed = Arc::make_mut(&mut self.changed);
        let mut each = |item: u64, parent: u64, is_folder: bool| {
            if !is_folder && self.files.binary_search(&item).is_ok() {
                changed.insert(item);
            } else if self.folders.binary_search(&parent).is_ok()
                && self.always.binary_search(&item).is_err()
            {
                self.new.insert(item);
            }
        };
        self.next = system::follow(folder, self.header.journal, self.next, &mut each)?;
        Ok(())
    }
}

impl Store {
    pub fn new(dir: PathBuf, folders: Vec<PathBuf>) -> Self {
        let folder = |path| Folder {
            path,
            state: Mutex::default(),
            status: Mutex::new(Status::Waiting),
            done: AtomicU64::new(0),
        };
        Self {
            dir,
            folders: folders.into_iter().map(folder).collect(),
            too_fresh: 2 * system::SECOND,
            room: build::ROOM,
            own: Vec::new(),
        }
    }

    fn path(&self, place: Identity) -> PathBuf {
        path(&self.dir, place)
    }

    /// The index file of a folder, if it is a good one.
    fn open(&self, place: Identity) -> io::Result<Index> {
        let index = Index::open(File::open(self.path(place))?)?;
        if (index.header.volume, index.header.root) != (place.volume, place.id) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(index)
    }

    /// The index of a folder, and which of its files may have changed up to now. An error if there is none, or if some
    /// changes are not known.
    fn current(
        &self,
        folder: &Folder,
        place: Identity,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<(Index, Arc<HashSet<u64>>)> {
        let mut state = folder.state.lock();
        // Taken out: whatever goes wrong, it is gone. Several windows can be programs of their own, and one of them may
        // have written a new file.
        let before = state.take();
        let mut index = self.open(place)?;
        let mut now = match before.filter(|s| s.header == index.header) {
            Some(now) => now,
            None => {
                let (id, first, next) = system::position(&folder.path)?;
                if id != index.header.journal || !(first..=next).contains(&index.header.next) {
                    return Err(io::ErrorKind::NotFound.into());
                }
                State::load(&mut index, stop)?
            }
        };
        now.follow(&folder.path)?;
        let changed = now.changed.clone();
        *state = Some(now);
        Ok((index, changed))
    }

    /// What files in this folder cannot contain `wanted`.
    fn rule_out(
        &self,
        folder: &Folder,
        wanted: &Wanted,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<RuledOut> {
        let place = system::place(&folder.path).ok_or(io::ErrorKind::Unsupported)?;
        let volume = system::volume_now(&folder.path, place).ok_or(io::ErrorKind::NotFound)?;
        let (mut index, changed) = self.current(folder, place, stop)?;
        let mut files = Vec::new();
        index.without(wanted, stop, &mut |id, stamp| {
            if !changed.contains(&id) {
                files.push((id, stamp));
            }
        })?;
        files.sort_unstable_by_key(|f| f.0);
        Ok(RuledOut { volume, files })
    }
}

/// The ending of index files.
const INDEX: &str = "text";

fn path(dir: &Path, place: Identity) -> PathBuf {
    let Identity { volume, id } = place;
    dir.join(format!("{volume:016x}-{id:016x}.{INDEX}"))
}

struct RuledOut {
    volume: u64,
    /// Sorted by their numbers.
    files: Vec<(u64, Stamp)>,
}

impl RuledOut {
    fn contains(&self, id: Identity, now: &Stamp) -> bool {
        let known = |at: usize| system::is_same(&self.files[at].1, now);
        id.volume == self.volume
            && self
                .files
                .binary_search_by_key(&id.id, |f| f.0)
                .is_ok_and(known)
    }
}

/// Which files a search need not read. It does not wait for that: while the index is being read, files are read as they are
/// without it.
pub(crate) struct Filter(Vec<Arc<OnceLock<RuledOut>>>);

impl Filter {
    /// `None` if there is nothing that could help with a search for `needles` below `roots`.
    pub fn new(roots: &[PathBuf], needles: &Needles) -> Option<Self> {
        if needles.is_empty() {
            return None;
        }
        Self::with(&keeper::store()?, roots, needles, false)
    }

    fn with(store: &Arc<Store>, roots: &[PathBuf], needles: &Needles, wait: bool) -> Option<Self> {
        let wanted = Arc::new(Wanted::new(needles.folded())?);
        let roots: Vec<PathBuf> = roots.iter().map(|r| key(r)).collect();
        let mut slots = Vec::new();
        for (at, folder) in store.folders.iter().enumerate() {
            let folder = key(&folder.path);
            if !roots
                .iter()
                .any(|r| r.starts_with(&folder) || folder.starts_with(r))
            {
                continue;
            }
            let slot = Arc::new(OnceLock::new());
            slots.push(slot.clone());
            let (store, wanted) = (store.clone(), wanted.clone());
            let open = move || {
                // Nobody else has it any more when the search is over.
                let stop = || Arc::strong_count(&slot) == 1;
                if let Ok(files) = store.rule_out(&store.folders[at], &wanted, &stop) {
                    let _ = slot.set(files);
                }
            };
            if wait {
                open();
            } else {
                // Without a thread there is no index, which is only slower.
                let thread = std::thread::Builder::new().name("fx-text-open".into());
                let _ = thread.spawn(open);
            }
        }
        (!slots.is_empty()).then_some(Self(slots))
    }

    /// Whether it is certain that `file` does not contain the needles. `path` is the same file.
    pub fn rules_out(&self, file: &Entry, path: &Path, identity: Option<Identity>) -> bool {
        let mut ready = self.0.iter().filter_map(|slot| slot.get()).peekable();
        if ready.peek().is_none() {
            return false;
        }
        let state = system::state_now(file, path, identity);
        state.is_some_and(|(id, now)| ready.any(|r| r.contains(id, &now)))
    }
}

/// For comparing folders by their names. If one has several, the index does not help.
fn key(folder: &Path) -> PathBuf {
    name_key(&list::verbatim(folder).to_string_lossy()).into()
}

#[cfg(test)]
mod tests;
