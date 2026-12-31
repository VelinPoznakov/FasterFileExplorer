//! Operations with an exact target name that must never overwrite: rename, undo moves, restore.
use super::copying::{Copying, Item, Taken};
use super::disk::{self, Trouble};
use super::held;
use super::names::{EntryKeys, key, unique};
use super::sink::Job;
use super::{
    EXISTS, Engine, How, INTO_ITSELF, Leftover, NOT_FOUND, forget_recycled, in_recycle_bin,
    is_inside,
};
use crate::places::attributes;
use crate::util::{Apartment, disk_path, plain};
use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use fx_core::ops::OpRecord;
use fx_core::rename::validate_name;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::UI::Shell::{
    FOF_RENAMEONCOLLISION, FOF_SILENT, SHCNE_RENAMEFOLDER, SHCNE_RENAMEITEM, SHCNF_PATHW,
    SHChangeNotify,
};
use windows::core::HSTRING;

/// Changes a name on disk. Never replaces anything.
fn rename_on_disk(from: &Path, to: &Path) -> Result<(), Trouble> {
    disk::rename_new(from, to)?;
    let (Some(folder), Some(old), Some(new)) = (to.parent(), from.file_name(), to.file_name())
    else {
        return Ok(());
    };
    // Some file systems (exFAT) report success for a change of nothing but the case, and do nothing.
    let unchanged = key(from) == key(to)
        && old != new
        && disk::stored_name(to).is_some_and(|stored| stored != new);
    if !unchanged {
        return Ok(());
    }
    let parked = folder.join(held::temporary_name().replace("copy", "rename"));
    disk::rename_new(to, &parked)?;
    // Virus scanners like to open whatever is new for a moment. On a busy computer that can be a long one, and giving up
    // would leave the item with a name that means nothing to anybody.
    const PATIENCE: Duration = Duration::from_secs(5);
    let start = Instant::now();
    loop {
        let Err(e) = disk::rename_new(&parked, to) else {
            return Ok(());
        };
        if disk::rename_new(&parked, from).is_ok() {
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(20));
        if start.elapsed() > PATIENCE {
            let name = parked.file_name().unwrap_or_default().display();
            return Err(Trouble::Other(format!(
                "The item had to keep the temporary name \u{201c}{name}\u{201d}: {}",
                e.text()
            )));
        }
    }
}

/// Rename or move within a volume, and tell Explorer windows about it.
fn move_raw(from: &Path, to: &Path) -> Result<(), Trouble> {
    let is_dir = attributes(from).is_some_and(|a| a & ATTR_DIRECTORY != 0);
    rename_on_disk(&disk_path(from), &disk_path(to))?;
    if cfg!(test) {
        return Ok(());
    }
    let (old, new) = (
        HSTRING::from(plain(from).as_path()),
        HSTRING::from(plain(to).as_path()),
    );
    let event = if is_dir {
        SHCNE_RENAMEFOLDER
    } else {
        SHCNE_RENAMEITEM
    };
    let _com = Apartment::enter();
    // SAFETY: with SHCNF_PATHW both items are NUL-terminated strings, read during the call.
    unsafe {
        SHChangeNotify(
            event,
            SHCNF_PATHW,
            Some(old.as_ptr().cast()),
            Some(new.as_ptr().cast()),
        )
    };
    Ok(())
}

/// Both paths name the same directory entry (differing in letter case, prefix or the way the folder is written).
fn same_item(a: &Path, b: &Path) -> bool {
    held::same_entry(a, b).unwrap_or_else(|| key(a) == key(b))
}

/// An item waiting under an intermediate name for a later step of the same request.
struct Parked {
    original: PathBuf,
    current: PathBuf,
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
        steps: Vec<(PathBuf, Result<PathBuf, String>)>,
        record: fn(PathBuf, PathBuf) -> OpRecord,
    ) {
        // For all the notifications together.
        let _com = (!cfg!(test)).then(Apartment::enter);
        let mut keys = EntryKeys::default();
        let mut key = |path: &Path| keys.of(path);
        let last_use: HashMap<String, usize> = steps
            .iter()
            .enumerate()
            .map(|(i, (p, _))| (key(p), i))
            .collect();
        let mut parked: Vec<Parked> = Vec::new();
        // Intermediate names that never came into being; the failure behind them has been reported.
        let mut broken = HashSet::new();
        for (i, (from, to)) in steps.into_iter().enumerate() {
            let source = key(&from);
            if broken.contains(&source) {
                continue;
            }
            let waiting = parked.iter().position(|p| key(&p.current) == source);
            let shown = waiting.map_or(&from, |p| &parked[p].original).clone();
            if !self.shared.step(&shown) {
                break;
            }
            let result = to.clone().and_then(|to| self.relocate(&from, &to));
            if let Err(e) = &result {
                self.shared.error(&shown, e);
            }
            let Ok(target) = to else { continue };
            let intermediate =
                key(&target) != source && last_use.get(&key(&target)).is_some_and(|&j| j > i);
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
            } else if intermediate && attributes(&target).is_none() {
                broken.insert(key(&target));
            }
        }
        for item in parked.iter().rev() {
            self.put_back(item);
        }
    }

    /// The final step for a parked item did not happen: it must not keep its temporary name.
    fn put_back(&self, item: &Parked) {
        let Some(attrs) = attributes(&item.current) else {
            return;
        };
        let home = unique(&item.original, attrs & ATTR_DIRECTORY != 0);
        match move_raw(&item.current, &home) {
            Ok(()) => {
                let new = (home != item.original).then_some(home);
                self.shared.correct_move(&item.original, &item.current, new);
            }
            Err(e) => self.shared.error(&item.current, &e.text()),
        }
    }

    pub(super) fn restore(&self, items: &[(PathBuf, PathBuf)]) {
        for (physical, original) in items {
            if !self.shared.step(original) {
                return;
            }
            let Some(attrs) = attributes(physical) else {
                self.shared.error(original, NOT_FOUND);
                continue;
            };
            match self.relocate(physical, &unique(original, attrs & ATTR_DIRECTORY != 0)) {
                Ok(Some(to)) => {
                    if in_recycle_bin(physical) {
                        forget_recycled(physical);
                    }
                    self.shared.record(OpRecord::Restored {
                        physical: physical.clone(),
                        to,
                    });
                }
                Ok(None) => {}
                Err(e) => self.shared.error(original, &e),
            }
        }
    }

    /// Undoes recycling at once, also when the operation has been cancelled. Failures are reported.
    pub(super) fn undo_recycling(&self, physical: &Path, original: &Path) -> bool {
        match self.relocate(physical, original) {
            Ok(Some(_)) => {
                if in_recycle_bin(physical) {
                    forget_recycled(physical);
                }
                true
            }
            Ok(None) => false,
            Err(e) => {
                self.shared.error(original, &e);
                false
            }
        }
    }

    /// Moves an item to an unoccupied path, recreating the folder if necessary. Never overwrites; changing only the case
    /// of a name works. Returns the final path, or `None` when what happened has been reported already.
    pub(super) fn relocate(&self, from: &Path, to: &Path) -> Result<Option<PathBuf>, String> {
        let attrs = attributes(from).ok_or(NOT_FOUND)?;
        if attributes(to).is_some() && !same_item(from, to) {
            return Err(EXISTS.to_owned());
        }
        let (Some(parent), Some(name)) = (to.parent(), to.file_name()) else {
            return Err("The original location is not valid.".into());
        };
        if is_inside(parent, from, attrs & ATTR_REPARSE_POINT == 0) {
            return Err(INTO_ITSELF.to_owned());
        }
        if let Some(refusal) = self.guard().refusal(from) {
            return Err(refusal.to_owned());
        }
        if attributes(parent).is_some() {
            return self.relocate_into(from, attrs, to, parent, name);
        }
        std::fs::create_dir_all(disk_path(parent)).map_err(|e| Trouble::from(e).text())?;
        let result = self.relocate_into(from, attrs, to, parent, name);
        if !matches!(result, Ok(Some(_))) {
            // The new folder stays, without a record.
            self.shared.unrecorded();
        }
        result
    }

    fn relocate_into(
        &self,
        from: &Path,
        attrs: u32,
        to: &Path,
        parent: &Path,
        name: &OsStr,
    ) -> Result<Option<PathBuf>, String> {
        let same_folder = from
            .parent()
            .is_some_and(|p| held::same_entry(p, parent) == Some(true));
        if attrs & ATTR_DIRECTORY != 0 && self.guard().is_known_folder(from) {
            return Ok(self.relocate_by_shell(from, to, same_folder));
        }
        if !same_folder && !self.same_volume(from, parent) {
            let before = self.shared.record_count();
            let item = Item {
                source: from.to_owned(),
                name: name.to_owned(),
                seen: None,
            };
            Copying::run(self, vec![item], parent, Taken::Fail, true);
            return Ok(self.take_moved(before));
        }
        let (old, new) = (from.parent().unwrap_or(from), disk_path(parent));
        let other_rights = !same_folder
            && !in_recycle_bin(from)
            && disk::passed_on(&disk_path(old)) != disk::passed_on(&new);
        let rights = other_rights
            .then(|| disk::Rights::of(&disk_path(from)).ok())
            .flatten();
        match move_raw(from, to) {
            Ok(()) => {
                if let Some(rights) = rights {
                    let _ = disk::adopt_rights(&disk_path(to), &rights);
                }
                Ok(Some(to.to_owned()))
            }
            // Administrator rights, or a folder in use: Windows asks, or offers to try again.
            Err(Trouble::Denied) => Ok(self.relocate_by_shell(from, to, same_folder)),
            Err(e) => Err(e.text()),
        }
    }

    pub(super) fn relocate_by_shell(
        &self,
        from: &Path,
        to: &Path,
        same_folder: bool,
    ) -> Option<PathBuf> {
        let before = self.shared.record_count();
        let (parent, name) = (to.parent()?, to.file_name()?);
        if same_folder {
            let item = self.item(from)?;
            // Should the name be taken in the meantime, the item gets a new one instead of replacing anything.
            self.perform(
                FOF_SILENT | FOF_RENAMEONCOLLISION,
                Job::new([(from, &item)], None),
                |op| {
                    // SAFETY: plain COM call with a live item and string.
                    self.check(from, unsafe {
                        op.RenameItem(&item, &HSTRING::from(name), None)
                    })
                },
            );
        } else {
            let (source, folder) = (from.to_owned(), parent.to_owned());
            let left = Leftover {
                source,
                folder,
                name: name.to_owned(),
                selected: true,
            };
            self.by_shell(How::Move, vec![left], parent, true);
        }
        self.take_moved(before)
    }

    /// Takes back the record of a complete move: the caller writes the one that fits the request.
    fn take_moved(&self, before: usize) -> Option<PathBuf> {
        let mut moved = None;
        for record in self.shared.take_records_since(before) {
            match record {
                OpRecord::Moved {
                    to,
                    replaced: false,
                    ..
                }
                | OpRecord::Renamed { to, .. } => moved = Some(to),
                other => self.shared.record(other),
            }
        }
        moved
    }
}
