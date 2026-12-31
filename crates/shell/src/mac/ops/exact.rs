//! Operations with an exact target name that must never overwrite: rename, undo moves, restore.
use super::disk::{Dir, How, Result, Trouble};
use super::names::{free_name, is_same_text, key, temporary};
use super::transfer::{self, Mode, Taken};
use super::{Engine, Folder, INTO_ITSELF, Selected, kept_name};
use fx_core::ops::OpRecord;
use fx_core::rename::validate_name;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// An item waiting under an intermediate name for a later step of the same request.
struct Parked {
    original: PathBuf,
    current: PathBuf,
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// `path`, or the next free name in its folder.
fn unique(path: &Path, is_dir: bool) -> PathBuf {
    let name = path.file_name().unwrap_or_default();
    path.with_file_name(free_name(name, is_dir, &|n| {
        exists(&path.with_file_name(n))
    }))
}

fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

impl Engine {
    pub(super) fn rename(&self, renames: &[(PathBuf, String)]) {
        let steps = renames
            .iter()
            .filter(|(from, name)| from.file_name() != Some(OsStr::new(name)))
            .map(|(from, name)| {
                let to = match (from.file_name().and(from.parent()), validate_name(name)) {
                    (None, _) => Err("This item cannot be renamed.".to_owned()),
                    (_, Err(e)) => Err(format!("{e}.")),
                    (Some(parent), Ok(())) => Ok(parent.join(name)),
                };
                (from.clone(), to)
            });
        self.run_steps(steps.collect(), |from, to| OpRecord::Renamed { from, to });
    }

    pub(super) fn move_exact(&self, pairs: &[(PathBuf, PathBuf)]) {
        let steps = pairs
            .iter()
            .map(|(from, to)| (from.clone(), Ok(to.clone())))
            .collect();
        self.run_steps(steps, |from, to| OpRecord::Moved {
            from,
            to,
            replaced: false,
        });
    }

    /// Strictly in the order given: cycles are resolved through temporary names, so later steps may refer to the results
    /// of earlier ones. If a cycle breaks, whatever waits under a temporary name gets its old one back.
    fn run_steps(
        &self,
        steps: Vec<(PathBuf, std::result::Result<PathBuf, String>)>,
        record: fn(PathBuf, PathBuf) -> OpRecord,
    ) {
        let last_use: HashMap<PathBuf, usize> = steps
            .iter()
            .enumerate()
            .map(|(i, (from, _))| (from.clone(), i))
            .collect();
        let mut parked: Vec<Parked> = Vec::new();
        // Intermediate names that never came into being; the failure behind them has been reported.
        let mut broken = HashSet::new();
        for (i, (from, to)) in steps.into_iter().enumerate() {
            if broken.contains(&from) {
                continue;
            }
            let waiting = parked.iter().position(|p| p.current == from);
            let shown = waiting.map_or(&from, |p| &parked[p].original).clone();
            if !self.shared.step(&shown) {
                break;
            }
            let result = to
                .clone()
                .map_err(Trouble::Text)
                .and_then(|to| self.relocate(&from, &to));
            if let Err(e) = &result {
                self.shared.error(&shown, &e.text());
            }
            let Ok(target) = to else { continue };
            let intermediate = target != from && last_use.get(&target).is_some_and(|&j| j > i);
            if let Ok(Some(to)) = result {
                self.shared.record(record(from.clone(), to.clone()));
                if let Some(waiting) = waiting {
                    parked.remove(waiting);
                }
                if intermediate {
                    parked.push(Parked {
                        original: from,
                        current: to,
                    });
                }
            } else if intermediate && !exists(&target) {
                broken.insert(target);
            }
        }
        for item in parked.iter().rev() {
            self.put_back(item);
        }
    }

    /// The final step for a parked item did not happen: it must not keep its temporary name.
    fn put_back(&self, item: &Parked) {
        let there = std::fs::symlink_metadata(&item.current);
        if there.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return;
        }
        let home = unique(&item.original, is_dir(&item.current));
        match self.relocate(&item.current, &home) {
            Ok(Some(home)) => {
                let new = (home != item.original).then_some(home);
                self.shared.correct_move(&item.original, &item.current, new);
            }
            Ok(None) => {}
            Err(e) => self.shared.error(&item.current, &e.text()),
        }
    }

    pub(super) fn restore(&self, items: &[(PathBuf, PathBuf)]) {
        for (physical, original) in items {
            if !self.shared.step(original) {
                return;
            }
            match self.relocate(physical, &unique(original, is_dir(physical))) {
                Ok(Some(to)) => self.shared.record(OpRecord::Restored {
                    physical: physical.clone(),
                    to,
                }),
                Ok(None) => {}
                Err(e) => self.shared.error(original, &e.text()),
            }
        }
    }

    /// Undoes recycling at once, also when the operation has been cancelled. Failures are reported.
    pub(super) fn undo_recycling(&self, physical: &Path, original: &Path) -> bool {
        match self.relocate(physical, original) {
            Ok(to) => to.is_some(),
            Err(e) => {
                self.shared.error(original, &e.text());
                false
            }
        }
    }

    /// Moves an item to an unoccupied path, recreating the folder if necessary. Never overwrites; changing only the case
    /// of a name works. Returns the final path, or `None` when what happened has been reported already.
    fn relocate(&self, from: &Path, to: &Path) -> Result<Option<PathBuf>> {
        let item = self.look_up_one(from)?;
        if let Some(refusal) = self.refusal(&item) {
            return Err(refusal.into());
        }
        let (Some(parent), Some(name)) = (to.parent(), to.file_name()) else {
            return Err("The original location is not valid.".into());
        };
        // Also if the folder does not exist yet.
        let around = parent.ancestors().find(|a| exists(a));
        if item.facts.is_dir()
            && around
                .and_then(|a| Folder::new(a).ok())
                .is_some_and(|a| a.chain.contains(&item.facts.id()))
        {
            return Err(INTO_ITSELF.into());
        }
        if exists(parent) {
            return self.relocate_into(item, parent, name);
        }
        std::fs::create_dir_all(parent)?;
        let result = self.relocate_into(item, parent, name);
        if !matches!(result, Ok(Some(_))) {
            // The new folder stays, without a record.
            self.shared.unrecorded();
        }
        result
    }

    fn relocate_into(
        &self,
        item: Selected,
        parent: &Path,
        name: &OsStr,
    ) -> Result<Option<PathBuf>> {
        let dest = Folder::new(parent)?;
        let same_folder = item.folder.facts.id() == dest.facts.id();
        if same_folder || self.is_near(&item, &dest) {
            if let Some(refusal) = self.leaves_cloud(&item, &dest) {
                return Err(refusal);
            }
            let (from, to) = (item.folder.open()?, dest.open()?);
            let new = (&to, name);
            let placed = match self.place((&from, &item.name), new, item.facts.is_dir()) {
                Err(Trouble::Exists) if same_folder => self.change_spelling(&to, &item, name),
                Ok(()) if same_folder && key(&item.name) == key(name) => {
                    self.check_spelling(&to, &item, name)
                }
                result => result,
            };
            return placed
                .map(|()| Some(parent.join(name)))
                .map_err(|e| item.facts.explain(e));
        }
        let before = self.shared.record_count();
        let items = vec![(item, Some(name.to_owned()))];
        transfer::run(self, items, (&dest, parent), Taken::Fail, Mode::Far);
        // The caller writes the record that fits the request.
        let mut moved = None;
        for record in self.shared.take_records_since(before) {
            match record {
                OpRecord::Moved {
                    to,
                    replaced: false,
                    ..
                } => moved = Some(to),
                other => self.shared.record(other),
            }
        }
        Ok(moved)
    }

    /// The new name is taken, but perhaps by the item itself: names that differ only in case, or in how letters with marks
    /// are stored, are the same on most volumes.
    fn change_spelling(&self, dir: &Dir, item: &Selected, new: &OsStr) -> Result<()> {
        let there = dir.stat(new)?;
        let is_itself = there.id() == item.facts.id() && key(&item.name) == key(new);
        // On volumes where case matters, both can exist, even as two names of one file.
        let alike = dir.names()?.iter().filter(|n| key(n) == key(new)).count();
        if !is_itself || alike != 1 {
            return Err(Trouble::Exists);
        }
        dir.rename(&item.name, dir, new, How::Over)?;
        self.check_spelling(dir, item, new)
    }

    /// Some volumes (exFAT) report success for such a change, and do nothing.
    fn check_spelling(&self, dir: &Dir, item: &Selected, new: &OsStr) -> Result<()> {
        if dir.names()?.iter().any(|n| is_same_text(n, new)) {
            return Ok(());
        }
        let (parked, is_dir) = (temporary("rename"), item.facts.is_dir());
        self.place((dir, new), (dir, &parked), is_dir)?;
        let Err(e) = self.place((dir, &parked), (dir, new), is_dir) else {
            return Ok(());
        };
        match self.place((dir, &parked), (dir, &item.name), is_dir) {
            Ok(()) => Err(e),
            Err(_) => Err(kept_name(&parked, &e)),
        }
    }
}
