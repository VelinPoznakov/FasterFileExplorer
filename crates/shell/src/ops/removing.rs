//! Permanent deletion. Links are removed, never followed.
use super::crew::Crew;
use super::disk::{self, Trouble};
use super::{Engine, How, Leftover, NOT_FOUND};
use crate::util::{literal, plain, pump_pending};
use fx_core::entry::ATTR_DIRECTORY;
use fx_core::ops::OpRecord;
use parking_lot::Mutex;
use std::ffi::OsString;
use std::fs::Metadata;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;

struct Folder {
    path: PathBuf,
    depth: usize,
}

#[derive(Default)]
struct Tree {
    /// Real folders, each before its contents.
    folders: Vec<Folder>,
    /// Files and links: folder index and name, or the full path for selected items.
    leaves: Vec<(Option<usize>, OsString)>,
    /// Folders we may not look into.
    closed: Vec<PathBuf>,
}

/// A folder that is not a link to one: only those have contents of their own.
fn is_real_folder(meta: &Metadata) -> bool {
    meta.file_attributes() & ATTR_DIRECTORY != 0 && !meta.file_type().is_symlink()
}

pub fn run(engine: &Engine, paths: Vec<PathBuf>) {
    let shared = &engine.shared;
    shared.show(None, 0, 0, false);
    let errors = shared.error_count();
    let mut tree = Tree::default();
    let mut roots = Vec::new();
    for path in paths {
        let found = literal(&path).and_then(|p| std::fs::symlink_metadata(&p).ok().map(|m| (p, m)));
        let Some((item, meta)) = found else {
            shared.error(&path, NOT_FOUND);
            continue;
        };
        roots.push((path, item.clone()));
        if is_real_folder(&meta) {
            tree.walk(engine, item);
        } else {
            tree.leaves.push((None, item.into()));
        }
    }
    if !shared.checkpoint() {
        return;
    }
    let Some(first) = roots.first() else { return };
    let threads = first.1.parent().map_or(1, disk::threads);

    let crew = Crew::new(
        shared,
        (tree.leaves.len() + tree.folders.len()) as u64,
        false,
    );
    let denied = Mutex::new(tree.closed.clone());
    let failed = |path: PathBuf, trouble: Trouble| match trouble {
        Trouble::Denied => denied.lock().push(path),
        // Somebody else was faster.
        _ if std::fs::symlink_metadata(&path).is_err() => {}
        other => shared.error(&plain(&path), &other.text()),
    };
    crew.each(threads, tree.leaves.len(), |i| {
        let (folder, name) = &tree.leaves[i];
        crew.starting(name);
        let path = folder.map_or_else(|| PathBuf::from(name), |f| tree.folders[f].path.join(name));
        if let Err(trouble) = disk::delete(&path) {
            failed(path, trouble);
        }
        crew.add(1);
    });
    // The shell gets the chance to ask for more rights before the folders have to be empty.
    let hand_over = |paths: Vec<PathBuf>| {
        let left = paths.iter().map(|p| Leftover {
            source: plain(p),
            folder: PathBuf::new(),
            name: OsString::new(),
            replace: false,
            selected: false,
        });
        engine.by_shell(How::Delete, left.collect(), &first.0, false);
    };
    let left = std::mem::take(&mut *denied.lock());
    // Something in a folder may stay, which has been reported or decided by the user then.
    let incomplete = !left.is_empty() || shared.error_count() > errors;
    if !shared.control().is_cancelled() && !left.is_empty() {
        hand_over(left);
    }
    let mut levels: Vec<Vec<usize>> = Vec::new();
    for (i, folder) in tree.folders.iter().enumerate() {
        levels.resize(levels.len().max(folder.depth + 1), Vec::new());
        levels[folder.depth].push(i);
    }
    for level in levels.iter().rev() {
        crew.each(threads, level.len(), |n| {
            let path = &tree.folders[level[n]].path;
            if let Err(trouble) = disk::delete(path)
                && (!incomplete || trouble == Trouble::Denied)
            {
                failed(path.clone(), trouble);
            }
            crew.add(1);
        });
    }
    let left = std::mem::take(&mut *denied.lock());
    if !shared.control().is_cancelled() && !shared.cancelled() && !left.is_empty() {
        hand_over(left);
    }

    let mut all = true;
    for (path, item) in roots {
        if std::fs::symlink_metadata(&item).is_err() {
            shared.record(OpRecord::DeletedForever { path });
        } else {
            all = false;
        }
    }
    if !all && shared.control().is_cancelled() {
        shared.set_cancelled();
    }
}

impl Tree {
    fn walk(&mut self, engine: &Engine, root: PathBuf) {
        let mut next = self.folders.len();
        self.folders.push(Folder {
            path: root,
            depth: 0,
        });
        while next < self.folders.len() {
            let current = next;
            next += 1;
            if current.is_multiple_of(64) {
                pump_pending();
            }
            if engine.shared.control().is_cancelled() {
                return;
            }
            let Folder { path, depth } = &self.folders[current];
            let depth = *depth + 1;
            let entries =
                match std::fs::read_dir(path).and_then(Iterator::collect::<Result<Vec<_>, _>>) {
                    Ok(entries) => entries,
                    Err(e) => {
                        match Trouble::from(e) {
                            Trouble::Denied => self.closed.push(path.clone()),
                            other => engine.shared.error(&plain(path), &other.text()),
                        }
                        continue;
                    }
                };
            for entry in entries {
                // Without knowing what it is it can only be treated as a file: a folder with contents refuses that.
                if entry.metadata().is_ok_and(|m| is_real_folder(&m)) {
                    self.folders.push(Folder {
                        path: entry.path(),
                        depth,
                    });
                } else {
                    self.leaves.push((Some(current), entry.file_name()));
                }
            }
        }
    }
}
