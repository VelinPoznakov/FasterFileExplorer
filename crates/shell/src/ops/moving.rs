//! Moves within a volume: only names change, so nothing is copied and nothing can be lost halfway.
use super::copying::{Item, Taken, side};
use super::crew::Crew;
use super::disk::{self, Trouble};
use super::names::{NameSet, free_name, key};
use super::sink::Shared;
use super::{Engine, How, Leftover, NOT_FOUND};
use crate::util::{literal, plain};
use fx_core::entry::ATTR_DIRECTORY;
use fx_core::ops::{Conflict, OpRecord, Resolution};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// One change of place.
struct Step {
    from: PathBuf,
    folder: PathBuf,
    name: OsString,
    is_dir: bool,
    root: usize,
    replace: bool,
    /// The new folder grants other rights than the old one.
    other_rights: bool,
}

struct Root {
    source: PathBuf,
    name: OsString,
    /// Its contents go into an existing folder.
    merged: bool,
    replaced: AtomicBool,
    /// Something has been moved.
    touched: AtomicBool,
}

pub struct Moving<'a> {
    shared: &'a Shared,
    dest_dir: &'a Path,

    roots: Vec<Root>,
    steps: Vec<Step>,
    /// Source folders whose contents are moved into existing ones, outermost first.
    merged: Vec<PathBuf>,
    conflicts: Vec<(usize, Conflict)>,
    /// (old folder, new folder, whether they grant different rights), latest last.
    rights: Vec<(PathBuf, PathBuf, bool)>,
}

impl<'a> Moving<'a> {
    /// `items` must have different names (except with `NewName`), exist, and not contain the destination.
    pub fn run(engine: &'a Engine, items: Vec<Item>, dest_dir: &'a Path, taken: Taken) {
        let Some(dest) = literal(dest_dir) else {
            return engine
                .shared
                .error(dest_dir, "The destination folder is not valid.");
        };
        let mut this = Self {
            shared: &engine.shared,
            dest_dir,

            roots: Vec::new(),
            steps: Vec::new(),
            merged: Vec::new(),
            conflicts: Vec::new(),
            rights: Vec::new(),
        };
        let mut names = NameSet::default();
        for Item { source, mut name } in items {
            let meta = literal(&source).and_then(|p| std::fs::symlink_metadata(p).ok());
            let (Some(from), Some(meta)) = (literal(&source), meta) else {
                engine.shared.error(&source, NOT_FOUND);
                continue;
            };
            if taken == Taken::NewName {
                let is_dir = meta.file_attributes() & ATTR_DIRECTORY != 0;
                name = free_name(&name, is_dir, &|n| {
                    names.contains(n) || std::fs::symlink_metadata(dest.join(n)).is_ok()
                });
                names.insert(&name);
            }
            let root = this.roots.len();
            this.roots.push(Root {
                source,
                name: name.clone(),
                merged: false,
                replaced: AtomicBool::new(false),
                touched: AtomicBool::new(false),
            });
            this.gather(from, dest.clone(), name, root, true);
        }
        let denied = this.work();
        engine.by_shell(How::Move, denied, dest_dir, taken == Taken::NewName);
    }

    /// Finds the steps for one item: usually a single one, but a folder meeting a folder is taken apart.
    fn gather(
        &mut self,
        from: PathBuf,
        folder: PathBuf,
        name: OsString,
        root: usize,
        selected: bool,
    ) {
        let mut open = vec![(from, folder, name, selected)];
        while let Some((from, folder, name, selected)) = open.pop() {
            if self.shared.control().is_cancelled() {
                return;
            }
            let Ok(meta) = std::fs::symlink_metadata(&from) else {
                self.shared.error(&plain(&from), NOT_FOUND);
                continue;
            };
            let is_dir = meta.file_attributes() & ATTR_DIRECTORY != 0;
            let to = folder.join(&name);
            let other_rights = self.other_rights(&from, &folder);
            let step = Step {
                from,
                folder,
                name,
                is_dir,
                root,
                replace: false,
                other_rights,
            };
            let Ok(there) = std::fs::symlink_metadata(&to) else {
                self.steps.push(step);
                continue;
            };
            if disk::same_item(&step.from, &to) && is_dir {
                self.shared.error(
                    &plain(&step.from),
                    "The source and the destination are the same folder.",
                );
                continue;
            }
            let merge = is_dir
                && !meta.file_type().is_symlink()
                && std::fs::metadata(&to).is_ok_and(|m| m.is_dir());
            if !merge {
                let conflict = Conflict {
                    source: side(&step.from, &meta),
                    target: side(&to, &there),
                };
                self.conflicts.push((self.steps.len(), conflict));
                self.steps.push(step);
            } else {
                match std::fs::read_dir(&step.from).and_then(Iterator::collect::<Result<Vec<_>, _>>)
                {
                    Ok(children) => {
                        self.roots[root].merged |= selected;
                        for child in children {
                            open.push((child.path(), to.clone(), child.file_name(), false));
                        }
                        self.merged.push(step.from);
                    }
                    Err(e) => self
                        .shared
                        .error(&plain(&step.from), &Trouble::from(e).text()),
                }
            }
        }
    }

    fn other_rights(&mut self, item: &Path, folder: &Path) -> bool {
        let Some(old) = item.parent() else {
            return true;
        };
        let same = self
            .rights
            .last()
            .is_some_and(|(o, n, _)| o == old && n == folder);
        if !same {
            let differ = match (disk::passed_on(old), disk::passed_on(folder)) {
                (Some(a), Some(b)) => a != b,
                _ => true,
            };
            self.rights
                .push((old.to_owned(), folder.to_owned(), differ));
        }
        self.rights.last().is_none_or(|r| r.2)
    }

    /// Has the user decide about collisions; skipped steps are taken out of `waiting`. False = cancelled.
    fn settle(&mut self, waiting: &mut Vec<usize>) -> bool {
        let (steps, conflicts): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.conflicts).into_iter().unzip();
        if conflicts.is_empty() {
            return true;
        }
        let Some(answers) = self.shared.ask(conflicts) else {
            return false;
        };
        let mut coming: HashMap<String, NameSet> = HashMap::new();
        for step in &self.steps {
            coming
                .entry(key(&step.folder))
                .or_default()
                .insert(&step.name);
        }
        for (i, answer) in steps.into_iter().zip(answers) {
            let step = &mut self.steps[i];
            step.replace = false;
            match answer {
                Resolution::Replace if !step.is_dir => step.replace = true,
                Resolution::KeepBoth => {
                    let coming = coming.entry(key(&step.folder)).or_default();
                    let taken = |n: &OsStr| {
                        coming.contains(n) || std::fs::symlink_metadata(step.folder.join(n)).is_ok()
                    };
                    step.name = free_name(&step.name, step.is_dir, &taken);
                    coming.insert(&step.name);
                    let root = &mut self.roots[step.root];
                    if !root.merged {
                        root.name.clone_from(&step.name);
                    }
                }
                _ => waiting.retain(|w| *w != i),
            }
        }
        true
    }

    /// Returns what needs more rights than we have, and folders in use.
    fn work(mut self) -> Vec<Leftover> {
        let shared = self.shared;
        let mut waiting: Vec<usize> = (0..self.steps.len()).collect();
        let mut denied = Vec::new();
        let go = shared.checkpoint() && self.settle(&mut waiting);
        let crew = Crew::new(shared, waiting.len() as u64, false);
        let mut unfinished = !go;
        while go && !waiting.is_empty() {
            let failed = Mutex::new(Vec::new());
            let done = Mutex::new(0);
            crew.each(4, waiting.len(), |n| {
                let i = waiting[n];
                let step = &self.steps[i];
                crew.starting(&step.name);
                match step.take() {
                    Ok(()) => {
                        let root = &self.roots[step.root];
                        root.touched.store(true, Ordering::Relaxed);
                        root.replaced.fetch_or(step.replace, Ordering::Relaxed);
                        crew.add(1);
                    }
                    Err(trouble) => failed.lock().push((i, trouble)),
                }
                *done.lock() += 1;
            });
            unfinished = done.into_inner() < waiting.len();
            if unfinished {
                break;
            }
            let mut failed = failed.into_inner();
            failed.sort_unstable_by_key(|f| f.0);
            waiting.clear();
            for (i, trouble) in failed {
                match trouble {
                    // Taken in the meantime. Looked at anew: two folders may have to be merged now.
                    Trouble::Exists => {
                        let step = &self.steps[i];
                        let (from, folder, name) =
                            (step.from.clone(), step.folder.clone(), step.name.clone());
                        let (root, first) = (step.root, self.steps.len());
                        let selected =
                            from.parent().map(key) == self.roots[root].source.parent().map(key);
                        self.gather(from, folder, name, root, selected);
                        waiting.extend(first..self.steps.len());
                    }
                    Trouble::Denied => denied.push(i),
                    other => shared.error(&plain(&self.steps[i].from), &other.text()),
                }
            }
            if !self.settle(&mut waiting) {
                unfinished = true;
                break;
            }
        }
        // Innermost first. Folders that still contain something refuse to go, which is what we want.
        for folder in self.merged.iter().rev() {
            let _ = disk::delete(folder);
        }
        for root in self.roots.iter().filter(|r| r.merged) {
            // An empty folder has no contents to move, but is gone all the same.
            if literal(&root.source).is_some_and(|p| std::fs::symlink_metadata(p).is_err()) {
                root.touched.store(true, Ordering::Relaxed);
            }
        }
        if unfinished {
            shared.set_cancelled();
        }
        self.record();
        super::notify_folder(self.dest_dir);
        for root in &self.roots {
            if let Some(parent) = root.source.parent() {
                super::notify_folder(parent);
                break;
            }
        }
        if shared.cancelled() {
            Vec::new()
        } else {
            self.leftovers(&denied)
        }
    }

    fn record(&self) {
        for root in self
            .roots
            .iter()
            .filter(|r| r.touched.load(Ordering::Relaxed))
        {
            self.shared.record(OpRecord::Moved {
                from: root.source.clone(),
                to: self.dest_dir.join(&root.name),
                replaced: root.merged || root.replaced.load(Ordering::Relaxed),
            });
        }
    }

    fn leftovers(&self, denied: &[usize]) -> Vec<Leftover> {
        let left = denied.iter().map(|&i| {
            let step = &self.steps[i];
            let root = &self.roots[step.root];
            Leftover {
                source: if root.merged {
                    plain(&step.from)
                } else {
                    root.source.clone()
                },
                folder: step.folder.clone(),
                name: step.name.clone(),
                replace: step.replace,
                selected: !root.merged,
            }
        });
        left.collect()
    }
}

impl Step {
    fn take(&self) -> Result<(), Trouble> {
        let to = self.folder.join(&self.name);
        self.change_name(&to)?;
        if self.other_rights {
            // The item is where it belongs; like Explorer, do not make a fuss if only this fails.
            let _ = disk::adopt_rights(&to);
        }
        Ok(())
    }

    fn change_name(&self, to: &Path) -> Result<(), Trouble> {
        if !self.replace {
            return disk::rename_new(&self.from, to);
        }
        match std::fs::symlink_metadata(to) {
            Ok(meta) if meta.is_dir() => Err(Trouble::Exists),
            Ok(_) if disk::same_item(&self.from, to) => Err(Trouble::Other(
                "The source and the destination are the same file.".into(),
            )),
            Ok(_) => disk::rename_over(&self.from, to),
            Err(_) => disk::rename_new(&self.from, to),
        }
    }
}
