//! Carries out what the comparison of two folders has led to, by means of what the engines of Windows and macOS (this file
//! belongs to both) do anyway. A file that is replaced goes to the Recycle Bin first, and comes back if the new one does not
//! arrive.
use super::Engine;
use fx_core::compare::is_part;
use fx_core::ops::{Contents, OpRecord, Replace, Seen, Surplus, SyncPlan};
use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::path::{Path, PathBuf};

/// Only as many files as this are in the Recycle Bin before the new ones are there.
const ROUND_FILES: usize = 200;
const ROUND_BYTES: u64 = 64 << 20;

const EXISTS: &str = "There is already an item with this name in this location.";
const CHANGED: &str = "This item has changed since the folders were compared. It was left alone.";
const NOT_MISSING: &str =
    "This item is not missing in the other folder any more. It was left alone.";
const REFUSED: &str = "The item cannot be moved to the Recycle Bin.";
const NOT_ALL: &str =
    "Not everything could be copied. So nothing superfluous was moved to the Recycle Bin.";

impl Engine {
    pub(super) fn sync(&self, plan: SyncPlan) {
        self.shared.begin_whole(plan.bytes);
        let errors = self.shared.error_count();
        self.sync_files(&plan);
        self.shared.end_whole();
        if plan.recycle.is_empty() || self.shared.cancelled() {
            return;
        }
        if self.shared.error_count() > errors {
            return self.shared.error(&plan.recycle[0].path, NOT_ALL);
        }
        let mut paths = Vec::new();
        for surplus in &plan.recycle {
            if !self.shared.step(&surplus.path) {
                return;
            }
            if !is_missing(&surplus.missing) {
                self.shared.error(&surplus.path, NOT_MISSING);
            } else if !is_as_before(surplus) {
                self.shared.error(&surplus.path, CHANGED);
            } else {
                paths.push(surplus.path.clone());
            }
        }
        if !paths.is_empty() {
            self.recycle_or_report(&paths);
        }
    }

    /// After the first item that the Recycle Bin does not take, Windows leaves out all others without a word.
    fn recycle_or_report(&self, paths: &[PathBuf]) {
        self.recycle(paths);
        if self.shared.cancelled() {
            return;
        }
        let failed = self.shared.failed();
        for path in paths {
            if !failed.contains(path) && facts(path).is_ok() {
                self.shared.error(path, REFUSED);
            }
        }
    }

    fn sync_files(&self, plan: &SyncPlan) {
        for folder in &plan.folders {
            if !self.shared.step(folder) {
                return;
            }
            match facts(folder) {
                Ok(there) if there.is_dir() => {}
                Ok(_) => self.shared.error(folder, EXISTS),
                Err(_) => {
                    if let (Some(parent), Some(name)) = (folder.parent(), folder.file_name()) {
                        self.create(parent, &name.to_string_lossy(), true);
                    }
                }
            }
        }
        for (folder, sources) in &plan.copies {
            self.sync_into(folder, sources);
        }
        if !plan.keep_old {
            self.shared.agree(&plan.replace);
            self.sync_each(plan.replace.iter());
            return;
        }
        let mut rest = &plan.replace[..];
        while !rest.is_empty() && !self.shared.cancelled() {
            let mut bytes = 0;
            let fits = |r: &&Replace| {
                bytes += r.source.size;
                bytes <= ROUND_BYTES
            };
            let count = rest.iter().take(ROUND_FILES).take_while(fits).count();
            let (round, more) = rest.split_at(count.max(1));
            self.replace_round(round);
            rest = more;
        }
    }

    fn sync_into(&self, folder: &Path, sources: &[PathBuf]) {
        if !self.shared.cancelled() && self.shared.checkpoint() {
            self.shared.next_part();
            self.transfer(sources, folder, false, false);
        }
    }

    /// If something is in the way nevertheless, the user is asked.
    fn sync_each<'a>(&self, files: impl Iterator<Item = &'a Replace>) {
        let mut places: Vec<(&Path, Vec<PathBuf>)> = Vec::new();
        let mut known: HashMap<&Path, usize> = HashMap::new();
        for file in files {
            let place = *known.entry(&file.dest_dir).or_insert_with(|| {
                places.push((&file.dest_dir, Vec::new()));
                places.len() - 1
            });
            places[place].1.push(file.source.path.clone());
        }
        for (folder, sources) in places {
            self.sync_into(folder, &sources);
        }
    }

    fn replace_round(&self, round: &[Replace]) {
        // The others are copied as ever, so the user is asked about them.
        let old: Vec<PathBuf> = round
            .iter()
            .filter(|r| is_unchanged(&r.source) && is_unchanged(&r.target))
            .map(|r| r.target.path.clone())
            .collect();
        let as_before: HashSet<&PathBuf> = old.iter().collect();
        let before = self.shared.record_count();
        if !old.is_empty() {
            self.recycle_or_report(&old);
        }
        let records = self.shared.take_records_since(before);
        let recycled: HashSet<PathBuf> = records.iter().filter_map(original).cloned().collect();
        records.into_iter().for_each(|r| self.shared.record(r));
        // What the Recycle Bin has refused stays, which has been reported.
        let refused = |r: &&Replace| {
            let target = &r.target.path;
            as_before.contains(target) && !recycled.contains(target) && facts(target).is_ok()
        };
        self.sync_each(round.iter().filter(|r| !refused(r)));
        // Also after cancelling: a file for which nothing has come must not be missing.
        let has_successor = |old: &Path| {
            let new = round.iter().find(|r| r.target.path == old);
            let new = new.and_then(|r| Some(r.dest_dir.join(r.source.path.file_name()?)));
            [Some(old.to_owned()), new]
                .iter()
                .flatten()
                .any(|p| facts(p).is_ok())
        };
        for record in self.shared.take_records_since(before) {
            if let OpRecord::Recycled { original, physical } = &record
                && !has_successor(original)
                && self.undo_recycling(physical, original)
            {
                continue;
            }
            self.shared.record(record);
        }
    }
}

fn original(record: &OpRecord) -> Option<&PathBuf> {
    match record {
        OpRecord::Recycled { original, .. } => Some(original),
        _ => None,
    }
}

/// FILETIME ticks; 0 = out of range.
pub(super) fn modified(facts: &Metadata) -> u64 {
    #[cfg(windows)]
    return std::os::windows::fs::MetadataExt::last_write_time(facts);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        facts
            .mtime()
            .checked_add(11_644_473_600)
            .and_then(|s| {
                s.checked_mul(10_000_000)?
                    .checked_add(facts.mtime_nsec() / 100)
            })
            .and_then(|t| u64::try_from(t).ok())
            .unwrap_or(0)
    }
}

/// The library would take some names for others, for example those that end with a dot.
fn on_disk(path: &Path) -> PathBuf {
    #[cfg(windows)]
    return crate::util::disk_path(path);
    #[cfg(not(windows))]
    path.to_owned()
}

/// Of the item itself, also if it is a link.
fn facts(path: &Path) -> std::io::Result<Metadata> {
    std::fs::symlink_metadata(on_disk(path))
}

fn is_unchanged(seen: &Seen) -> bool {
    facts(&seen.path)
        .is_ok_and(|now| now.is_file() && (now.len(), modified(&now)) == (seen.size, seen.modified))
}

/// Not if its folder is gone as well, for example with the whole drive.
fn is_missing(path: &Path) -> bool {
    path.parent()
        .is_some_and(|p| std::fs::metadata(on_disk(p)).is_ok_and(|p| p.is_dir()))
        && facts(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn is_as_before(surplus: &Surplus) -> bool {
    facts(&surplus.path).is_ok_and(|now| {
        now.is_dir() == surplus.is_folder
            && contents(on_disk(&surplus.path), &now).is_ok_and(|c| c == Some(surplus.contents))
    })
}

/// `None`: there are links, which were not there when the folders were compared.
fn contents(path: PathBuf, facts: &Metadata) -> std::io::Result<Option<Contents>> {
    let mut all = Contents::default();
    let mut open = Vec::new();
    let mut add = |path: PathBuf, facts: &Metadata, open: &mut Vec<PathBuf>| {
        if facts.is_dir() {
            all.folders += 1;
            open.push(path);
        } else {
            all.files += 1;
            all.bytes += facts.len();
            all.newest = all.newest.max(modified(facts));
        }
        !facts.is_symlink()
    };
    if !add(path, facts, &mut open) {
        return Ok(None);
    }
    while let Some(folder) = open.pop() {
        let entries = std::fs::read_dir(&folder)?.collect::<std::io::Result<Vec<_>>>()?;
        let names: HashSet<_> = entries.iter().map(std::fs::DirEntry::file_name).collect();
        for entry in &entries {
            if is_part(&entry.file_name(), &|n| names.contains(n)) {
                continue;
            }
            if !add(entry.path(), &entry.metadata()?, &mut open) {
                return Ok(None);
            }
        }
    }
    Ok(Some(all))
}
