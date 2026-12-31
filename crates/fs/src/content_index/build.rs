//! Writes the index file for a folder. What has not changed is taken from the one before.
use super::file::{Header, Index, Page, Stamp, Writer};
use super::grams::Grams;
use super::system::{self, Quiet, Reading, SECOND, now};
use super::{Folder, State, Store};
use crate::content::{self, Buffers, End};
use crate::list::{self, DirBuffer};
use crate::walk::{self, Visitor};
use fx_core::CancelToken;
use parking_lot::Mutex;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Few, so that the computer is left to others.
const THREADS: usize = 2;
const FILES_PER_TASK: usize = 64;
/// Larger files are always read by a search.
const LARGEST: u64 = 64 << 20;
/// An index does not get larger than this. Files that have no room in it are always read.
const ROOM: u64 = 512 << 20;

/// The name of an index file until it is complete.
pub(super) const UNFINISHED: &str = "unfinished";
pub(super) const LOCK: &str = "lock";

/// How to find out whether a file is still as it is in the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trust {
    /// From the list of changes, where there is one.
    Changes,
    /// By looking at every file itself.
    Nothing,
}

/// Only one program at a time writes index files. Not without their folder: see `keeper::forget`.
pub(super) struct Turn(#[expect(dead_code, reason = "holds the lock")] File);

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

struct Builder<'a> {
    base: HashMap<u64, Stamp>,
    /// Files of `base` that may be different now. `None`: any of them.
    changed: Option<Arc<HashSet<u64>>>,
    writer: Writer,
    /// Files whose records are to be taken from `base`.
    keep: Mutex<HashSet<u64>>,
    folders: Mutex<Vec<u64>>,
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
    Added,
    Kept(u64),
    /// Not now, but perhaps another time.
    Skipped,
    /// A search has to read it.
    LeftOut,
}

impl Builder<'_> {
    fn folder(&self, dir: &Path, local: &mut Local, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        // A folder that cannot be read is left out, so searches read what is in it, if they can.
        let Some(_reading) = Reading::new(|| self.stopped()) else {
            return;
        };
        let (mut tasks, mut files, mut folders) = (Vec::new(), Vec::new(), Vec::new());
        let _ = system::list(dir, &mut local.dir, &|| self.stopped(), &mut |item, id| {
            if item.is_link() {
                return;
            }
            let entry = item.to_entry();
            let path = list::child(dir, entry.os_name());
            if item.is_dir() {
                folders.push(id);
                tasks.push(Task::Folder(path));
            } else if !entry.is_cloud_only() {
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
        });
        if !files.is_empty() {
            tasks.push(Task::Files(files));
        }
        self.folders.lock().append(&mut folders);
        spawn(&mut tasks);
    }

    fn file(&self, found: &Found, local: &mut Local) -> io::Result<Done> {
        if found.size > LARGEST {
            return Ok(Done::LeftOut);
        }
        if let Some(changed) = &self.changed
            && !changed.contains(&found.id)
            && let Some(known) = self.base.get(&found.id)
            && (known.size, known.modified) == (found.size, found.modified)
        {
            return Ok(Done::Kept(found.id));
        }
        // Somebody has it open and may be writing to it.
        let Some((id, before)) = system::look(&found.path)? else {
            return Ok(Done::Skipped);
        };
        let is_known = self.base.get(&id) == Some(&before);
        if is_known && self.changed.as_ref().is_none_or(|c| !c.contains(&id)) {
            return Ok(Done::Kept(id));
        }
        // Also after the clock has been set back.
        if before.changed.max(before.modified) + self.too_fresh > now() {
            return Ok(Done::Skipped);
        }
        if self.writer.len() > ROOM {
            return Ok(Done::LeftOut);
        }
        let mut file = system::open(&found.path)?;
        if system::state(&file)? != (id, before) {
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
                interrupted.set(interrupted.get() || self.stopped() || system::is_paused());
                interrupted.get()
            },
            &mut |piece, begins| {
                damaged.set(damaged.get() || grams.add(piece, begins).is_err());
                damaged.get() || grams.are_too_many()
            },
        )?;
        if interrupted.get() || system::state(&file)? != (id, before) {
            return Ok(Done::Skipped);
        }
        if end == End::Enough {
            return Ok(Done::LeftOut);
        }
        // Nothing is ever found in a binary file, as in an empty one.
        local.page.add(id, before, |out| local.grams.write(out));
        Ok(Done::Added)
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
        let mut kept = Vec::new();
        for found in &files {
            // Nobody can rename a folder while a file in it is open.
            let Some(_reading) = Reading::new(|| self.stopped()) else {
                return;
            };
            match self.file(found, local) {
                Ok(Done::Kept(id)) => kept.push(id),
                Ok(Done::Skipped) => {
                    self.skipped.fetch_add(1, Ordering::Relaxed);
                }
                // A file that cannot be read cannot be searched either, and if that changes, it is not in the index.
                Ok(Done::Added | Done::LeftOut) | Err(_) => (),
            }
            self.done.fetch_add(1, Ordering::Relaxed);
            if local.page.is_full() {
                self.send(&mut local.page);
            }
            if self.stopped() {
                return;
            }
        }
        self.keep.lock().extend(kept);
    }

    fn flush(&self, local: &mut Local) {
        self.send(&mut local.page);
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.failed.lock().is_some()
    }
}

impl Store {
    pub(super) fn turn(&self) -> Option<Turn> {
        let file = File::create(self.dir.join(LOCK)).ok()?;
        file.try_lock().is_ok().then_some(Turn(file))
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
        // Before anything is read: whatever changes from now on is changed in the new index as well.
        let (journal, _, next) = system::position(root)?;
        let begun = now();
        let known = match trust {
            Trust::Changes => self.current(folder, place, &stop).ok(),
            Trust::Nothing => None,
        };
        let (mut index, changed) = match known {
            Some((index, changed)) => (Some(index), Some(changed)),
            None => (self.open(place).ok(), None),
        };
        // Without a list of changes nothing has been said about any file.
        let changed = changed.filter(|_| system::FOLLOWS);
        let mut base = HashMap::new();
        if let Some(open) = &mut index {
            let read = open.read(&stop, &mut |r| {
                base.insert(r.id, r.stamp);
            });
            if read.is_err() {
                base.clear();
                index = None;
            }
        }
        let verified = match &index {
            Some(index) if changed.is_some() => index.header.verified,
            _ => begun,
        };

        // Nobody else is writing: this is from a program that has ended too early.
        let unfinished = self.dir.join(UNFINISHED);
        let _ = std::fs::remove_file(&unfinished);
        folder.done.store(0, Ordering::Relaxed);
        let builder = Builder {
            base,
            changed,
            writer: Writer::new(File::create(&unfinished)?)?,
            keep: Mutex::default(),
            folders: Mutex::new(vec![place.id]),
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
                std::fs::rename(&unfinished, self.path(place))?;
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
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Some(e) = builder.failed.into_inner() {
            return Err(e);
        }
        let keep = builder.keep.into_inner();
        // With a list of changes, the position in it is new in any case.
        if !system::FOLLOWS
            && let Some(base) = &base
            && keep.len() as u64 == base.header.files
            && builder.writer.is_empty()
        {
            return Ok(false);
        }
        if let Some(mut base) = base.filter(|_| !keep.is_empty()) {
            let (mut page, mut result) = (Page::default(), Ok(()));
            base.read(&|| cancel.is_cancelled(), &mut |record| {
                if result.is_ok() && keep.contains(&record.id) {
                    page.add(record.id, record.stamp, |out| out.extend(record.bits));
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

/// Between two index files for a folder, at least. Making one takes at most this share of the time.
const REST: Duration = Duration::from_secs(10 * 60);
const SHARE: u32 = 50;
/// Even a single change is brought into the index after this time.
const SOON: u64 = 60 * 60 * SECOND;
/// Then every file is looked at itself again: another system may have written to the drive.
const MAX_AGE: u64 = 7 * 24 * 60 * 60 * SECOND;
/// So many files are read by a search without anybody noticing.
const FEW: u64 = 50;

/// How long to leave an index alone after one that took so long to make.
pub(super) fn rest(took: Duration) -> Duration {
    REST.max(took.saturating_mul(SHARE))
}

/// Whether it is time for a new index, and how to make it. `known`: the one there is, if all changes since are known.
/// `list`: the first and the last position in the list of changes.
pub(super) fn need(known: Option<&State>, list: (i64, i64), now: u64) -> Option<Trust> {
    let Some(known) = known else {
        return Some(Trust::Nothing);
    };
    let header = &known.header;
    // Also after the clock was set back.
    if now.wrapping_sub(header.verified) > MAX_AGE {
        return Some(Trust::Nothing);
    }
    let waiting = (known.changed.len() + known.new.len()) as u64 + header.skipped;
    let is_old = now.wrapping_sub(header.written) > SOON;
    // The next start of the program needs all changes since then.
    let is_far = header.next - list.0 < (list.1 - list.0) / 4;
    let is_time = if system::FOLLOWS {
        waiting >= FEW.max(header.files / 100) || waiting > 0 && is_old || is_far && is_old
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
        let hour = 60 * 60 * SECOND;
        let now = 1000 * hour;
        let list = (0, 1000);
        let need = |hours: u64, days: u64, changed: usize, skipped| {
            let state = State {
                header: Header {
                    written: now - hours * hour,
                    verified: now - days * 24 * hour,
                    files: 10_000,
                    skipped,
                    next: 900,
                    ..Header::default()
                },
                len: 0,
                files: Vec::new(),
                folders: Vec::new(),
                next: 0,
                changed: Arc::new((0..changed as u64).collect()),
                new: HashSet::new(),
            };
            need(Some(&state), list, now)
        };
        assert_eq!(super::need(None, list, now), Some(Trust::Nothing));
        assert_eq!(need(0, 8, 0, 0), Some(Trust::Nothing));
        assert_eq!(need(0, 0, 100, 0), Some(Trust::Changes));
        assert_eq!(need(2, 0, 0, 1), Some(Trust::Changes));
        if system::FOLLOWS {
            assert_eq!((need(2, 1, 0, 0), need(0, 0, 60, 30)), (None, None));
        }
        assert_eq!(rest(Duration::from_secs(1)), REST);
        assert_eq!(rest(Duration::from_secs(60)), Duration::from_secs(3000));
    }
}
