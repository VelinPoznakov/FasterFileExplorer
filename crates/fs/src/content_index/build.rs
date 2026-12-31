//! Writes the index file for a folder. What has not changed is taken from the one before.
use super::file::{Header, Index, Page, RECORD, Stamp, Writer};
use super::grams::Grams;
use super::system::{self, Held, Identity, Loud, Quiet, Reading, SECOND, now};
use super::{Folder, INDEX, State, Store, chosen};
use crate::content::{self, Buffers, End};
use crate::list::{self, DirBuffer, RawEntry};
use crate::walk::{self, Visitor};
use fx_core::CancelToken;
use fx_core::entry::ATTR_ENCRYPTED;
use fx_core::settings::{Turn, try_turn};
use parking_lot::Mutex;
use std::cell::Cell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Few, so that the computer is left to others.
const THREADS: usize = 2;
const FILES_PER_TASK: usize = 64;
/// Larger files are always read by a search.
const LARGEST: u64 = 64 << 20;
/// The index files of all folders together do not get larger than this. Files that have no room are always read.
pub(super) const ROOM: u64 = 512 << 20;
/// How often to look whether the folder is still to be indexed.
const LOOK: Duration = Duration::from_secs(1);

/// The name of an index file until it is complete.
pub(super) const UNFINISHED: &str = "unfinished";

/// How to find out whether a file is still as it is in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trust {
    /// From the list of changes, where there is one.
    Changes,
    /// By looking at every file itself.
    Nothing,
}

enum Task {
    Folder(PathBuf),
    Files(Vec<Found>),
}

struct Found {
    path: PathBuf,
    id: u64,
    size: u64,
    modified: u64,
}

/// What is in the new index.
#[derive(Default)]
struct Taken {
    /// Every file once, whatever number of names it has, and whether its record comes from `base`.
    files: HashMap<u64, bool>,
    /// Bytes for all of them.
    size: u64,
}

struct Builder<'a> {
    /// The files of the index before and the sizes of their records.
    base: HashMap<u64, (Stamp, u64)>,
    /// Files of `base` that are different now, as far as that is known.
    changed: Arc<HashSet<u64>>,
    /// All of them are known, so that the others need not be looked at.
    is_followed: bool,
    writer: Writer,
    taken: Mutex<Taken>,
    /// For all records.
    room: u64,
    is_full: AtomicBool,
    folders: Mutex<Vec<u64>>,
    /// Folders of the program, in which something changes all the time.
    own: Vec<(PathBuf, Identity)>,
    /// Whether the folder is still to be indexed, and when to look again.
    is_chosen: &'a (dyn Fn() -> bool + Sync),
    next_look: Mutex<Instant>,
    is_dropped: AtomicBool,
    skipped: AtomicU64,
    done: &'a AtomicU64,
    too_fresh: u64,
    failed: Mutex<Option<io::Error>>,
    cancel: &'a CancelToken,
}

struct Local {
    dir: DirBuffer,
    content: Buffers,
    grams: Grams,
    page: Page,
    _quiet: Option<Quiet>,
}

/// What has become of a file.
#[derive(Debug, PartialEq, Eq)]
enum Done {
    /// Its record has been taken over or written, or it has been there already under another name.
    Taken,
    /// Not now, but perhaps another time.
    Skipped,
    /// A search has to read it.
    LeftOut,
}

/// With its share of what comes before a block, at most.
fn size_of_record(bits: usize) -> u64 {
    (RECORD + 8 + bits) as u64
}

/// Somebody may be waiting for this, and is not to wait for a thread that yields to all others.
fn close(file: File, held: Held) {
    // The last one goes first.
    let _loud = Loud::new();
    let _held = held;
    let _file = file;
}

impl Builder<'_> {
    fn folder(&self, dir: &Path, local: &mut Local, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        // A folder that cannot be read is left out, so searches read what is in it, if they can.
        let Some(_reading) = Reading::new(|| self.stopped()) else {
            return;
        };
        let (mut tasks, mut files, mut folders) = (Vec::new(), Vec::new(), Vec::new());
        let mut look = |item: &RawEntry<'_>, id| {
            if item.is_link() {
                return;
            }
            let entry = item.to_entry();
            let path = list::child(dir, entry.os_name());
            if item.is_dir() {
                if self.is_own(&path) {
                    return;
                }
                folders.push(id);
                tasks.push(Task::Folder(path));
            } else if !entry.is_cloud_only() && item.attrs & ATTR_ENCRYPTED == 0 {
                // What somebody has encrypted is not to be found in a file that is not.
                files.push(Found {
                    path,
                    id,
                    size: item.size,
                    modified: item.modified,
                });
                if files.len() == FILES_PER_TASK {
                    tasks.push(Task::Files(std::mem::take(&mut files)));
                }
            }
        };
        {
            // While it is open, nobody can rename those above it, and there is no way to notice that somebody wants to.
            let _loud = Loud::new();
            let _ = system::list(dir, &mut local.dir, &|| self.stopped(), &mut look);
        }
        if !files.is_empty() {
            tasks.push(Task::Files(files));
        }
        self.taken.lock().size += folders.len() as u64 * 8;
        self.folders.lock().append(&mut folders);
        spawn(&mut tasks);
    }

    fn is_own(&self, folder: &Path) -> bool {
        // Asking the drive takes longer than comparing names.
        let name = folder.file_name();
        let may_be = |own: &PathBuf| {
            let own = own.file_name().zip(name);
            own.is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        };
        self.own.iter().any(|(path, _)| may_be(path))
            && system::place(folder).is_some_and(|p| self.own.iter().any(|(_, own)| *own == p))
    }

    /// Now and then: whether all of this is still wanted.
    fn look_again(&self) {
        let Some(mut next) = self.next_look.try_lock() else {
            return;
        };
        if Instant::now() < *next {
            return;
        }
        if !(self.is_chosen)() {
            self.is_dropped.store(true, Ordering::Relaxed);
        }
        *next = Instant::now() + LOOK;
    }

    /// Make room for a record of this size. `None`: there is nothing more to do for this file.
    fn take(&self, id: u64, size: u64, is_kept: bool) -> Option<Done> {
        let mut taken = self.taken.lock();
        let all = taken.size + size;
        match taken.files.entry(id) {
            Entry::Occupied(_) => Some(Done::Taken),
            Entry::Vacant(_) if all > self.room => {
                self.is_full.store(true, Ordering::Relaxed);
                Some(Done::LeftOut)
            }
            Entry::Vacant(free) => {
                free.insert(is_kept);
                taken.size = all;
                None
            }
        }
    }

    fn keep(&self, id: u64, size: u64) -> Done {
        self.take(id, size, true).unwrap_or(Done::Taken)
    }

    /// Searches have to read it. That is noted, so that it is not tried again before it changes, and so that its changes do
    /// not count.
    fn leave(&self, id: u64, stamp: Stamp, local: &mut Local) -> Done {
        self.take(id, size_of_record(0), false).unwrap_or_else(|| {
            local.page.add_unknown(id, stamp);
            Done::LeftOut
        })
    }

    fn file(&self, found: &Found, local: &mut Local) -> io::Result<Done> {
        if found.size > LARGEST {
            // Only the list of changes has a use for this.
            if !system::FOLLOWS {
                return Ok(Done::LeftOut);
            }
            let stamp = Stamp {
                size: found.size,
                modified: found.modified,
                ..Stamp::default()
            };
            return Ok(self.leave(found.id, stamp, local));
        }
        if self.is_followed
            && !self.changed.contains(&found.id)
            && let Some((known, size)) = self.base.get(&found.id)
            && (known.size, known.modified) == (found.size, found.modified)
        {
            return Ok(self.keep(found.id, *size));
        }
        // Somebody has it open and may be writing to it.
        let Some(mut held) = system::look(&found.path)? else {
            return Ok(Done::Skipped);
        };
        let (id, before) = (held.id, held.stamp);
        if let Some((known, size)) = self.base.get(&id)
            && *known == before
            && !self.changed.contains(&id)
        {
            return Ok(self.keep(id, *size));
        }
        // Also after the clock has been set back.
        if before.changed.max(before.modified) + self.too_fresh > now() {
            return Ok(Done::Skipped);
        }
        if self.taken.lock().files.contains_key(&id) {
            return Ok(Done::Taken);
        }
        if self.is_full.load(Ordering::Relaxed) {
            return Ok(Done::LeftOut);
        }
        let mut file = system::open(&found.path)?;
        if !held.is(&file)? {
            return Ok(Done::Skipped);
        }
        held.settle()?;
        if held.is_in_the_way() {
            close(file, held);
            return Ok(Done::Skipped);
        }
        local.grams.clear();
        let (interrupted, damaged) = (Cell::new(false), Cell::new(false));
        let grams = &mut local.grams;
        let end = content::read_texts(
            &mut file,
            &mut local.content,
            false,
            0,
            &|| {
                let is_wanted = || self.stopped() || system::is_paused() || held.is_in_the_way();
                interrupted.set(interrupted.get() || is_wanted());
                interrupted.get()
            },
            &mut |piece, begins| {
                damaged.set(damaged.get() || grams.add(piece, begins).is_err());
                damaged.get() || grams.are_too_many()
            },
        );
        let is_same = !interrupted.get() && end.is_ok() && held.is(&file)?;
        close(file, held);
        let end = end?;
        if !is_same {
            return Ok(Done::Skipped);
        }
        if end == End::Enough {
            return Ok(self.leave(id, before, local));
        }
        // Nothing is ever found in a binary file, as in an empty one.
        let size = size_of_record(local.grams.len());
        Ok(self.take(id, size, false).unwrap_or_else(|| {
            local.page.add(id, before, |out| local.grams.write(out));
            Done::Taken
        }))
    }

    fn send(&self, page: &mut Page) {
        if let Err(e) = self.writer.write(page) {
            self.failed.lock().get_or_insert(e);
        }
    }
}

impl Visitor for Builder<'_> {
    type Task = Task;
    type Local = Local;

    fn local(&self) -> Local {
        Local {
            dir: DirBuffer::new(),
            content: Buffers::new(),
            grams: Grams::new(),
            page: Page::default(),
            _quiet: Quiet::new(),
        }
    }

    fn run(&self, task: Task, local: &mut Local, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        let files = match task {
            Task::Folder(dir) => return self.folder(&dir, local, spawn),
            Task::Files(files) => files,
        };
        for found in &files {
            self.look_again();
            // Nobody can rename a folder while a file in it is open.
            let Some(_reading) = Reading::new(|| self.stopped()) else {
                return;
            };
            match self.file(found, local) {
                Ok(Done::Skipped) => {
                    self.skipped.fetch_add(1, Ordering::Relaxed);
                }
                // A file that cannot be read cannot be searched either, and if that changes, it is not in the index.
                Ok(Done::Taken | Done::LeftOut) | Err(_) => (),
            }
            self.done.fetch_add(1, Ordering::Relaxed);
            if local.page.is_full() {
                self.send(&mut local.page);
            }
            if self.stopped() {
                return;
            }
        }
    }

    fn flush(&self, local: &mut Local) {
        self.send(&mut local.page);
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
            || self.is_dropped.load(Ordering::Relaxed)
            || self.failed.lock().is_some()
    }
}

impl Store {
    /// Only one program at a time writes index files. Not without their folder: see `chosen::forget`.
    pub(super) fn turn(&self) -> Option<Turn> {
        try_turn(&self.dir.join(UNFINISHED))
    }

    /// How large the index file of this folder may get.
    pub(super) fn room_for(&self, place: Identity) -> u64 {
        self.room - self.size(Some(place)).min(self.room)
    }

    /// Bytes in all index files, without that for `but`.
    pub(super) fn size(&self, but: Option<Identity>) -> u64 {
        let but = but.map(|p| self.path(p));
        let entries = std::fs::read_dir(&self.dir).into_iter().flatten().flatten();
        entries
            .filter(|e| {
                let path = e.path();
                path.extension().is_some_and(|e| e == INDEX) && Some(path) != but
            })
            .filter_map(|e| Some(e.metadata().ok()?.len()))
            .sum()
    }

    /// Write a new index file for `folder`.
    pub(super) fn build(
        &self,
        folder: &Folder,
        trust: Trust,
        cancel: &CancelToken,
        _turn: &Turn,
    ) -> io::Result<()> {
        let root = &folder.path;
        let place = system::place(root).ok_or(io::ErrorKind::Unsupported)?;
        let stop = || cancel.is_cancelled();
        let is_chosen = || chosen::is_chosen(&self.dir, root);
        if !is_chosen() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // Before anything is read: whatever changes from now on is changed in the new index as well.
        let (journal, _, next) = system::position(root)?;
        let begun = now();
        let (mut index, changed) = match self.current(folder, place, &stop) {
            Ok((index, changed)) => (Some(index), Some(changed)),
            Err(_) => (self.open(place).ok(), None),
        };
        // The positions of the files would mean nothing in another list.
        index = index.filter(|i| i.header.journal == journal);
        // Without a list of changes nothing has been said about any file.
        let is_followed = system::FOLLOWS && trust == Trust::Changes && changed.is_some();
        let mut base = HashMap::new();
        if let Some(open) = &mut index {
            let read = open.read(&stop, &mut |r| {
                let bits = r.bits.map_or(0, <[u8]>::len);
                base.insert(r.id, (r.stamp, size_of_record(bits)));
            });
            if read.is_err() {
                base.clear();
                index = None;
            }
        }
        let verified = match &index {
            Some(index) if is_followed => index.header.verified,
            _ => begun,
        };

        // Nobody else is writing: this is from a program that has ended too early.
        let unfinished = self.dir.join(UNFINISHED);
        let _ = std::fs::remove_file(&unfinished);
        folder.done.store(0, Ordering::Relaxed);
        let builder = Builder {
            base,
            changed: changed.unwrap_or_default(),
            is_followed,
            writer: Writer::new(File::create(&unfinished)?)?,
            taken: Mutex::default(),
            room: self.room_for(place),
            is_full: AtomicBool::new(false),
            folders: Mutex::new(vec![place.id]),
            own: self
                .own
                .iter()
                .filter_map(|f| Some((f.clone(), system::place(f)?)))
                .collect(),
            is_chosen: &is_chosen,
            next_look: Mutex::new(Instant::now() + LOOK),
            is_dropped: AtomicBool::new(false),
            skipped: AtomicU64::new(0),
            done: &folder.done,
            too_fresh: self.too_fresh,
            failed: Mutex::default(),
            cancel,
        };
        walk::run_on(&builder, vec![Task::Folder(root.clone())], THREADS);
        let header = Header {
            volume: place.volume,
            root: place.id,
            journal,
            next,
            written: begun,
            verified,
            skipped: builder.skipped.load(Ordering::Relaxed),
            ..Header::default()
        };
        let result = Self::finish(builder, index, header).and_then(|is_new| {
            if is_new {
                chosen::while_chosen(&self.dir, root, || {
                    std::fs::rename(&unfinished, self.path(place))
                })?;
            }
            Ok(is_new)
        });
        if !matches!(result, Ok(true)) {
            let _ = std::fs::remove_file(&unfinished);
        }
        result.map(drop)
    }

    /// Returns whether there is anything new in it.
    fn finish(builder: Builder<'_>, base: Option<Index>, header: Header) -> io::Result<bool> {
        let cancel = builder.cancel;
        if cancel.is_cancelled() || builder.is_dropped.into_inner() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(e) = builder.failed.into_inner() {
            return Err(e);
        }
        let taken = builder.taken.into_inner().files;
        let kept = taken.values().filter(|is_kept| **is_kept).count();
        // With a list of changes, the position in it is new in any case.
        if !system::FOLLOWS
            && let Some(base) = &base
            && kept as u64 == base.header.files
            && builder.writer.is_empty()
        {
            return Ok(false);
        }
        if let Some(mut base) = base.filter(|_| kept > 0) {
            let (mut page, mut result) = (Page::default(), Ok(()));
            base.read(&|| cancel.is_cancelled(), &mut |record| {
                if result.is_ok() && taken.get(&record.id) == Some(&true) {
                    match record.bits {
                        Some(bits) => page.add(record.id, record.stamp, |out| out.extend(bits)),
                        None => page.add_unknown(record.id, record.stamp),
                    }
                    if page.is_full() {
                        result = builder.writer.write(&mut page);
                    }
                }
            })?;
            result?;
            builder.writer.write(&mut page)?;
        }
        let folders = builder.folders.into_inner();
        builder.writer.finish(header, &folders).map(|_| true)
    }
}

/// Between two index files for a folder, at least. Without a list of changes, all files are looked at to find out whether
/// there is anything to do.
const REST: Duration = Duration::from_secs(if system::FOLLOWS { 10 * 60 } else { 60 * 60 });
/// Making one takes at most this share of the time.
const SHARE: u32 = 50;
const HOUR: u64 = 60 * 60 * SECOND;
const DAY: u64 = 24 * HOUR;
/// Even a single change is brought into the index after this time.
const SOON: u64 = DAY;
/// Then every file is looked at itself again: another system may have written to the drive.
const MAX_AGE: u64 = 7 * DAY;
/// So many files are read by a search without anybody noticing.
const FEW: u64 = 50;
/// All index files together: so many bytes are written in a day at most. Each time it is a whole file, however little has
/// changed.
const DAILY: u64 = 2 << 30;

/// How long to leave an index alone after one that took so long to make.
pub(super) fn rest(took: Duration) -> Duration {
    REST.max(took.saturating_mul(SHARE))
}

/// Whether it is time for a new index, and how to make it. `known`: the one there is, if all changes since are known.
/// `list`: the first and the last position in the list of changes. `size`: of all index files.
pub(super) fn need(known: Option<&State>, list: (i64, i64), size: u64, now: u64) -> Option<Trust> {
    let Some(known) = known else {
        return Some(Trust::Nothing);
    };
    let header = &known.header;
    // Both also after the clock was set back.
    let age = now.wrapping_sub(header.written);
    if age < size.saturating_mul(DAY / SECOND) / DAILY * SECOND {
        return None;
    }
    if now.wrapping_sub(header.verified) > MAX_AGE {
        return Some(Trust::Nothing);
    }
    // Without those that could not be looked at: they may never be free.
    let waiting = (known.changed.len() + known.new.len()) as u64;
    // The next start of the program needs all changes since then.
    let is_far = header.next - list.0 < (list.1 - list.0) / 4;
    let is_time = if system::FOLLOWS {
        waiting >= FEW.max(header.files / 100) || waiting > 0 && age > SOON || is_far && age > HOUR
    } else {
        // Only looking tells whether anything has changed.
        true
    };
    is_time.then_some(Trust::Changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_index_when_it_is_worth_it() {
        let now = 1000 * HOUR;
        let list = (0, 1000);
        let need = |hours: u64, days: u64, changed: usize, size| {
            let state = State {
                header: Header {
                    written: now - hours * HOUR,
                    verified: now - days * DAY,
                    files: 10_000,
                    skipped: 1000,
                    next: 900,
                    ..Header::default()
                },
                len: 0,
                files: Vec::new(),
                always: Vec::new(),
                folders: Vec::new(),
                next: 0,
                changed: Arc::new((0..changed as u64).collect()),
                new: HashSet::new(),
            };
            super::need(Some(&state), list, size, now)
        };
        let (small, large) = (1 << 20, ROOM);
        assert_eq!(super::need(None, list, large, now), Some(Trust::Nothing));
        assert_eq!(need(1, 8, 0, small), Some(Trust::Nothing));
        assert_eq!(need(1, 0, 100, small), Some(Trust::Changes));
        assert_eq!(need(25, 1, 1, large), Some(Trust::Changes));
        // A large one is written four times a day.
        assert_eq!((need(5, 8, 0, large), need(5, 0, 100, large)), (None, None));
        assert_eq!(need(7, 0, 100, large), Some(Trust::Changes));
        if system::FOLLOWS {
            assert_eq!(
                (need(23, 1, 1, small), need(200, 1, 0, small)),
                (None, None)
            );
        }
        assert_eq!(rest(Duration::from_secs(1)), REST);
        assert_eq!(rest(Duration::from_secs(600)), Duration::from_secs(30_000));
    }
}
