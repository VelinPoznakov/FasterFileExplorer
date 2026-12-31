//! Our own copy engine, also used for moves to another volume (copy, verify, then delete the originals).
//!
//! The trees are read once, all name collisions are put to the user as one question, and only then the work starts.
//! What it never does: overwrite anything the user has not agreed to, or that has changed since they did; follow a path
//! that has come to lead elsewhere; leave a large half-written file under its final name; or delete an original that is
//! not safely at its new place.
use super::crew::{Crew, READ_AT_ONCE};
use super::disk::{self, Trouble, Volume};
use super::held::{self, Entry, Facts, Holds, Id, Lent, Pinned, Temporary, Unfinished};
use super::large;
use super::names::{NameSet, copy_name, free_name, taken_in};
use super::same::{self, Side};
use super::sink::Shared;
use super::{Engine, How, Leftover, NOT_FOUND, Shown, real};
use crate::util::{literal, plain, pump_pending};
use fx_core::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use fx_core::ops::{Conflict, ConflictSide, OpRecord, Resolution};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString, c_void};
use std::mem::ManuallyDrop;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{
    COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_CALLBACK_STREAM_FINISHED, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE,
};

/// From this size on a file counts as big: at most two of them are copied at the same time.
const BIG: u64 = 8 << 20;
/// The same for drives that work at many places at once. Such a file is copied by several threads already. (30 videos of
/// 20 MB: 0.14 s instead of 0.20 with two at a time.)
const BIG_FAST: u64 = large::WORTH;
/// The same for drives that are to write one larger file at a time (`Volume::one_by_one`). On a USB stick files below that
/// were faster two at a time, pictures of some megabytes one by one.
const BIG_ALONE: u64 = 1 << 20;
/// From this size on a file gets its final name only when it is complete. For smaller ones the extra step takes about as
/// long as the copy itself (5000 small files: 3.8 s without, 5.9 s with it).
const LARGE: u64 = 1 << 20;

const NOT_SAFE: &str = "The item was copied, but it could not be made sure that the copy would survive a power failure. \
     So the original was kept.";

/// What to do about a name that is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Merge folders, ask about files.
    Ask,
    /// Give selected items a new name right away.
    NewName,
    /// Report an error (exact moves).
    Fail,
}

/// An item to copy or move, and the name it is to get.
pub struct Item {
    pub source: PathBuf,
    pub name: OsString,
    /// What it was like a moment ago, if somebody has looked already. Good enough for planning: whoever changes something
    /// compares the identity through an open handle first.
    pub seen: Option<Facts>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    New,
    Replace,
    Skip,
}

struct Folder {
    /// Free of links, as is `target`.
    source: PathBuf,
    source_id: Id,
    /// Known once the folder it is in has been dealt with.
    target: PathBuf,
    target_id: Option<Id>,
    /// Name at the destination.
    name: OsString,
    /// `None`: a folder that selected items are in, which stands for the destination folder.
    parent: Option<usize>,
    root: usize,
    depth: usize,
    attrs: u32,
    /// Set only for folders that stay empty; others get a new time anyway when they are filled.
    modified: Option<u64>,
    is_link: bool,
    /// The target exists and gets the contents.
    merge: bool,
    /// What there is in the target, if it exists and there are many items to go there.
    names: Option<Arc<NameSet>>,
    skip: bool,
    /// Created by us.
    created: bool,
    /// Could not be read or created without more rights.
    denied: bool,
}

impl Folder {
    /// Ready to receive its contents.
    fn ready(&self) -> bool {
        self.target_id.is_some() && !self.skip && !self.denied
    }
}

struct File {
    folder: usize,
    name: OsString,
    new_name: Option<OsString>,
    root: usize,
    size: u64,
    modified: u64,
    is_link: bool,
    fate: Fate,
    /// The file that is in the way, as it was shown to the user.
    shown: Option<Facts>,
    done: OnceLock<Done>,
}

/// Set once a file has been copied.
struct Done {
    /// What the original was like then.
    before: Facts,
    /// For moves: what the copy was like right after it had been made, if that is certain.
    placed: Option<Facts>,
    /// The copy had another name until it was complete, and that change may not be on the disk yet.
    renamed: bool,
}

#[derive(Clone, Copy, Debug)]
enum Node {
    Folder(usize),
    File(usize),
}

/// A collision, with everything needed to recognise the item in the way later on.
struct Collision {
    node: Node,
    conflict: Conflict,
    there: Facts,
}

struct Root {
    source: PathBuf,
    node: Node,
    /// Something at the destination has been created or changed for it.
    touched: AtomicBool,
    /// Something of the original has been deleted.
    shrunk: AtomicBool,
}

pub struct Copying<'a> {
    shared: &'a Shared,
    dest_dir: &'a Path,
    dest: Shown,
    taken: Taken,
    /// Delete the originals afterwards.
    moving: bool,
    /// Compare each copy with its original.
    check: bool,
    volume: Volume,
    /// Its number. A folder that is merged can be a link to another one, of which `volume` says nothing.
    volume_id: u64,
    threads: usize,
    roots: Vec<Root>,
    folders: Vec<Folder>,
    files: Vec<File>,
    /// By folder: the last file that got its place there with lent rights. Nobody may open it for writing any more.
    last: Mutex<HashMap<usize, std::fs::File>>,
}

impl<'a> Copying<'a> {
    /// `items` must have different names (except with `NewName`), exist, and not contain the destination.
    pub fn run(
        engine: &'a Engine,
        items: Vec<Item>,
        dest_dir: &'a Path,
        taken: Taken,
        moving: bool,
    ) {
        let shared = &*engine.shared;
        // Without links in it, a path cannot be made to lead elsewhere while the folders on it are held.
        let dest = real(dest_dir);
        let dest_id = match held::facts(&dest, true) {
            Ok(facts) => facts.id,
            Err(e) => return shared.error(dest_dir, &e.text()),
        };
        shared.show(None, 0, 0, true);
        let mut volume = Volume::of(&dest);
        volume.streams &= !engine.no_streams;
        volume.in_order &= !engine.no_order;
        let mut this = Self {
            shared,
            dest_dir,
            dest: Shown {
                real: dest,
                given: dest_dir.to_owned(),
            },
            taken,
            moving,
            check: engine.check,
            threads: volume.threads,
            volume,
            volume_id: dest_id.volume,
            roots: Vec::new(),
            folders: Vec::new(),
            files: Vec::new(),
            last: Mutex::default(),
        };
        let collisions = this.scan(items, dest_id);
        if !shared.checkpoint() || !this.settle(collisions) || !this.fits() {
            return;
        }
        let denied = this.work();
        if !denied.is_empty() {
            engine.by_shell(
                if moving { How::Move } else { How::Copy },
                denied,
                dest_dir,
                taken != Taken::Ask,
            );
        }
    }

    // --- Reading the trees ---

    fn scan(&mut self, items: Vec<Item>, dest_id: Id) -> Vec<Collision> {
        let crew = Crew::new(self.shared, 0, true);
        let mut collisions = Vec::new();
        let mut names = NameSet::default();
        // Once for all the folders the items come from.
        let there = held::Listing::names(&self.dest.real, items.len()).map(Arc::new);
        let mut parents: HashMap<PathBuf, usize> = HashMap::new();
        // The folder the items are in is held while they are looked at.
        let mut pinned: Option<(usize, Pinned)> = None;
        for Item {
            source,
            mut name,
            seen,
        } in items
        {
            let (Some(given), Some(leaf)) = (source.parent(), source.file_name()) else {
                self.shared.error(
                    &source,
                    "A whole drive cannot be copied at once. Select its contents instead.",
                );
                continue;
            };
            let index = match parents.get(given) {
                Some(&index) => index,
                None => {
                    let from = real(given);
                    let id = match held::facts(&from, true) {
                        Ok(facts) => facts.id,
                        Err(e) => {
                            self.shared.error(&source, &e.text());
                            continue;
                        }
                    };
                    self.threads = self.threads.min(disk::threads(&from));
                    self.volume.fast &= disk::is_fast(&from);
                    self.folders.push(Folder {
                        source: from,
                        source_id: id,
                        target: self.dest.real.clone(),
                        target_id: Some(dest_id),
                        name: OsString::new(),
                        parent: None,
                        root: self.roots.len(),
                        depth: 0,
                        attrs: 0,
                        modified: None,
                        is_link: false,
                        merge: true,
                        names: there.clone(),
                        skip: false,
                        created: false,
                        denied: false,
                    });
                    parents.insert(given.to_owned(), self.folders.len() - 1);
                    self.folders.len() - 1
                }
            };
            if pinned.as_ref().is_none_or(|(i, _)| *i != index) {
                let folder = &self.folders[index];
                // Without the right to list the folder its items can still be used.
                pinned = held::pin_target(&folder.source, &folder.source_id)
                    .ok()
                    .map(|p| (index, p));
            }
            let look = || held::facts(&self.folders[index].source.join(leaf), false);
            let facts = match seen.map_or_else(look, Ok) {
                Ok(facts) => facts,
                Err(e) => {
                    let text = if e == Trouble::Denied {
                        e.text()
                    } else {
                        NOT_FOUND.to_owned()
                    };
                    self.shared.error(&source, &text);
                    continue;
                }
            };
            if self.taken == Taken::NewName {
                let on_disk = taken_in(&self.dest.real);
                let listed = self.folders[index].names.as_ref();
                let taken = |n: &OsStr| {
                    names.contains(n)
                        || ((facts.is_dir() || listed.is_none_or(|l| l.contains(n))) && on_disk(n))
                };
                if taken(&name) {
                    let is_dir = facts.is_dir();
                    name = if self.moving {
                        free_name(&name, is_dir, &taken)
                    } else {
                        copy_name(&name, is_dir, &taken)
                    };
                }
                names.insert(&name);
            }
            let root = self.roots.len();
            let new_name = (name != leaf).then_some(name);
            let first = self.folders.len();
            let entry = Entry {
                name: leaf.to_owned(),
                facts,
            };
            let Some((node, collision)) = self.add(index, entry, new_name, root) else {
                continue;
            };
            self.roots.push(Root {
                source,
                node,
                touched: AtomicBool::new(false),
                shrunk: AtomicBool::new(false),
            });
            collisions.extend(collision);
            self.walk(&crew, first, &mut collisions);
        }
        collisions
    }

    /// Reads all folders from index `next` on, including those found on the way.
    fn walk(&mut self, crew: &Crew, mut next: usize, collisions: &mut Vec<Collision>) {
        while next < self.folders.len() {
            pump_pending();
            let first = next;
            next = self.folders.len().min(first + READ_AT_ONCE);
            let results = crew.read(self.threads, next - first, |i| {
                let folder = &self.folders[first + i];
                // Never into links: they may lead out of the tree or in circles.
                if folder.is_link {
                    return Ok(None);
                }
                let pinned = held::pin(&folder.source, Some(&folder.source_id), false)?;
                let entries = pinned.entries(&folder.source)?;
                let names = folder
                    .merge
                    .then(|| held::Listing::names(&folder.target, entries.len()));
                Ok(Some((entries, names.flatten(), pinned)))
            });
            for (current, result) in (first..next).zip(results) {
                let (entries, names, _pinned) = match result {
                    // Cancelled.
                    None => return,
                    Some(Ok(Some(read))) => read,
                    Some(Ok(None)) => continue,
                    Some(Err(trouble)) => {
                        self.give_up_folder(current, trouble);
                        continue;
                    }
                };
                let folder = &mut self.folders[current];
                if !entries.is_empty() {
                    folder.modified = None;
                }
                if folder.merge {
                    folder.names = names.map(Arc::new);
                }
                let root = folder.root;
                for entry in entries {
                    if let Some((_, Some(collision))) = self.add(current, entry, None, root) {
                        collisions.push(collision);
                    }
                }
            }
        }
    }

    fn give_up_folder(&mut self, index: usize, trouble: Trouble) {
        if trouble == Trouble::Denied {
            self.folders[index].denied = true;
            return;
        }
        self.folders[index].skip = true;
        if trouble != Trouble::Reported {
            self.shared
                .error(&self.shown_source(index), &trouble.text());
        }
    }

    /// Path of a source folder as the user knows it.
    fn shown_source(&self, index: usize) -> PathBuf {
        let folder = &self.folders[index];
        let Some(root) = self.roots.get(folder.root) else {
            return plain(&folder.source);
        };
        // The selected item itself is known under the path it was given with.
        let mut names = Vec::new();
        let mut at = index;
        while let Some(parent) = self.folders[at]
            .parent
            .filter(|p| self.folders[*p].parent.is_some())
        {
            names.push(self.folders[at].source.file_name().unwrap_or_default());
            at = parent;
        }
        if self.folders[at].parent.is_none() {
            return root.source.parent().unwrap_or(&root.source).to_owned();
        }
        names
            .iter()
            .rev()
            .fold(root.source.clone(), |path, name| path.join(name))
    }

    fn shown_file(&self, file: &File) -> PathBuf {
        if self.folders[file.folder].parent.is_none()
            && let Some(root) = self.roots.get(file.root)
        {
            return root.source.clone();
        }
        self.shown_source(file.folder).join(&file.name)
    }

    fn side(&self, path: &Path, facts: &Facts) -> ConflictSide {
        ConflictSide {
            path: self.dest.path(path),
            is_dir: facts.is_dir(),
            size: facts.size,
            modified: facts.modified,
        }
    }

    /// Adds one item found in `folder`. Returns its entry and the collision it causes, if any.
    fn add(
        &mut self,
        folder: usize,
        entry: Entry,
        new_name: Option<OsString>,
        root: usize,
    ) -> Option<(Node, Option<Collision>)> {
        let Entry { name, mut facts } = entry;
        let parent = &self.folders[folder];
        let (source, target) = (
            parent.source.join(&name),
            parent.target.join(new_name.as_ref().unwrap_or(&name)),
        );
        // Below a folder that does not exist yet nothing can collide.
        let free = !parent.merge
            || parent
                .names
                .as_ref()
                .is_some_and(|n| !n.contains(new_name.as_ref().unwrap_or(&name)));
        let there = if free {
            None
        } else {
            held::occupant(&target).ok().flatten()
        };
        // The user decides by size and time, so these have to be right.
        if there.is_some()
            && let Ok(now) = held::facts(&source, false)
            && now.id == facts.id
        {
            facts = now;
        }
        let (is_link, is_dir) = (facts.is_link, facts.is_dir());
        let (mut size, mut modified) = (facts.size, facts.modified);
        if is_link && !self.moving {
            // Like Explorer: a copied file link becomes a copy of the file, a folder link an empty folder.
            match std::fs::metadata(&source) {
                Ok(target) if !is_dir => {
                    (size, modified) = (target.len(), target.last_write_time())
                }
                Ok(target) => modified = target.last_write_time(),
                Err(_) if is_dir => {}
                Err(e) => {
                    self.shared.error(&plain(&source), &Trouble::from(e).text());
                    return None;
                }
            }
        }
        let depth = parent.depth + 1;
        // What a folder of that name leads to, if it is one (possibly through a link).
        let into = there
            .filter(|t| is_dir && t.is_dir() && !(is_link && self.moving))
            .and_then(|_| Some((real(&target), held::facts(&target, true).ok()?)))
            .filter(|(_, facts)| facts.is_dir());
        let merge = into.is_some();
        let there = there.filter(|_| !merge);
        let node = if is_dir {
            let (target, target_id) = into.map_or((target.clone(), None), |(path, facts)| {
                (path, Some(facts.id))
            });
            self.folders.push(Folder {
                source: source.clone(),
                source_id: facts.id,
                target,
                target_id,
                name: new_name.unwrap_or(name),
                parent: Some(folder),
                root,
                depth,
                attrs: facts.attrs,
                modified: Some(modified),
                is_link,
                merge,
                names: None,
                skip: false,
                created: false,
                denied: false,
            });
            Node::Folder(self.folders.len() - 1)
        } else {
            self.files.push(File {
                folder,
                name,
                new_name,
                root,
                size,
                modified,
                is_link: is_link && self.moving,
                fate: Fate::New,
                shown: None,
                done: OnceLock::new(),
            });
            Node::File(self.files.len() - 1)
        };
        let collision = there.map(|there| {
            let source = ConflictSide {
                path: plain(&source),
                is_dir,
                size,
                modified,
            };
            Collision {
                node,
                conflict: Conflict {
                    source,
                    target: self.side(&target, &there),
                },
                there,
            }
        });
        Some((node, collision))
    }

    // --- Collisions ---

    /// Has the user decide about all of them at once. False = cancelled.
    fn settle(&mut self, collisions: Vec<Collision>) -> bool {
        if collisions.is_empty() {
            return true;
        }
        if self.taken == Taken::Fail {
            for Collision { node, conflict, .. } in collisions {
                self.shared.error(&conflict.source.path, super::EXISTS);
                self.decide(node, Resolution::Skip, &HashMap::new());
            }
            return true;
        }
        let (mut nodes, mut conflicts) = (Vec::new(), Vec::new());
        for Collision {
            node,
            mut conflict,
            there,
        } in collisions
        {
            conflict.source.path = match node {
                Node::Folder(i) => self.shown_source(i),
                Node::File(i) => {
                    self.files[i].shown = Some(there);
                    self.shown_file(&self.files[i])
                }
            };
            nodes.push(node);
            conflicts.push(conflict);
        }
        let Some(answers) = self.shared.ask(conflicts) else {
            return false;
        };
        // New names must be free on disk and not wanted by anything else that is on its way into the same folder.
        let mut coming: HashMap<usize, NameSet> = HashMap::new();
        for node in &nodes {
            coming.entry(self.place(self.parent_of(*node))).or_default();
        }
        for folder in self.folders.iter().filter(|f| !f.skip) {
            if let Some(names) = folder.parent.and_then(|p| coming.get_mut(&self.place(p))) {
                names.insert(&folder.name);
            }
        }
        for file in &self.files {
            if let Some(names) = coming.get_mut(&self.place(file.folder)) {
                names.insert(file.target_name());
            }
        }
        for (node, answer) in nodes.into_iter().zip(answers) {
            if let Some(name) = self.decide(node, answer, &coming) {
                coming
                    .entry(self.place(self.parent_of(node)))
                    .or_default()
                    .insert(&name);
            }
        }
        true
    }

    fn parent_of(&self, node: Node) -> usize {
        match node {
            Node::Folder(i) => self.folders[i].parent.unwrap_or(i),
            Node::File(i) => self.files[i].folder,
        }
    }

    /// Identifies the folder at the destination that `folder` stands for: selected items from different places all go
    /// into the same one.
    fn place(&self, folder: usize) -> usize {
        if self.folders[folder].parent.is_none() {
            usize::MAX
        } else {
            folder
        }
    }

    /// Applies one answer; returns the new name if there is one.
    fn decide(
        &mut self,
        node: Node,
        answer: Resolution,
        coming: &HashMap<usize, NameSet>,
    ) -> Option<OsString> {
        let parent = self.parent_of(node);
        let into = self.folders[parent].target.clone();
        let on_disk = taken_in(&into);
        let taken = |n: &OsStr| {
            coming
                .get(&self.place(parent))
                .is_some_and(|c| c.contains(n))
                || on_disk(n)
        };
        match (node, answer) {
            (Node::Folder(i), Resolution::KeepBoth) => {
                let name = free_name(&self.folders[i].name, true, &taken);
                self.folders[i].name.clone_from(&name);
                Some(name)
            }
            (Node::File(i), Resolution::KeepBoth) => {
                let name = free_name(self.files[i].target_name(), false, &taken);
                self.files[i].new_name = Some(name.clone());
                self.files[i].fate = Fate::New;
                Some(name)
            }
            (Node::File(i), Resolution::Replace) => {
                self.files[i].fate = Fate::Replace;
                None
            }
            // A folder cannot replace anything.
            (Node::Folder(i), _) => {
                self.folders[i].skip = true;
                None
            }
            (Node::File(i), Resolution::Skip) => {
                self.files[i].fate = Fate::Skip;
                None
            }
        }
    }

    // --- Doing it ---

    /// Is there room for everything? Better to know before than after half of it.
    fn fits(&mut self) -> bool {
        for i in 0..self.folders.len() {
            if let Some(parent) = self.folders[i].parent
                && self.folders[parent].skip
            {
                self.folders[i].skip = true;
            }
        }
        let mut too_large = Vec::new();
        for (i, file) in self.files.iter_mut().enumerate() {
            if self.folders[file.folder].skip {
                file.fate = Fate::Skip;
            } else if file.size > self.volume.max_file && file.fate != Fate::Skip {
                file.fate = Fate::Skip;
                too_large.push(i);
            }
        }
        for i in too_large {
            let text = "The file is too large for the file system of the destination (FAT32, at most 4 GB).";
            self.shared.error(&self.shown_file(&self.files[i]), text);
        }
        let bytes = self.bytes();
        if bytes > self.volume.free {
            let size = fx_core::format::size;
            let text = format!(
                "There is not enough space on the destination disk: {} needed, {} free. Nothing was copied.",
                size(bytes),
                size(self.volume.free)
            );
            self.shared.error(self.dest_dir, &text);
            return false;
        }
        true
    }

    fn bytes(&self) -> u64 {
        self.files
            .iter()
            .filter(|f| f.fate != Fate::Skip)
            .map(|f| f.size)
            .sum()
    }

    /// What so many bytes count for in the progress: comparing them takes as long as copying.
    fn effort(&self, bytes: u64) -> u64 {
        if self.check { 2 * bytes } else { bytes }
    }

    /// Returns what needs more rights than we have.
    fn work(mut self) -> Vec<Leftover> {
        let shared = self.shared;
        let crew = Crew::new(shared, self.effort(self.bytes()), true);
        self.make_folders(&crew);
        let mut waiting: Vec<usize> = (0..self.files.len())
            .filter(|&i| self.files[i].fate != Fate::Skip)
            .collect();
        let mut denied = Vec::new();
        let mut full = false;
        let without_streams = Mutex::new(Vec::new());
        // How often a name was taken by something that then could not be found.
        let mut tries: HashMap<usize, u8> = HashMap::new();
        // More than one round only if something has changed at the destination while we were working.
        while !waiting.is_empty() && crew.go_on() {
            let failed = Mutex::new(Vec::new());
            let places = self.spread(&mut waiting);
            let alone = self.volume.one_by_one;
            let big = match (alone, self.volume.fast) {
                (true, _) => BIG_ALONE,
                (false, true) => BIG_FAST,
                (false, false) => BIG,
            };
            let queue = Mutex::new(Queue::new(&self.files, &waiting, big, alone));
            let board = Board::new(&self, waiting.iter().copied());
            crew.run(
                self.at_once(places, &waiting),
                || queue.lock().next(),
                |i| {
                    let file = &self.files[i];
                    if self.folders[file.folder].ready() {
                        crew.starting(&file.name);
                        let result = board
                            .hold(file.folder)
                            .and_then(|()| self.copy_file(file, &crew, &board));
                        match result {
                            Ok(done) => {
                                if !self.moving && self.loses_streams(file) {
                                    without_streams.lock().push(i);
                                }
                                let _ = file.done.set(done);
                                self.roots[file.root].touched.store(true, Ordering::Relaxed);
                            }
                            Err(trouble) => {
                                if trouble == Trouble::Full {
                                    crew.stop.store(1, Ordering::Relaxed);
                                }
                                failed.lock().push((i, trouble));
                            }
                        }
                    }
                    board.release(file.folder);
                    if file.size >= big {
                        queue.lock().big_active -= 1;
                    }
                },
            );
            drop(board);
            let mut failed = failed.into_inner();
            failed.sort_unstable_by_key(|f| f.0);
            waiting.clear();
            let mut collisions = Vec::new();
            for (i, trouble) in failed {
                match trouble {
                    Trouble::Cancelled | Trouble::Reported => {}
                    Trouble::Full => full = true,
                    Trouble::Denied => denied.push(i),
                    Trouble::Exists => {
                        self.files[i].fate = Fate::New;
                        let file = &self.files[i];
                        let target = self.folders[file.folder].target.join(file.target_name());
                        match held::occupant(&target) {
                            Ok(Some(mut there)) => {
                                held::asked_again(&mut there, file.shown.as_ref());
                                let now = held::facts(
                                    &self.folders[file.folder].source.join(&file.name),
                                    false,
                                );
                                let (size, modified) = now
                                    .ok()
                                    .filter(|f| !f.is_link)
                                    .map_or((file.size, file.modified), |f| (f.size, f.modified));
                                let source = ConflictSide {
                                    path: self.shown_file(file),
                                    is_dir: false,
                                    size,
                                    modified,
                                };
                                let conflict = Conflict {
                                    source,
                                    target: self.side(&target, &there),
                                };
                                collisions.push(Collision {
                                    node: Node::File(i),
                                    conflict,
                                    there,
                                });
                                waiting.push(i);
                            }
                            Ok(None) if held::try_again(tries.entry(i).or_default()) => {
                                waiting.push(i)
                            }
                            Ok(None) => shared.error(&self.shown_file(file), super::EXISTS),
                            Err(e) => shared.error(&self.shown_file(file), &e.text()),
                        }
                    }
                    Trouble::Other(text) => shared.error(&self.shown_file(&self.files[i]), &text),
                }
            }
            if full {
                shared.error(
                    self.dest_dir,
                    "The destination disk is full. Not everything was copied.",
                );
                break;
            }
            if !self.settle(collisions) {
                break;
            }
            waiting.retain(|&i| self.files[i].fate != Fate::Skip);
        }
        // Asked once, so that what is reported fits what is done.
        let cancelled = shared.control().is_cancelled();
        if cancelled {
            let open = |f: &File| f.fate != Fate::Skip && f.done.get().is_none();
            // A move that has only copied so far is not complete either: the originals stay from here on.
            if self.moving
                || self.files.iter().any(open)
                || self.folders.iter().any(|f| !f.ready() && !f.skip)
            {
                shared.set_cancelled();
            }
        }
        let without_streams = without_streams.into_inner();
        if let Some(&first) = without_streams.first() {
            let name = self.files[first].name.to_string_lossy();
            let text = format!(
                "The destination cannot store the additional data (named streams) that {} of the files have, for example \
                 \u{201c}{name}\u{201d}. Their main contents were copied.",
                without_streams.len()
            );
            shared.error(self.dest_dir, &text);
        }
        let cancelled = cancelled || shared.cancelled() || full;
        let gone = if self.moving && !cancelled {
            self.delete_sources()
        } else {
            Vec::new()
        };
        self.record(&gone);
        super::notify_folder(self.dest_dir);
        if cancelled || shared.cancelled() {
            Vec::new()
        } else {
            self.leftovers(&denied)
        }
    }

    fn loses_streams(&self, file: &File) -> bool {
        !self.volume.streams
            && !file.is_link
            && disk::named_streams(&self.folders[file.folder].source.join(&file.name))
                .map_or(true, |s| !s.is_empty())
    }

    /// Changes to one and the same folder have to wait for each other, so files are taken from several folders in turn
    /// (not on slow disks, where jumping back and forth costs more). Measured gain for a tree: up to a factor of two.
    /// Returns the number of folders.
    fn spread(&self, waiting: &mut [usize]) -> usize {
        /// Only so many at a time, because each of them is held open.
        const AT_ONCE: usize = 64;
        let mut taken: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut turns: Vec<(usize, usize, usize)> = waiting
            .iter()
            .map(|&i| {
                let number = taken.len();
                let (number, turn) = taken.entry(self.files[i].folder).or_insert((number, 0));
                *turn += 1;
                (*number / AT_ONCE, *turn, i)
            })
            .collect();
        if self.threads > 2 {
            turns.sort_unstable();
            for (slot, (_, _, i)) in waiting.iter_mut().zip(turns) {
                *slot = i;
            }
        }
        waiting
            .iter()
            .map(|&i| self.place(self.files[i].folder))
            .collect::<HashSet<_>>()
            .len()
    }

    /// The number of threads for these files, which are in so many folders. Creating files in the same folder means waiting
    /// for each other, so more than three do not help there, unless the contents take longer than that (200 photos: 0.34 s
    /// with twelve, 0.45 with three).
    fn at_once(&self, places: usize, waiting: &[usize]) -> usize {
        let bytes: u64 = waiting.iter().map(|&i| self.files[i].size).sum();
        let places = if self.volume.fast && bytes / waiting.len() as u64 >= LARGE {
            waiting.len()
        } else {
            places.max(3)
        };
        self.threads.min(places).min(waiting.len())
    }

    /// Creates the folders level by level, so that each finds the one it belongs into.
    fn make_folders(&mut self, crew: &Crew) {
        let deepest = self.folders.iter().map(|f| f.depth).max().unwrap_or(0);
        let mut levels = vec![Vec::new(); deepest + 1];
        for (i, folder) in self.folders.iter().enumerate() {
            levels[folder.depth].push(i);
        }
        let mut tries: HashMap<usize, u8> = HashMap::new();
        for mut level in levels.into_iter().skip(1) {
            while !level.is_empty() && crew.go_on() {
                for &i in &level {
                    if let Some(parent) = self.folders[i].parent.map(|p| &self.folders[p]) {
                        let (ready, target) =
                            (parent.ready(), parent.target.join(&self.folders[i].name));
                        // Where contents are added to an existing folder it is known already.
                        if !self.folders[i].merge {
                            self.folders[i].target = target;
                        }
                        // Without its parent it goes nowhere; whoever reported the parent has reported this one.
                        self.folders[i].skip |= !ready;
                    }
                }
                level.retain(|&i| !self.folders[i].skip && !self.folders[i].denied);
                let results: Vec<_> = level.iter().map(|_| Mutex::new(None)).collect();
                // Changes to one and the same folder have to wait for each other.
                let places: HashSet<_> = level.iter().map(|&i| self.folders[i].parent).collect();
                // The folder something is created in is held, so that the way to it cannot be redirected.
                let parents = level.iter().filter_map(|&i| self.folders[i].parent);
                let holds = Holds::new(self.folders.len(), parents);
                crew.each(self.threads.min(places.len()), level.len(), |n| {
                    let folder = &self.folders[level[n]];
                    crew.starting(&folder.name);
                    let Some(parent) = folder.parent else { return };
                    let place = &self.folders[parent];
                    let held = holds.hold(parent, || {
                        held::pin_target(&place.target, &place.target_id.ok_or(Trouble::Exists)?)
                    });
                    *results[n].lock() = Some(held.and_then(|()| self.make_folder(folder)));
                    holds.release(parent);
                });
                drop(holds);
                let mut collisions = Vec::new();
                let mut again = Vec::new();
                for (&i, result) in level.iter().zip(results) {
                    let Some(result) = result.into_inner() else {
                        continue;
                    };
                    let folder = &mut self.folders[i];
                    match result {
                        Ok(Made {
                            target,
                            id,
                            created,
                        }) => {
                            (folder.target, folder.target_id, folder.created) =
                                (target, Some(id), created);
                            if created {
                                self.roots[folder.root]
                                    .touched
                                    .store(true, Ordering::Relaxed);
                            } else {
                                folder.merge = true;
                            }
                        }
                        Err(Trouble::Exists) => {
                            // A file or link has taken the name in the meantime.
                            let target = folder.target.clone();
                            match held::occupant(&target) {
                                Ok(Some(there)) => {
                                    let modified = folder.modified.unwrap_or_default();
                                    let path = self.shown_source(i);
                                    let source = ConflictSide {
                                        path,
                                        is_dir: true,
                                        size: 0,
                                        modified,
                                    };
                                    let conflict = Conflict {
                                        source,
                                        target: self.side(&target, &there),
                                    };
                                    collisions.push(Collision {
                                        node: Node::Folder(i),
                                        conflict,
                                        there,
                                    });
                                    again.push(i);
                                }
                                Ok(None) if held::try_again(tries.entry(i).or_default()) => {
                                    again.push(i)
                                }
                                Ok(None) => {
                                    self.give_up_folder(i, Trouble::Other(super::EXISTS.into()))
                                }
                                Err(e) => self.give_up_folder(i, e),
                            }
                        }
                        Err(trouble) => self.give_up_folder(i, trouble),
                    }
                }
                if !self.settle(collisions) {
                    return;
                }
                level = again;
            }
        }
    }

    fn make_folder(&self, folder: &Folder) -> Result<Made, Trouble> {
        let target = &folder.target;
        let existing = || {
            // Also in a place where creating anything would be denied.
            let facts = held::facts(target, true).ok().filter(Facts::is_dir)?;
            Some(Made {
                target: real(target),
                id: facts.id,
                created: false,
            })
        };
        if folder.merge
            && let Some(id) = folder.target_id
        {
            return Ok(Made {
                target: target.clone(),
                id,
                created: false,
            });
        }
        if folder.is_link && self.moving {
            disk::clone_link(&folder.source, target, true)?;
            return Ok(Made {
                target: target.clone(),
                id: held::facts(target, false)
                    .inspect_err(|_| self.shared.unrecorded())?
                    .id,
                created: true,
            });
        }
        if let Err(e) = disk::make_folder(target) {
            return existing().ok_or(e);
        }
        // From here on the folder is ours. What follows are details whose failure is no reason to give up.
        if let Some(modified) = folder.modified {
            let _ = disk::set_modified(target, modified);
        }
        let attrs = folder.attrs & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE);
        if attrs != 0 {
            let _ = disk::set_attributes(target, attrs);
        }
        let facts = held::facts(target, false).inspect_err(|_| self.shared.unrecorded())?;
        if facts.is_link || !facts.is_dir() {
            self.shared.unrecorded();
            return Err(Trouble::Exists);
        }
        Ok(Made {
            target: target.clone(),
            id: facts.id,
            created: true,
        })
    }

    /// The caller holds both folders.
    fn copy_file(&self, file: &File, crew: &Crew, board: &Board) -> Result<Done, Trouble> {
        let folder = &self.folders[file.folder];
        let (from, to) = (
            folder.source.join(&file.name),
            folder.target.join(file.target_name()),
        );
        // Taken before the copy: whatever is written to the file from now on makes it another one.
        let before = if self.moving {
            // The original is deleted later only if it still looks like this.
            held::before_copying(&from)?
        } else {
            held::facts(&from, false)?
        };
        let done = |renamed| Done {
            before,
            placed: self
                .moving
                .then(|| held::after_placing(&to, &before))
                .flatten(),
            renamed,
        };
        if before.is_dir() {
            return Err(Trouble::Other(held::CHANGED.into()));
        }
        if file.is_link {
            return Ok(done(self.copy_link(file, &from, &to)?));
        }
        // A link is copied as what it leads to.
        let original = if self.check && before.is_link {
            held::facts(&from, true)?
        } else {
            before
        };
        let shown = file.shown.as_ref().filter(|_| file.fate == Fate::Replace);
        if let Some(shown) = shown {
            held::may_replace(&from, &to, shown)?;
        }
        // A small one as well where nobody could remove it if it stayed incomplete.
        // Not if it is to be compared: until then nobody else should come across it.
        let is_small = shown.is_none() && before.size < LARGE && !self.check;
        let unfinished = if is_small && board.may_clear(file.folder) {
            Unfinished::Removable
        } else {
            board.unfinished(file.folder)
        };
        let (direct, lent) = match &unfinished {
            Unfinished::Removable => (is_small, None),
            Unfinished::WithLentRights(lent) => (false, Some(lent)),
            Unfinished::Stuck => (shown.is_none(), None),
        };
        if direct {
            self.copy_data(file, &from, &to, None, crew)?;
            if self.moving || self.check {
                let ours = held::facts(&to, false);
                let is_safe = || {
                    if self.moving {
                        held::patiently(|| disk::flush(&to))?;
                    }
                    self.compare(file, &original, &from, &to, crew)
                };
                let problem = is_safe().map_err(|trouble| {
                    crew.take_back(file.size);
                    // Not worth anything if it may be incomplete, unless somebody else has been at work there already.
                    let is_removed = ours.is_ok_and(|ours| held::delete_new(&to, &ours).is_ok());
                    match trouble {
                        Trouble::Other(text) if text == DIFFERENT && !is_removed => {
                            Trouble::Other(DIFFERENT_STAYS.into())
                        }
                        other => other,
                    }
                })?;
                self.tell(file, problem);
            }
            return Ok(done(false));
        }
        // What is there could not be deleted either.
        if shown.is_some() && !matches!(unfinished, Unfinished::Removable) {
            return Err(Trouble::Denied);
        }
        // Next to its place first; what is there stays intact until the new file is complete.
        let temporary = folder.target.join(held::temporary_name());
        // Whatever is still to be done with it needs the other name. Where that is known to work.
        let mut early = (shown.is_none()
            && lent.is_none()
            && !self.moving
            && !self.check
            && self.volume.in_order
            && folder
                .target_id
                .is_some_and(|id| id.volume == self.volume_id))
        .then(|| Early {
            name: file.target_name(),
            id: None,
        });
        let copied = match lent {
            Some(lent) => self
                .copy_lent(file, &from, &temporary, lent, crew)
                .map(Some),
            None => self
                .copy_data(file, &from, &temporary, early.as_mut(), crew)
                .map(|()| None),
        };
        if let Some(id) = early.and_then(|e| e.id) {
            // It has its final name already.
            copied.inspect_err(|_| {
                // Normally the system has done this.
                let _ = held::delete(&to, &id);
            })?;
            return Ok(done(true));
        }
        let compared = copied.and_then(|id| {
            self.compare(file, &original, &from, &temporary, crew)
                .inspect_err(|_| crew.take_back(file.size))
                .map(|problem| (id, problem))
        });
        let (id, problem) = compared.inspect_err(|_| {
            // Normally the system has done this already, unless the copy was complete.
            let removed =
                held::facts(&temporary, false).and_then(|f| held::delete_new(&temporary, &f));
            if removed.is_err() {
                let _ = std::fs::remove_file(&temporary);
            }
        })?;
        let place = || {
            let temporary = match &id {
                Some(id) => Temporary::adopt_lent(temporary.clone(), id)?,
                None => Temporary::adopt(temporary.clone())?,
            };
            let flushed = self
                .moving
                .then(|| held::patiently(|| disk::flush_open(temporary.path())))
                .transpose()?;
            if let Some(lent) = lent {
                temporary.place_lent(&to, lent)?;
                return Ok(match flushed {
                    // It may not be possible to open it for that once more.
                    Some(flushed) if !self.volume.in_order => flushed.sync_all().is_err(),
                    Some(flushed) => {
                        self.last.lock().insert(file.folder, flushed);
                        true
                    }
                    None => true,
                });
            }
            drop(flushed);
            match shown {
                None => temporary.place_new(&to),
                Some(shown) => {
                    // The same folder under two names, which even its identity may not reveal: then the new file has
                    // appeared next to the original as well, and the original is what would be replaced.
                    let own = temporary.path().file_name().unwrap_or_default();
                    if std::fs::symlink_metadata(folder.source.join(own)).is_ok() {
                        return Err(held::same_file());
                    }
                    temporary.place_over(&to, shown, !self.moving)
                }
            }
            .map(|()| true)
        };
        let renamed = place().inspect_err(|_| crew.take_back(self.effort(file.size)))?;
        self.tell(file, problem);
        Ok(done(renamed))
    }

    /// Moves of links to another volume. Returns whether it had another name first.
    fn copy_link(&self, file: &File, from: &Path, to: &Path) -> Result<bool, Trouble> {
        let Some(shown) = file.shown.as_ref().filter(|_| file.fate == Fate::Replace) else {
            return disk::clone_link(from, to, false).map(|()| false);
        };
        held::may_replace(from, to, shown)?;
        let temporary = self.folders[file.folder]
            .target
            .join(held::temporary_name());
        disk::clone_link(from, &temporary, false)?;
        Temporary::adopt(temporary)?.place_over(to, shown, false)?;
        Ok(true)
    }

    fn copy_data(
        &self,
        file: &File,
        from: &Path,
        to: &Path,
        early: Option<&mut Early>,
        crew: &Crew,
    ) -> Result<(), Trouble> {
        if file.size >= large::WORTH && large::copy(from, to, false, crew)? {
            return Ok(());
        }
        copy_by_system(file.size, from, to, false, early, crew)
    }

    /// If wanted: reads the copy back from the drive. If that is not possible it is as good as any other, and the user is to
    /// be told what is returned, except that an original must not go then. `before`: the original before it was copied.
    fn compare(
        &self,
        file: &File,
        before: &Facts,
        from: &Path,
        to: &Path,
        crew: &Crew,
    ) -> Result<Option<&'static str>, Trouble> {
        if !self.check {
            return Ok(None);
        }
        let mut counted = 0;
        let mut result = self.problem_of(before, from, to, crew, &mut counted);
        if self.moving
            && let Ok(Some(problem)) = result
        {
            result = Err(Trouble::Other(problem.into()));
        }
        if result.is_ok() {
            // The same for all, whatever has become of the file meanwhile.
            crew.add(file.size);
        }
        crew.take_back(counted);
        result
    }

    /// Why nothing can be said about the copy. An error if it is not a good one.
    fn problem_of(
        &self,
        before: &Facts,
        from: &Path,
        to: &Path,
        crew: &Crew,
        counted: &mut u64,
    ) -> Result<Option<&'static str>, Trouble> {
        #[cfg(test)]
        same::spoil(to, from);
        match held::patiently(|| disk::forget(to)) {
            Ok(true) => {}
            Ok(false) => return Ok(Some(NOT_COMPARED)),
            Err(e) if e.is_in_use() => return Ok(Some(NOT_COMPARED)),
            Err(e) => return Err(e),
        }
        // Once more if somebody may just have finished writing to the original without leaving a trace.
        for _ in 0..2 {
            match same::has_contents_of(to, from, self.volume.streams, crew, counted) {
                Ok(true) => return Ok(None),
                Err((_, Trouble::Cancelled)) => return Err(Trouble::Cancelled),
                Ok(false) | Err((Side::Original, _)) if held::is_in_work(from, before) => {
                    return Ok(Some(CHANGED_MEANWHILE));
                }
                Ok(false) => {}
                Err((Side::Copy, e)) if e != Trouble::Denied && !e.is_in_use() => return Err(e),
                Err(_) => return Ok(Some(NOT_COMPARED)),
            }
        }
        Err(Trouble::Other(DIFFERENT.into()))
    }

    fn tell(&self, file: &File, problem: Option<&str>) {
        if let Some(problem) = problem {
            self.shared.error(&self.shown_file(file), problem);
        }
    }

    /// Same as `copy_data` with rights to have until the copy is complete. Returns what was created.
    fn copy_lent(
        &self,
        file: &File,
        from: &Path,
        to: &Path,
        lent: &Lent,
        crew: &Crew,
    ) -> Result<Id, Trouble> {
        // Closed again at once: the system wants to have the file for itself.
        let create = || -> Result<Id, Trouble> { Ok(held::id_of(&lent.create(to)?)?) };
        let mut id = create()?;
        if file.size >= large::WORTH && large::copy(from, to, true, crew)? {
            return Ok(id);
        }
        // In that gap a virus scanner may have opened it. The system does not say which of the two files is in use, so that
        // is tried out. A scanner may also have gone by then, hence a few more attempts.
        let (start, mut more) = (Instant::now(), 5);
        loop {
            if held::is_gone(to) {
                id = create()?;
            }
            match copy_by_system(file.size, from, to, true, None, crew) {
                Err(e) if e.is_in_use() && start.elapsed() < held::PATIENCE && crew.go_on() => {
                    if !held::is_busy(to) {
                        if more == 0 {
                            return Err(e);
                        }
                        more -= 1;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => return other.map(|()| id),
            }
        }
    }

    // --- Afterwards ---

    /// The contents are on the disk already. Before the originals go the new names have to be as well: after a power failure
    /// a copy could still have its temporary name, and `held::clean_up` would take it for an unfinished one. Returns the
    /// folders for which that cannot be had. Their originals must stay.
    ///
    /// Not right after each file, where it would be in the way of another one that is to replace the same target. One file
    /// is enough for its folder, as NTFS writes down such changes in their order. For others see `make_name_last`.
    fn make_names_last(&self, copied: &[usize]) -> HashSet<usize> {
        /// So many files are tried per folder. They can be in use, or we may not write to them.
        const SOME: usize = 5;
        if !self.volume.in_order {
            return HashSet::new();
        }
        let last = std::mem::take(&mut *self.last.lock());
        let mut open: HashMap<usize, Vec<&File>> = HashMap::new();
        for file in copied.iter().rev().map(|&i| &self.files[i]) {
            if file.done.get().is_some_and(|d| d.renamed) {
                let files = open.entry(file.folder).or_default();
                if files.len() < SOME {
                    files.push(file);
                }
            }
        }
        open.retain(|&i, files| {
            let folder = &self.folders[i];
            // Opening a link that way would lead to something else.
            let flush = |file: &&File| {
                !file.is_link && disk::flush(&folder.target.join(file.target_name())).is_ok()
            };
            let is_safe = last.get(&i).is_some_and(|file| file.sync_all().is_ok())
                || (0..5).any(|round| {
                    std::thread::sleep(Duration::from_millis(20 * round));
                    files.iter().any(flush) || disk::flush_folder(&folder.target).is_ok()
                });
            !is_safe
        });
        open.into_keys().collect()
    }

    /// Same for a single one, on drives and servers of which it is not known in which order they write. Some claim success for
    /// a whole folder without having done anything, so that does not count.
    fn make_name_last(&self, file: &File, target: &Path) -> bool {
        let is_done = self.volume.in_order || file.done.get().is_some_and(|d| !d.renamed);
        is_done
            || held::patiently(|| {
                if file.is_link {
                    disk::flush_link(target)
                } else {
                    disk::flush(target)
                }
            })
            .is_ok()
    }

    /// Deletes what has arrived safely at the other volume; returns which roots are gone completely.
    fn delete_sources(&self) -> Vec<bool> {
        #[cfg(test)]
        super::change_tests::copied(&self.roots[0].source);
        let shared = self.shared;
        let copied: Vec<usize> = (0..self.files.len())
            .filter(|&i| self.files[i].done.get().is_some())
            .collect();
        let not_safe = self.make_names_last(&copied);
        // Reading both files again takes long, everything else is a matter of moments. Where the drive does not tell about
        // changes that is clear from the start.
        let is_to_be_compared =
            |file: &&File| !file.is_link && file.done.get().is_some_and(|d| d.before.changed == 0);
        let files = copied.iter().map(|&i| &self.files[i]);
        let to_compare = files.filter(is_to_be_compared).map(|f| f.size).sum();
        let crew = Crew::new(shared, to_compare, true);
        let board = Board::new(self, copied.iter().copied());
        crew.each_apart(self.threads, copied.len(), |n| {
            let file = &self.files[copied[n]];
            let Some(done @ Done { before, .. }) = file.done.get() else {
                return;
            };
            let folder = &self.folders[file.folder];
            let source = folder.source.join(&file.name);
            let target = folder.target.join(file.target_name());
            let kept = |e: Trouble| {
                format!(
                    "The item was copied, but the original could not be deleted: {}",
                    e.text()
                )
            };
            let problem = match board.hold(file.folder) {
                Ok(()) if not_safe.contains(&file.folder) => Some(NOT_SAFE.to_owned()),
                Ok(()) => match self.arrived(file, done, &source, &target) {
                    Ok(_) if !self.make_name_last(file, &target) => Some(NOT_SAFE.to_owned()),
                    Ok(sure) => {
                        let is_copied = || {
                            if file.is_link {
                                Ok(disk::link_data(&target)? == disk::link_data(&source)?)
                            } else {
                                crew.starting(&file.name);
                                if before.changed != 0 {
                                    crew.expect(file.size);
                                }
                                same::has_contents_of(&target, &source, true, &crew, &mut 0)
                                    .map_err(|(_, e)| e)
                            }
                        };
                        held::delete_unchanged(&source, before, sure, is_copied)
                            .inspect(|()| {
                                self.roots[file.root].shrunk.store(true, Ordering::Relaxed)
                            })
                            .err()
                            .filter(|e| *e != Trouble::Cancelled)
                            .map(kept)
                    }
                    Err(problem) => Some(problem.to_owned()),
                },
                Err(Trouble::Reported) => None,
                Err(e) => Some(kept(e)),
            };
            if let Some(problem) = problem {
                shared.error(&self.shown_file(file), &problem);
            }
            board.release(file.folder);
        });
        // Those not reached because of cancelling are still held.
        drop(board);
        // Innermost first. Folders that still contain something refuse to go, which is what we want.
        for (i, folder) in self
            .folders
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, f)| f.parent.is_some() && f.ready())
        {
            if !crew.go_on() {
                break;
            }
            // Copies leave data attached to the folder itself behind, like Explorer. A move must not lose it.
            if !folder.is_link
                && let Err(e) = self.carry_streams(folder)
            {
                let text = format!(
                    "The folder's additional data could not be moved, so the folder was kept: {}",
                    e.text()
                );
                shared.error(&self.shown_source(i), &text);
                continue;
            }
            // If both were the same folder without our knowing, this would be the only copy of it.
            if !folder.created && held::is_alias(&folder.target, &folder.source) {
                continue;
            }
            if held::delete(&folder.source, &folder.source_id).is_ok() {
                self.roots[folder.root]
                    .shrunk
                    .store(true, Ordering::Relaxed);
            }
        }
        if shared.control().is_cancelled() {
            shared.set_cancelled();
        }
        self.roots
            .iter()
            .map(|r| literal(&r.source).is_some_and(|p| held::is_gone(&p)))
            .collect()
    }

    fn carry_streams(&self, folder: &Folder) -> Result<(), Trouble> {
        let _source = held::pin(&folder.source, Some(&folder.source_id), false)?;
        if disk::named_streams(&folder.source)?.is_empty() {
            return Ok(());
        }
        if !self.volume.streams {
            return Err(Trouble::Other("The destination cannot store it.".into()));
        }
        let id = folder.target_id.ok_or(Trouble::Exists)?;
        let _target = held::pin_target(&folder.target, &id)?;
        disk::carry_streams(&folder.source, &folder.target)
    }

    /// Whether the copy is certainly still as it was made. Otherwise it may be another file by now.
    fn arrived(
        &self,
        file: &File,
        Done { before, placed, .. }: &Done,
        source: &Path,
        target: &Path,
    ) -> Result<bool, &'static str> {
        let copy = held::facts(target, false)
            .map_err(|_| "The copy has disappeared. The original was kept.")?;
        if held::is_same_item(source, before, target, &copy) {
            return Err("The source and the destination are the same file. It was kept.");
        }
        let sure = placed.is_some_and(|placed| copy.is_untouched(&placed));
        if file.is_link {
            return if copy.is_link {
                Ok(sure)
            } else {
                Err("The copy is not complete. The original was kept.")
            };
        }
        if copy.size != before.size {
            return Err("The copy is not complete. The original was kept.");
        }
        if !self.volume.streams && disk::named_streams(source).map_or(true, |s| !s.is_empty()) {
            return Err(
                "The destination cannot store the file's additional data. The original was kept.",
            );
        }
        Ok(sure)
    }

    /// One record for each selected item for which something has happened. `gone`: for moves, whose original is gone.
    fn record(&self, gone: &[bool]) {
        for (i, root) in self.roots.iter().enumerate() {
            // An empty folder merged into another has nothing to copy, but after a move it is gone all the same.
            let shrunk = root.shrunk.load(Ordering::Relaxed);
            if !root.touched.load(Ordering::Relaxed) && !shrunk {
                continue;
            }
            let (name, exists, replaced) = match root.node {
                Node::Folder(f) => (
                    &*self.folders[f].name,
                    self.folders[f].ready(),
                    !self.folders[f].created,
                ),
                Node::File(f) => {
                    let file = &self.files[f];
                    (
                        file.target_name(),
                        file.done.get().is_some(),
                        file.fate == Fate::Replace,
                    )
                }
            };
            if !exists {
                self.shared.unrecorded();
                continue;
            }
            let (from, to) = (root.source.clone(), self.dest_dir.join(name));
            let whole = gone.get(i) == Some(&true);
            let partly = shrunk && !whole;
            let record = if whole || partly {
                // Partly moved cannot be moved back in one piece, so undo must leave it alone.
                OpRecord::Moved {
                    from,
                    to,
                    replaced: replaced || partly,
                }
            } else {
                OpRecord::Copied { from, to, replaced }
            };
            self.shared.record(record);
        }
    }

    fn leftovers(&self, denied: &[usize]) -> Vec<Leftover> {
        let selected = |parent: usize| self.folders[parent].parent.is_none();
        let mut left = Vec::new();
        for (i, folder) in self
            .folders
            .iter()
            .enumerate()
            .filter(|(_, f)| f.denied && !f.skip)
        {
            let Some(parent) = folder.parent.filter(|p| self.folders[*p].ready()) else {
                continue;
            };
            left.push(Leftover {
                source: self.shown_source(i),
                folder: self.folders[parent].target.clone(),
                name: folder.name.clone(),
                selected: selected(parent),
            });
        }
        for &i in denied {
            let file = &self.files[i];
            left.push(Leftover {
                source: self.shown_file(file),
                folder: self.folders[file.folder].target.clone(),
                name: file.target_name().to_owned(),
                selected: selected(file.folder),
            });
        }
        left
    }
}

const DIFFERENT: &str = "The copy was not the same as the original, so it was removed. Try again, and check the drive if this happens more than once.";
const DIFFERENT_STAYS: &str =
    "The copy is not the same as the original and could not be removed. Do not use it.";
const NOT_COMPARED: &str = "The copy could not be compared with the original.";
const CHANGED_MEANWHILE: &str =
    "The file was changed while it was copied, so the copy could not be compared with it.";

struct Made {
    target: PathBuf,
    id: Id,
    created: bool,
}

/// The folders that are being worked in, each held from its first file to its last.
struct Board<'a> {
    folders: &'a [Folder],
    /// Source and target.
    holds: Holds<(Pinned, Pinned)>,
    may_clear: Vec<AtomicBool>,
    unfinished: Vec<OnceLock<Unfinished>>,
}

impl<'a> Board<'a> {
    fn new(copying: &'a Copying, files: impl Iterator<Item = usize>) -> Self {
        let folders = &copying.folders;
        let holds = Holds::new(folders.len(), files.map(|i| copying.files[i].folder));
        Self {
            folders,
            holds,
            may_clear: folders.iter().map(|_| AtomicBool::new(false)).collect(),
            unfinished: folders.iter().map(|_| OnceLock::new()).collect(),
        }
    }

    fn hold(&self, folder: usize) -> Result<(), Trouble> {
        self.holds.hold(folder, || {
            let place = &self.folders[folder];
            let id = place.target_id.ok_or(Trouble::Exists)?;
            let source = held::pin_target(&place.source, &place.source_id)?;
            let target = held::pin_for_new(&place.target, &id)?;
            self.may_clear[folder].store(target.may_clear, Ordering::Relaxed);
            Ok((source, target))
        })
    }

    fn release(&self, folder: usize) {
        self.holds.release(folder);
    }

    /// We certainly may delete whatever is in the target folder. Costs nothing, unlike `unfinished`. The folder is held.
    fn may_clear(&self, folder: usize) -> bool {
        self.may_clear[folder].load(Ordering::Relaxed)
    }

    /// Whether we could remove an unfinished file from the target folder again. Asked once, when those of a process of ours
    /// that no longer exists are removed as well.
    fn unfinished(&self, folder: usize) -> Unfinished {
        let find_out = || {
            let target = &self.folders[folder].target;
            held::clean_up(target);
            held::unfinished_in(target)
        };
        self.unfinished[folder].get_or_init(find_out).clone()
    }
}

impl File {
    fn target_name(&self) -> &OsStr {
        self.new_name.as_ref().unwrap_or(&self.name)
    }
}

/// Files still to be copied, next one last.
struct Queue {
    small: Vec<usize>,
    big: Vec<usize>,
    big_active: usize,
    /// Big ones after all the others, and one by one.
    alone: bool,
}

impl Queue {
    fn new(files: &[File], waiting: &[usize], from: u64, alone: bool) -> Self {
        let (big, small) = waiting.iter().rev().partition(|&&i| files[i].size >= from);
        Self {
            small,
            big,
            big_active: 0,
            alone,
        }
    }
    /// One big file runs beside the small ones from the start, so that it does not hold everybody up at the end. Where it
    /// would slow them down more than that, it comes last. `None` ends a thread; the one with the big file goes on.
    fn next(&mut self) -> Option<usize> {
        let limit = match (self.alone, self.small.is_empty()) {
            (false, true) => 2,
            (false, false) => 1,
            (true, true) => 1,
            (true, false) => 0,
        };
        if self.big_active < limit
            && let Some(i) = self.big.pop()
        {
            self.big_active += 1;
            return Some(i);
        }
        self.small.pop()
    }
}

/// Context of one file for the progress callback.
struct Current<'a, 'b> {
    crew: &'a Crew<'a>,
    /// Bytes already reported.
    counted: u64,
    early: Option<&'a mut Early<'b>>,
}

/// Gives a copy its final name at the moment when it is complete, while the system still has it open. Opening it once more
/// for that and finding its folder takes longer than the change itself (200 photos: 0.19 s, now 0.17).
struct Early<'a> {
    name: &'a OsStr,
    /// Of the file, once it has its final name. If it does not get it, that is done afterwards, and any trouble found then.
    id: Option<Id>,
}

impl Early<'_> {
    fn complete(&mut self, target: &std::fs::File) {
        // Without its identity it could not be removed if something went wrong after all.
        if self.id.is_none()
            && let Ok(id) = held::id_of(target)
            && id.is_known()
            && held::rename_here(target, self.name)
        {
            self.id = Some(id);
        }
    }
}

impl Current<'_, '_> {
    fn count(&mut self, transferred: u64) {
        self.crew.add(transferred.saturating_sub(self.counted));
        self.counted = self.counted.max(transferred);
    }
}

/// `over`: what is there is an empty file of ours.
fn copy_by_system(
    size: u64,
    from: &Path,
    to: &Path,
    over: bool,
    early: Option<&mut Early>,
    crew: &Crew,
) -> Result<(), Trouble> {
    let mut current = Current {
        crew,
        counted: 0,
        early,
    };
    let result = disk::copy_to(
        from,
        to,
        over,
        &crew.stop,
        Some(progress),
        (&raw mut current).cast(),
    );
    match &result {
        Ok(()) => current.count(size),
        Err(_) => crew.take_back(current.counted),
    }
    result
}

unsafe extern "system" fn progress(
    message: *const COPYFILE2_MESSAGE,
    context: *const c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: the system passes a valid message and the context given to it, which `copy_by_system` keeps alive and does not
    // touch meanwhile. The union member read is the one that belongs to the message type.
    unsafe {
        let Some(current) = context.cast_mut().cast::<Current>().as_mut() else {
            return COPYFILE2_PROGRESS_CONTINUE;
        };
        match (*message).Type {
            COPYFILE2_CALLBACK_CHUNK_FINISHED => {
                current.count((*message).Info.ChunkFinished.uliTotalBytesTransferred)
            }
            COPYFILE2_CALLBACK_STREAM_FINISHED => {
                current.count((*message).Info.StreamFinished.uliTotalBytesTransferred)
            }
            _ => {}
        }
        if current.crew.go_on() {
            if (*message).Type == COPYFILE2_CALLBACK_STREAM_FINISHED
                && let Some(early) = &mut current.early
            {
                let info = (*message).Info.StreamFinished;
                // Only its contents. If there is more to it, such as the mark of a downloaded file, that comes afterwards.
                if info.dwStreamNumber == 1
                    && info.uliTotalBytesTransferred == info.uliTotalFileSize
                {
                    // It stays the system's, and is not closed here.
                    let target = std::fs::File::from_raw_handle(info.hDestinationFile.0);
                    early.complete(&ManuallyDrop::new(target));
                    #[cfg(test)]
                    if early.id.is_some() && early.name.as_encoded_bytes().starts_with(b"cancel") {
                        return COPYFILE2_PROGRESS_CANCEL;
                    }
                }
            }
            COPYFILE2_PROGRESS_CONTINUE
        } else {
            COPYFILE2_PROGRESS_CANCEL
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is under way together, step by step: two threads, of which the first is always done first.
    fn order(sizes: &[u64], alone: bool) -> Vec<Vec<usize>> {
        let file = |&size: &u64| File {
            folder: 0,
            name: OsString::new(),
            new_name: None,
            root: 0,
            size,
            modified: 0,
            is_link: false,
            fate: Fate::New,
            shown: None,
            done: OnceLock::new(),
        };
        let files: Vec<File> = sizes.iter().map(file).collect();
        let waiting: Vec<usize> = (0..files.len()).collect();
        let from = if alone { BIG_ALONE } else { BIG };
        let mut queue = Queue::new(&files, &waiting, from, alone);
        let (mut threads, mut active, mut steps) = (2, Vec::new(), Vec::new());
        loop {
            while active.len() < threads {
                match queue.next() {
                    Some(i) => active.push(i),
                    None => threads -= 1,
                }
            }
            if active.is_empty() {
                return steps;
            }
            steps.push(active.clone());
            if files[active.remove(0)].size >= from {
                queue.big_active -= 1;
            }
        }
    }

    #[test]
    fn a_stick_gets_larger_files_last_and_one_by_one() {
        let mb = 1 << 20;
        let sizes = [900 * mb, 5, 3 * mb, 7, 8, 40 * mb];
        // The last small one may still be under way when the first large one begins.
        let steps = [
            vec![1, 3],
            vec![3, 4],
            vec![4, 0],
            vec![0],
            vec![2],
            vec![5],
        ];
        assert_eq!(order(&sizes, true), steps);
        // Elsewhere the first large one runs beside the small ones from the start, and later two of them together.
        let fast = order(&sizes, false);
        assert_eq!((fast[0].as_slice(), fast.len()), ([0, 1].as_slice(), 6));
        for alone in [true, false] {
            let mut all: Vec<usize> = order(&sizes, alone).concat();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all, [0, 1, 2, 3, 4, 5]);
        }
        assert!(order(&[], true).is_empty());
    }

    /// A copy that gets its final name while the system still has it open must not differ from any other one.
    #[test]
    fn names_given_early() {
        use crate::ops::fidelity::{sddl, set_attrs, set_times, streams};
        use std::fs;
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        let (_t, d) = crate::ops::tests::temp();
        if !Volume::of(&d).in_order {
            return;
        }
        let shared = Shared::new(Arc::default(), Arc::default(), crate::ops::tests::quiet());
        let crew = Crew::new(&shared, 0, true);
        let data: Vec<u8> = (0..3_000_001u32).map(|i| (i ^ (i >> 9)) as u8).collect();
        // Name, attributes, and what else belongs to it.
        for (name, attrs, stream) in [
            ("plain.jpg", 0x20, None),
            ("no attributes", 0x80, None),
            ("read-only", 0x21, None),
            ("hidden", 0x26, None),
            ("downloaded", 0x20, Some("[ZoneTransfer]\r\nZoneId=3\r\n")),
            ("empty stream", 0x20, Some("")),
            ("\u{43c}\u{43e}\u{440}\u{435} \u{1f30a}", 0x20, None),
            ("ends with a dot.", 0x20, None),
        ] {
            let from = crate::util::literal(&d.join(format!("from {name}"))).unwrap();
            fs::write(&from, &data).unwrap();
            if let Some(text) = stream {
                let mut path = from.clone().into_os_string();
                path.push(":other");
                fs::write(path, text).unwrap();
            }
            set_times(&from, 100_000);
            set_attrs(&from, attrs);
            let target = |n: &str| from.with_file_name(format!("{n} {name}"));
            let (usual, first, last) = (target("usual"), target("~copy"), target("last"));
            let size = data.len() as u64;
            copy_by_system(size, &from, &usual, false, None, &crew).unwrap();
            let mut early = Early {
                name: last.file_name().unwrap(),
                id: None,
            };
            copy_by_system(size, &from, &first, false, Some(&mut early), &crew).unwrap();
            // With something in another stream it is not complete at that moment.
            let is_early = early.id.is_some();
            if stream.is_none_or(str::is_empty) {
                assert!(is_early, "{name}");
            } else {
                assert!(!is_early, "{name}");
            }
            let (now, not) = if is_early {
                (&last, &first)
            } else {
                (&first, &last)
            };
            assert!(fs::symlink_metadata(not).is_err());
            if let Some(id) = early.id {
                assert_eq!(held::facts(&last, false).unwrap().id, id);
            }
            let look = |path: &Path| {
                let m = fs::metadata(path).unwrap();
                let about = (m.file_attributes(), m.last_write_time(), m.len());
                (about, streams(path), sddl(path))
            };
            assert_eq!(look(now), look(&usual), "{name}");
            assert!(fs::read(now).unwrap() == data);
            // The name is taken: the copy is complete under its other name, and what was there is as before.
            let third = target("~copy 2");
            let mut early = Early {
                name: usual.file_name().unwrap(),
                id: None,
            };
            set_attrs(&usual, 0x80);
            fs::write(&usual, "theirs").unwrap();
            copy_by_system(size, &from, &third, false, Some(&mut early), &crew).unwrap();
            assert!(early.id.is_none() && fs::read(&third).unwrap() == data);
            assert_eq!(fs::read(&usual).unwrap(), b"theirs");
            for path in [&from, now, &usual, &third] {
                set_attrs(path, 0x80);
                fs::remove_file(path).unwrap();
            }
        }
        // Only plain names, which none of these is.
        let path = d.join("one");
        fs::write(&path, "x").unwrap();
        let file = fs::OpenOptions::new()
            .access_mode(0x0001_0000)
            .open(&path)
            .unwrap();
        for name in ["", "a:b", ":b", "a/b", r"a\b", r"..\b"] {
            assert!(!held::rename_here(&file, name.as_ref()), "{name}");
        }
        assert_eq!(streams(&path).len(), 1);
        assert!(held::rename_here(&file, "two".as_ref()));
        drop(file);
        fs::remove_file(d.join("two")).unwrap();
        // Cancelled when it has its final name: the system removes it, and has everything else stopped as well.
        let from = crate::util::literal(&d.join("from")).unwrap();
        fs::write(&from, &data).unwrap();
        let (first, last) = (from.with_file_name("~copy"), from.with_file_name("cancel"));
        let mut early = Early {
            name: last.file_name().unwrap(),
            id: None,
        };
        let size = data.len() as u64;
        let result = copy_by_system(size, &from, &first, false, Some(&mut early), &crew);
        assert_eq!(result, Err(Trouble::Cancelled));
        assert!(early.id.is_some());
        assert_ne!(crew.stop.load(Ordering::Relaxed), 0);
        assert_eq!(crate::ops::tests::names(&d), ["from"]);
    }
}
