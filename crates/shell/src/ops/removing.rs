//! Permanent deletion. Links are removed, never followed, and nothing is deleted but the very items that were found when
//! the folders were read.
use super::crew::{Crew, READ_AT_ONCE};
use super::disk::{self, Trouble};
use super::held::{self, Holds, Id};
use super::sink::Shared;
use super::{Engine, How, Leftover, NOT_FOUND, real};
use crate::util::pump_pending;
use fx_core::ops::OpRecord;
use parking_lot::Mutex;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

struct Folder {
    /// Free of links.
    path: PathBuf,
    /// As the user knows it.
    shown: PathBuf,
    id: Id,
    depth: usize,
    /// We may not look into it.
    closed: bool,
}

/// A file or link.
struct Leaf {
    /// `None`: a selected item, and `name` is its whole path.
    folder: Option<usize>,
    name: OsString,
    id: Id,
}

#[derive(Default)]
struct Tree {
    /// Real folders, each before its contents.
    folders: Vec<Folder>,
    leaves: Vec<Leaf>,
}

pub fn run(engine: &Engine, paths: Vec<PathBuf>) {
    let shared = &*engine.shared;
    shared.show(None, 0, 0, false);
    let errors = shared.error_count();
    let reading = Crew::new(shared, 0, false);
    let mut tree = Tree::default();
    let mut roots = Vec::new();
    for path in paths {
        let item = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => real(parent).join(name),
            _ => continue,
        };
        let facts = match held::facts(&item, false) {
            Ok(facts) => facts,
            Err(Trouble::Denied) => {
                shared.error(&path, &Trouble::Denied.text());
                continue;
            }
            Err(_) => {
                shared.error(&path, NOT_FOUND);
                continue;
            }
        };
        roots.push((path.clone(), item.clone(), facts.id));
        if facts.is_dir() && !facts.is_link {
            tree.walk(&reading, shared, item, path, facts.id);
        } else {
            tree.leaves.push(Leaf {
                folder: None,
                name: item.into(),
                id: facts.id,
            });
        }
    }
    if !shared.checkpoint() {
        return;
    }
    let Some(first) = roots.first() else { return };
    // More of them only cost time when there is little to do (200 files: 0.13 s with six, 0.15 with twelve).
    let most = if tree.leaves.len() < 1000 {
        6
    } else {
        usize::MAX
    };
    let threads = first.1.parent().map_or(1, disk::threads).min(most);
    let crew = Crew::new(
        shared,
        (tree.leaves.len() + tree.folders.len()) as u64,
        false,
    );
    // (path for the shell, real path, identity)
    let denied = Mutex::new(Vec::new());
    for folder in tree.folders.iter().filter(|f| f.closed) {
        denied
            .lock()
            .push((folder.shown.clone(), folder.path.clone(), folder.id));
    }
    let failed = |shown: PathBuf, path: PathBuf, id: Id, trouble: Trouble| match trouble {
        Trouble::Denied => denied.lock().push((shown, path, id)),
        // Somebody else was faster.
        _ if held::is_gone(&path) => {}
        other => shared.error(&shown, &other.text()),
    };
    let deleted = AtomicBool::new(false);
    // Each folder is held while its contents are deleted, so that the way to them cannot be redirected.
    let holds = Holds::new(
        tree.folders.len(),
        tree.leaves.iter().filter_map(|l| l.folder),
    );
    crew.each(threads, tree.leaves.len(), |i| {
        let leaf = &tree.leaves[i];
        crew.starting(&leaf.name);
        let path = leaf.folder.map_or_else(
            || PathBuf::from(&leaf.name),
            |f| tree.folders[f].path.join(&leaf.name),
        );
        let hold = |f: usize| {
            holds.hold(f, || {
                held::pin(&tree.folders[f].path, Some(&tree.folders[f].id), false)
            })
        };
        if let Err(trouble) = leaf.folder.map_or(Ok(()), hold) {
            if let Some(folder) = leaf.folder
                && trouble != Trouble::Reported
            {
                shared.error(&tree.folders[folder].shown, &trouble.text());
            }
        } else if let Err(trouble) =
            held::delete(&path, &leaf.id).inspect(|()| deleted.store(true, Ordering::Relaxed))
        {
            let shown = leaf.folder.map_or_else(
                || {
                    roots
                        .iter()
                        .find(|r| r.1 == path)
                        .map_or_else(|| path.clone(), |r| r.0.clone())
                },
                |f| tree.folders[f].shown.join(&leaf.name),
            );
            failed(shown, path, leaf.id, trouble);
        }
        if let Some(folder) = leaf.folder {
            holds.release(folder);
        }
        crew.add(1);
    });
    drop(holds);
    // The shell gets the chance to ask for more rights before the folders have to be empty.
    let hand_over = |items: Vec<(PathBuf, PathBuf, Id)>| {
        // It works by path, so make sure once more that the path still means the item.
        let left = items
            .into_iter()
            .filter(|(_, path, id)| held::facts(path, false).is_ok_and(|f| f.id == *id));
        let left = left.map(|(source, ..)| Leftover {
            source,
            folder: PathBuf::new(),
            name: OsString::new(),
            selected: false,
        });
        engine.by_shell(How::Delete, left.collect(), &first.0, false);
    };
    let stopped = || shared.control().is_cancelled() || shared.cancelled();
    let left = std::mem::take(&mut *denied.lock());
    // Something in a folder may stay, which has been reported or decided by the user then.
    let incomplete = !left.is_empty() || shared.error_count() > errors;
    if !stopped() && !left.is_empty() {
        hand_over(left);
    }
    let mut levels: Vec<Vec<usize>> = Vec::new();
    for (i, folder) in tree.folders.iter().enumerate() {
        levels.resize(levels.len().max(folder.depth + 1), Vec::new());
        levels[folder.depth].push(i);
    }
    for level in levels.iter().rev().take_while(|_| !stopped()) {
        crew.each(threads, level.len(), |n| {
            let folder = &tree.folders[level[n]];
            if let Err(trouble) = held::delete(&folder.path, &folder.id)
                .inspect(|()| deleted.store(true, Ordering::Relaxed))
                && (!incomplete || trouble == Trouble::Denied)
            {
                failed(
                    folder.shown.clone(),
                    folder.path.clone(),
                    folder.id,
                    trouble,
                );
            }
            crew.add(1);
        });
    }
    let left = std::mem::take(&mut *denied.lock());
    if !stopped() && !left.is_empty() {
        hand_over(left);
    }

    let mut all = true;
    for (path, item, _) in roots {
        if held::is_gone(&item) {
            shared.record(OpRecord::DeletedForever { path });
        } else {
            all = false;
        }
    }
    if !all && deleted.into_inner() {
        shared.unrecorded();
    }
    if !all && shared.control().is_cancelled() {
        shared.set_cancelled();
    }
}

impl Tree {
    fn walk(&mut self, crew: &Crew, shared: &Shared, path: PathBuf, shown: PathBuf, id: Id) {
        let threads = disk::threads(&path);
        let mut next = self.folders.len();
        self.folders.push(Folder {
            path,
            shown,
            id,
            depth: 0,
            closed: false,
        });
        while next < self.folders.len() {
            pump_pending();
            let first = next;
            next = self.folders.len().min(first + READ_AT_ONCE);
            let results = crew.read(threads, next - first, |i| {
                let folder = &self.folders[first + i];
                held::pin(&folder.path, Some(&folder.id), false)
                    .and_then(|pinned| pinned.entries(&folder.path))
            });
            for (current, result) in (first..next).zip(results) {
                let folder = &self.folders[current];
                let (path, shown, depth) =
                    (folder.path.clone(), folder.shown.clone(), folder.depth + 1);
                let entries = match result {
                    // Cancelled.
                    None => return,
                    Some(Ok(entries)) => entries,
                    Some(Err(Trouble::Denied)) => {
                        self.folders[current].closed = true;
                        continue;
                    }
                    Some(Err(e)) => {
                        shared.error(&shown, &e.text());
                        continue;
                    }
                };
                for entry in entries {
                    if entry.facts.is_dir() && !entry.facts.is_link {
                        self.folders.push(Folder {
                            path: path.join(&entry.name),
                            shown: shown.join(&entry.name),
                            id: entry.facts.id,
                            depth,
                            closed: false,
                        });
                    } else {
                        self.leaves.push(Leaf {
                            folder: Some(current),
                            name: entry.name,
                            id: entry.facts.id,
                        });
                    }
                }
            }
        }
    }
}
