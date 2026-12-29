//! Our own copy engine, also used for moves to another volume (copy, verify, then delete the originals).
//!
//! The trees are read once, all name collisions are put to the user as one question, and only then the work starts.
//! What it never does: overwrite anything the user has not agreed to (files are created with FAIL_IF_EXISTS, folders with
//! CreateDirectory), leave a half-written file behind, or delete an original that is not safely at its new place.
use super::crew::Crew;
use super::disk::{self, Trouble, Volume};
use super::names::{NameSet, copy_name, free_name};
use super::sink::Shared;
use super::{Engine, How, Leftover, NOT_FOUND};
use crate::util::{literal, plain, pump_pending};
use fx_core::entry::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use fx_core::ops::{Conflict, ConflictSide, OpRecord, Resolution};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::Metadata;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows::Win32::Storage::FileSystem::{
    COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_CALLBACK_STREAM_FINISHED, COPYFILE2_MESSAGE,
    COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE,
};

/// From this size on a file counts as big: at most two of them are copied at the same time.
const BIG: u64 = 8 << 20;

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

/// An item to copy, and the name it is to get.
pub struct Item {
    pub source: PathBuf,
    pub name: OsString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    New,
    Replace,
    Skip,
}

struct Folder {
    source: PathBuf,
    /// Known once the folder it is in has been dealt with.
    target: PathBuf,
    /// Name at the destination.
    name: OsString,
    /// `None`: the folder the selected items are in, which stands for the destination folder.
    parent: Option<usize>,
    root: usize,
    depth: usize,
    attrs: u32,
    /// Set only for folders that stay empty; others get a new time anyway when they are filled.
    modified: Option<u64>,
    is_link: bool,
    /// The target exists and gets the contents.
    merge: bool,
    skip: bool,
    /// Ready to receive its contents.
    ready: bool,
    /// Created by us.
    created: bool,
    /// Could not be read or created without more rights.
    denied: bool,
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
    done: AtomicBool,
}

#[derive(Clone, Copy, Debug)]
enum Node {
    Folder(usize),
    File(usize),
}

struct Root {
    source: PathBuf,
    node: Node,
    /// Something at the destination has been created or changed for it.
    touched: AtomicBool,
}

pub struct Copying<'a> {
    shared: &'a Shared,
    dest_dir: &'a Path,
    taken: Taken,
    /// Delete the originals afterwards.
    moving: bool,
    volume: Volume,
    threads: usize,
    roots: Vec<Root>,
    folders: Vec<Folder>,
    files: Vec<File>,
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
        let Some(dest) = literal(dest_dir) else {
            return engine
                .shared
                .error(dest_dir, "The destination folder is not valid.");
        };
        engine.shared.show(None, 0, 0, true);
        let volume = Volume::of(&dest);
        let mut this = Self {
            shared: &engine.shared,
            dest_dir,
            taken,
            moving,
            threads: volume.threads,
            volume,
            roots: Vec::new(),
            folders: Vec::new(),
            files: Vec::new(),
        };
        let conflicts = this.scan(items, &dest);
        if !engine.shared.checkpoint() || !this.settle(conflicts) || !this.fits() {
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

    fn scan(&mut self, items: Vec<Item>, dest: &Path) -> Vec<(Node, Conflict)> {
        let mut conflicts = Vec::new();
        let mut names = NameSet::default();
        let mut parents: HashMap<PathBuf, usize> = HashMap::new();
        for Item { source, mut name } in items {
            let Some((path, meta)) = literal(&source)
                .and_then(|p| Some((p.clone(), std::fs::symlink_metadata(p).ok()?)))
            else {
                self.shared.error(&source, NOT_FOUND);
                continue;
            };
            let Some(from) = path.parent().map(Path::to_owned) else {
                self.shared.error(
                    &source,
                    "A whole drive cannot be copied at once. Select its contents instead.",
                );
                continue;
            };
            if self.taken == Taken::NewName {
                let is_dir = meta.file_attributes() & ATTR_DIRECTORY != 0;
                let taken = |n: &OsStr| {
                    names.contains(n) || std::fs::symlink_metadata(dest.join(n)).is_ok()
                };
                if taken(&name) {
                    name = if self.moving {
                        free_name(&name, is_dir, &taken)
                    } else {
                        copy_name(&name, is_dir, &taken)
                    };
                }
                names.insert(&name);
            }
            // Items from the same folder share its entry.
            let parent = match parents.get(&from) {
                Some(&index) => index,
                None => {
                    parents.insert(from.clone(), self.folders.len());
                    self.threads = self.threads.min(disk::threads(&from));
                    self.folders.push(Folder {
                        source: from,
                        target: dest.to_owned(),
                        name: OsString::new(),
                        parent: None,
                        root: self.roots.len(),
                        depth: 0,
                        attrs: 0,
                        modified: None,
                        is_link: false,
                        merge: true,
                        skip: false,
                        ready: true,
                        created: false,
                        denied: false,
                    });
                    self.folders.len() - 1
                }
            };
            let root = self.roots.len();
            let leaf = path.file_name().unwrap_or_default().to_owned();
            let new_name = (name != leaf).then_some(name);
            let first = self.folders.len();
            let Some((node, conflict)) = self.add(parent, leaf, new_name, &meta, root) else {
                continue;
            };
            self.roots.push(Root {
                source,
                node,
                touched: AtomicBool::new(false),
            });
            conflicts.extend(conflict.map(|c| (node, c)));
            self.walk(first, &mut conflicts);
        }
        conflicts
    }

    /// Reads all folders from index `next` on, including those found on the way.
    fn walk(&mut self, mut next: usize, conflicts: &mut Vec<(Node, Conflict)>) {
        while next < self.folders.len() {
            let current = next;
            next += 1;
            if current.is_multiple_of(64) {
                pump_pending();
            }
            if self.shared.control().is_cancelled() {
                return;
            }
            // Never into links: they may lead out of the tree or in circles.
            if self.folders[current].is_link {
                continue;
            }
            let entries = std::fs::read_dir(&self.folders[current].source)
                .and_then(Iterator::collect::<Result<Vec<_>, _>>);
            let entries = match entries {
                Ok(entries) => entries,
                Err(e) => {
                    self.give_up_folder(current, e.into());
                    continue;
                }
            };
            if !entries.is_empty() {
                self.folders[current].modified = None;
            }
            let root = self.folders[current].root;
            for entry in entries {
                match entry.metadata() {
                    Ok(meta) => {
                        if let Some((node, Some(conflict))) =
                            self.add(current, entry.file_name(), None, &meta, root)
                        {
                            conflicts.push((node, conflict));
                        }
                    }
                    Err(e) => self
                        .shared
                        .error(&plain(&entry.path()), &Trouble::from(e).text()),
                }
            }
        }
    }

    fn give_up_folder(&mut self, index: usize, trouble: Trouble) {
        let folder = &mut self.folders[index];
        if trouble == Trouble::Denied {
            folder.denied = true;
        } else {
            folder.skip = true;
            self.shared.error(&plain(&folder.source), &trouble.text());
        }
    }

    /// Adds one item found in `folder`. Returns its entry and the collision it causes, if any.
    fn add(
        &mut self,
        folder: usize,
        name: OsString,
        new_name: Option<OsString>,
        meta: &Metadata,
        root: usize,
    ) -> Option<(Node, Option<Conflict>)> {
        let parent = &self.folders[folder];
        let (source, target) = (
            parent.source.join(&name),
            parent.target.join(new_name.as_ref().unwrap_or(&name)),
        );
        // Below a folder that does not exist yet nothing can collide.
        let existing = if parent.merge {
            std::fs::symlink_metadata(&target).ok()
        } else {
            None
        };
        let is_link = meta.file_type().is_symlink();
        let is_dir = meta.file_attributes() & ATTR_DIRECTORY != 0;
        let mut modified = meta.last_write_time();
        let mut size = if is_dir { 0 } else { meta.len() };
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
        let merge = is_dir
            && !(is_link && self.moving)
            && existing.is_some()
            && std::fs::metadata(&target).is_ok_and(|t| t.is_dir());
        let conflict = existing.filter(|_| !merge).map(|t| Conflict {
            source: ConflictSide {
                path: plain(&source),
                is_dir,
                size,
                modified,
            },
            target: side(&target, &t),
        });
        let node = if is_dir {
            self.folders.push(Folder {
                source,
                target,
                name: new_name.unwrap_or(name),
                parent: Some(folder),
                root,
                depth,
                attrs: meta.file_attributes(),
                modified: Some(modified),
                is_link,
                merge,
                skip: false,
                ready: false,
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
                done: AtomicBool::new(false),
            });
            Node::File(self.files.len() - 1)
        };
        Some((node, conflict))
    }

    // --- Collisions ---

    /// Has the user decide about all of them at once. False = cancelled.
    fn settle(&mut self, conflicts: Vec<(Node, Conflict)>) -> bool {
        if conflicts.is_empty() {
            return true;
        }
        if self.taken == Taken::Fail {
            for (node, conflict) in conflicts {
                self.shared.error(&conflict.source.path, super::EXISTS);
                self.decide(node, Resolution::Skip, &HashMap::new());
            }
            return true;
        }
        let (nodes, conflicts): (Vec<_>, Vec<_>) = conflicts.into_iter().unzip();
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
        let into = &self.folders[parent].target;
        let taken = |n: &OsStr| {
            coming
                .get(&self.place(parent))
                .is_some_and(|c| c.contains(n))
                || std::fs::symlink_metadata(into.join(n)).is_ok()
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
        let shared = self.shared;
        for file in &mut self.files {
            if self.folders[file.folder].skip {
                file.fate = Fate::Skip;
            } else if file.size > self.volume.max_file && file.fate != Fate::Skip {
                file.fate = Fate::Skip;
                let path = plain(&self.folders[file.folder].source.join(&file.name));
                shared.error(&path, "The file is too large for the file system of the destination (FAT32, at most 4 GB).");
            }
        }
        let bytes = self.bytes();
        if bytes > self.volume.free {
            let size = fx_core::format::size;
            let text = format!(
                "There is not enough space on the destination disk: {} needed, {} free. Nothing was copied.",
                size(bytes),
                size(self.volume.free)
            );
            shared.error(self.dest_dir, &text);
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

    /// Returns what needs more rights than we have.
    fn work(mut self) -> Vec<Leftover> {
        let shared = self.shared;
        let crew = Crew::new(shared, self.bytes(), true);
        self.make_folders(&crew);
        let mut waiting: Vec<usize> = (0..self.files.len())
            .filter(|&i| self.files[i].fate != Fate::Skip)
            .collect();
        let mut denied = Vec::new();
        let mut full = false;
        // More than one round only if names have been taken while we were working.
        while !waiting.is_empty() && crew.go_on() {
            let failed = Mutex::new(Vec::new());
            let queue = Mutex::new(Queue::new(&self.files, &waiting));
            crew.run(
                self.threads.min(waiting.len()),
                || queue.lock().next(),
                |i| {
                    let file = &self.files[i];
                    if self.folders[file.folder].ready {
                        crew.starting(&file.name);
                        match self.copy_file(file, &crew) {
                            Ok(()) => {
                                file.done.store(true, Ordering::Relaxed);
                                self.roots[file.root].touched.store(true, Ordering::Relaxed);
                            }
                            Err(Trouble::Full) => {
                                crew.stop.store(1, Ordering::Relaxed);
                                failed.lock().push((i, Trouble::Full));
                            }
                            Err(trouble) => failed.lock().push((i, trouble)),
                        }
                    }
                    if file.size >= BIG {
                        queue.lock().big_active -= 1;
                    }
                },
            );
            let mut failed = failed.into_inner();
            failed.sort_unstable_by_key(|f| f.0);
            waiting.clear();
            let mut conflicts = Vec::new();
            for (i, trouble) in failed {
                let file = &self.files[i];
                let folder = &self.folders[file.folder];
                let source = folder.source.join(&file.name);
                match trouble {
                    Trouble::Cancelled => {}
                    Trouble::Full => full = true,
                    Trouble::Denied => denied.push(i),
                    Trouble::Exists => {
                        let target = folder.target.join(file.target_name());
                        // Gone again: simply try once more.
                        if let Ok(meta) = std::fs::symlink_metadata(&target) {
                            let path = plain(&source);
                            let (size, modified) = (file.size, file.modified);
                            let source = ConflictSide {
                                path,
                                is_dir: false,
                                size,
                                modified,
                            };
                            conflicts.push((
                                Node::File(i),
                                Conflict {
                                    source,
                                    target: side(&target, &meta),
                                },
                            ));
                        }
                        waiting.push(i);
                    }
                    Trouble::Other(text) => shared.error(&plain(&source), &text),
                }
            }
            if full {
                shared.error(
                    self.dest_dir,
                    "The destination disk is full. Not everything was copied.",
                );
                break;
            }
            if !self.settle(conflicts) {
                break;
            }
            waiting.retain(|&i| self.files[i].fate != Fate::Skip);
        }
        if shared.control().is_cancelled() {
            let open = |f: &File| f.fate != Fate::Skip && !f.done.load(Ordering::Relaxed);
            if self.files.iter().any(open) || self.folders.iter().any(|f| !f.ready && !f.skip) {
                shared.set_cancelled();
            }
        }
        let cancelled = shared.cancelled() || full;
        let deleted = if self.moving && !cancelled {
            self.delete_sources()
        } else {
            Vec::new()
        };
        self.record(&deleted);
        super::notify_folder(self.dest_dir);
        if cancelled {
            Vec::new()
        } else {
            self.leftovers(&denied)
        }
    }

    /// Creates the folders level by level, so that each finds the one it belongs into.
    fn make_folders(&mut self, crew: &Crew) {
        let deepest = self.folders.iter().map(|f| f.depth).max().unwrap_or(0);
        let mut levels = vec![Vec::new(); deepest + 1];
        for (i, folder) in self.folders.iter().enumerate() {
            levels[folder.depth].push(i);
        }
        for mut level in levels.into_iter().skip(1) {
            while !level.is_empty() && crew.go_on() {
                for &i in &level {
                    if let Some(parent) = self.folders[i].parent.map(|p| &self.folders[p]) {
                        let (ready, target) = (
                            parent.ready && !parent.skip,
                            parent.target.join(&self.folders[i].name),
                        );
                        self.folders[i].target = target;
                        // Without its parent it goes nowhere; whoever reported the parent has reported this one.
                        self.folders[i].skip |= !ready;
                    }
                }
                level.retain(|&i| !self.folders[i].skip && !self.folders[i].denied);
                let results: Vec<_> = level.iter().map(|_| Mutex::new(None)).collect();
                crew.each(self.threads, level.len(), |n| {
                    let folder = &self.folders[level[n]];
                    crew.starting(&folder.name);
                    *results[n].lock() = Some(self.make_folder(folder));
                });
                let mut conflicts = Vec::new();
                let mut again = Vec::new();
                for (&i, result) in level.iter().zip(results) {
                    let Some(result) = result.into_inner() else {
                        continue;
                    };
                    let folder = &mut self.folders[i];
                    match result {
                        Ok(created) => {
                            (folder.ready, folder.created) = (true, created);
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
                            if let Ok(meta) = std::fs::symlink_metadata(&folder.target) {
                                let source = ConflictSide {
                                    path: plain(&folder.source),
                                    is_dir: true,
                                    size: 0,
                                    modified: folder.modified.unwrap_or_default(),
                                };
                                let target = side(&folder.target, &meta);
                                conflicts.push((Node::Folder(i), Conflict { source, target }));
                            }
                            again.push(i);
                        }
                        Err(trouble) => self.give_up_folder(i, trouble),
                    }
                }
                if !self.settle(conflicts) {
                    return;
                }
                level = again;
            }
        }
    }

    /// True = created, false = existed already and gets the contents.
    fn make_folder(&self, folder: &Folder) -> Result<bool, Trouble> {
        if folder.is_link && self.moving {
            disk::clone_link(&folder.source, &folder.target, true)?;
            return Ok(true);
        }
        match disk::make_folder(&folder.target) {
            Ok(()) => {}
            // Also in a place where creating anything would be denied.
            Err(_) if std::fs::metadata(&folder.target).is_ok_and(|m| m.is_dir()) => {
                return Ok(false);
            }
            Err(e) => return Err(e),
        }
        // From here on the folder is ours. What follows are details whose failure is no reason to give up.
        if let Some(modified) = folder.modified {
            let _ = disk::set_modified(&folder.target, modified);
        }
        let attrs = folder.attrs & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE);
        if attrs != 0 {
            let _ = disk::set_attributes(&folder.target, attrs);
        }
        Ok(true)
    }

    fn copy_file(&self, file: &File, crew: &Crew) -> Result<(), Trouble> {
        let folder = &self.folders[file.folder];
        let (from, to) = (
            folder.source.join(&file.name),
            folder.target.join(file.target_name()),
        );
        let existing = if file.fate == Fate::Replace {
            std::fs::symlink_metadata(&to).ok()
        } else {
            None
        };
        let Some(existing) = existing else {
            return self.copy_data(file, &from, &to, crew);
        };
        if existing.is_dir() {
            return Err(Trouble::Exists);
        }
        if disk::same_item(&from, &to) {
            return Err(Trouble::Other(
                "The source and the destination are the same file.".into(),
            ));
        }
        // Next to the old file first, which stays intact until the new one is complete.
        let temporary = folder.target.join(temporary_name());
        self.copy_data(file, &from, &temporary, crew)?;
        let swap = || {
            if !self.moving && !existing.file_type().is_symlink() {
                disk::inherit_identity(&temporary, &to)?;
            }
            disk::rename_over(&temporary, &to)
        };
        swap().inspect_err(|_| {
            let _ = disk::delete(&temporary);
            crew.take_back(file.size);
        })
    }

    fn copy_data(&self, file: &File, from: &Path, to: &Path, crew: &Crew) -> Result<(), Trouble> {
        if file.is_link {
            return disk::clone_link(from, to, false);
        }
        let mut current = Current { crew, counted: 0 };
        let result = disk::copy_new(
            from,
            to,
            &crew.stop,
            Some(progress),
            (&raw mut current).cast(),
        );
        let result = match result {
            Ok(()) if self.moving => disk::flush(to),
            other => other,
        };
        match &result {
            Ok(()) => current.count(file.size),
            Err(_) => crew.take_back(current.counted),
        }
        result
    }

    // --- Afterwards ---

    /// Deletes what has arrived safely at the other volume; returns which roots are gone completely.
    fn delete_sources(&self) -> Vec<bool> {
        let shared = self.shared;
        let crew = Crew::new(shared, 0, false);
        crew.each(self.threads, self.files.len(), |i| {
            let file = &self.files[i];
            if !file.done.load(Ordering::Relaxed) {
                return;
            }
            let folder = &self.folders[file.folder];
            let source = folder.source.join(&file.name);
            let problem = match self.arrived(file, &source, &folder.target.join(file.target_name()))
            {
                Ok(()) => disk::delete(&source).err().map(|e| {
                    format!(
                        "The item was copied, but the original could not be deleted: {}",
                        e.text()
                    )
                }),
                Err(problem) => Some(problem.to_owned()),
            };
            if let Some(problem) = problem {
                shared.error(&plain(&source), &problem);
            }
        });
        // Innermost first. Folders that still contain something refuse to go, which is what we want.
        for folder in self
            .folders
            .iter()
            .rev()
            .filter(|f| f.parent.is_some() && f.ready)
        {
            if !crew.go_on() {
                break;
            }
            // Copies leave data attached to the folder itself behind, like Explorer. A move must not lose it.
            if !folder.is_link
                && let Err(e) = disk::carry_streams(&folder.source, &folder.target)
            {
                let text = format!(
                    "The folder's additional data could not be moved: {}",
                    e.text()
                );
                shared.error(&plain(&folder.source), &text);
                continue;
            }
            let _ = disk::delete(&folder.source);
        }
        if shared.control().is_cancelled() {
            shared.set_cancelled();
        }
        self.roots
            .iter()
            .map(|r| literal(&r.source).is_some_and(|p| std::fs::symlink_metadata(p).is_err()))
            .collect()
    }

    fn arrived(&self, file: &File, source: &Path, target: &Path) -> Result<(), &'static str> {
        if file.is_link {
            return Ok(());
        }
        let now = std::fs::symlink_metadata(source).map_err(|_| NOT_FOUND)?;
        let copy = std::fs::symlink_metadata(target)
            .map_err(|_| "The copy has disappeared. The original was kept.")?;
        if now.len() != file.size || now.last_write_time() != file.modified {
            return Err("The file was changed while it was being moved. The original was kept.");
        }
        if copy.len() != file.size {
            return Err("The copy is not complete. The original was kept.");
        }
        if !self.volume.streams && disk::has_named_streams(source) {
            return Err(
                "The destination cannot store the file's additional data. The original was kept.",
            );
        }
        Ok(())
    }

    /// One record for each selected item for which something has happened. `gone`: for moves, whose original is gone.
    fn record(&self, gone: &[bool]) {
        for (i, root) in self.roots.iter().enumerate() {
            // An empty folder merged into another has nothing to copy, but after a move it is gone all the same.
            if !root.touched.load(Ordering::Relaxed) && gone.get(i) != Some(&true) {
                continue;
            }
            let (name, exists, replaced) = match root.node {
                Node::Folder(f) => (
                    &*self.folders[f].name,
                    self.folders[f].ready,
                    !self.folders[f].created,
                ),
                Node::File(f) => {
                    let file = &self.files[f];
                    (
                        file.target_name(),
                        file.done.load(Ordering::Relaxed),
                        file.fate == Fate::Replace,
                    )
                }
            };
            if !exists {
                continue;
            }
            let (from, to) = (root.source.clone(), self.dest_dir.join(name));
            let partly = !gone.is_empty() && !gone[i] && self.partly_gone(i);
            let record = if gone.get(i) == Some(&true) || partly {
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

    fn partly_gone(&self, root: usize) -> bool {
        self.files.iter().any(|f| {
            f.root == root
                && f.done.load(Ordering::Relaxed)
                && std::fs::symlink_metadata(self.folders[f.folder].source.join(&f.name)).is_err()
        })
    }

    fn leftovers(&self, denied: &[usize]) -> Vec<Leftover> {
        let root_of = |node: Node| {
            self.roots.iter().find(|r| match (r.node, node) {
                (Node::Folder(a), Node::Folder(b)) | (Node::File(a), Node::File(b)) => a == b,
                _ => false,
            })
        };
        let mut left = Vec::new();
        for (i, folder) in self
            .folders
            .iter()
            .enumerate()
            .filter(|(_, f)| f.denied && !f.skip)
        {
            let Some(parent) = folder.parent.map(|p| &self.folders[p]).filter(|p| p.ready) else {
                continue;
            };
            left.push(Leftover {
                source: root_of(Node::Folder(i))
                    .map_or_else(|| plain(&folder.source), |r| r.source.clone()),
                folder: parent.target.clone(),
                name: folder.name.clone(),
                replace: false,
                selected: root_of(Node::Folder(i)).is_some(),
            });
        }
        for &i in denied {
            let (file, folder) = (&self.files[i], &self.folders[self.files[i].folder]);
            left.push(Leftover {
                source: root_of(Node::File(i)).map_or_else(
                    || plain(&folder.source.join(&file.name)),
                    |r| r.source.clone(),
                ),
                folder: folder.target.clone(),
                name: file.target_name().to_owned(),
                replace: file.fate == Fate::Replace,
                selected: root_of(Node::File(i)).is_some(),
            });
        }
        left
    }
}

impl File {
    fn target_name(&self) -> &OsStr {
        self.new_name.as_ref().unwrap_or(&self.name)
    }
}

pub fn side(path: &Path, meta: &Metadata) -> ConflictSide {
    let is_dir = meta.file_attributes() & ATTR_DIRECTORY != 0;
    let size = if is_dir { 0 } else { meta.len() };
    ConflictSide {
        path: plain(path),
        is_dir,
        size,
        modified: meta.last_write_time(),
    }
}

/// Unique within this process and unlike anything else; should it exist after all, the copy fails without harm.
fn temporary_name() -> String {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let time = fx_core::format::now_filetime();
    format!("~copy-{:x}-{time:x}-{number:x}.tmp", std::process::id())
}

/// Files still to be copied, next one last.
struct Queue {
    small: Vec<usize>,
    big: Vec<usize>,
    big_active: usize,
}

impl Queue {
    fn new(files: &[File], waiting: &[usize]) -> Self {
        let (big, small) = waiting.iter().rev().partition(|&&i| files[i].size >= BIG);
        Self {
            small,
            big,
            big_active: 0,
        }
    }
    /// One big file runs beside the small ones from the start, so that it does not hold everybody up at the end.
    fn next(&mut self) -> Option<usize> {
        let limit = if self.small.is_empty() { 2 } else { 1 };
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
struct Current<'a> {
    crew: &'a Crew<'a>,
    /// Bytes already reported.
    counted: u64,
}

impl Current<'_> {
    fn count(&mut self, transferred: u64) {
        self.crew.add(transferred.saturating_sub(self.counted));
        self.counted = self.counted.max(transferred);
    }
}

unsafe extern "system" fn progress(
    message: *const COPYFILE2_MESSAGE,
    context: *const c_void,
) -> COPYFILE2_MESSAGE_ACTION {
    // SAFETY: the system passes a valid message and the context given to it, which `copy_data` keeps alive and does not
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
            COPYFILE2_PROGRESS_CONTINUE
        } else {
            COPYFILE2_PROGRESS_CANCEL
        }
    }
}
