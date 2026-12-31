//! Carries out what the comparison of two folders has led to, by means of what the engines of Windows and macOS (this file
//! belongs to both) do anyway. A file that is replaced goes to the Recycle Bin first, and comes back if the new one does not
//! arrive.
use super::Engine;
use fx_core::compare::{is_mark, is_part};
use fx_core::location::identity;
use fx_core::ops::{Contents, OpRecord, OpRequest, Replace, Seen, Surplus, SyncPlan};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{File, Metadata};
use std::io::ErrorKind::NotFound;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Only as many files as this are in the Recycle Bin before the new ones are there.
pub(super) const ROUND_FILES: usize = 200;
const ROUND_BYTES: u64 = 64 << 20;

const EXISTS: &str = "There is already an item with this name in this location.";
pub(super) const CHANGED: &str =
    "This item has changed since the folders were compared. It was left alone.";
const NOT_MISSING: &str =
    "This item is not missing in the other folder any more. It was left alone.";
const REFUSED: &str = "The item cannot be moved to the Recycle Bin.";
const GONE: &str = "The old item is gone, but it has not arrived in the Recycle Bin.";
const NOT_BACK: &str = "The old item could not be put back. It is in the Recycle Bin.";
const NOT_IN_BIN: &str =
    "The old version is not in the Recycle Bin any more. So the new one was left where it is.";
const NOTHING_MORE: &str = "The old version is not in the Recycle Bin any more. So the new one was left where it is, and nothing more was undone.";
const OVERLAP: &str = "One of these folders is inside the other one. So nothing was changed.";
const NOT_APART: &str = "It is not certain that one of these folders is not inside the other one. So nothing was moved to the Recycle Bin.";
const NOT_WRITABLE: &str = "Nothing can be created in this folder. So nothing was changed.";
const NO_SPACE: &str = "There is not enough free space for all files. So nothing was changed.";
const NOT_ALL: &str =
    "Not everything could be copied. So nothing superfluous was moved to the Recycle Bin.";

/// Of a path. The same one may be spelled in several ways.
type Key = Vec<Vec<u8>>;

/// A version of a file that is to come back when something is undone, and in which step.
#[derive(Clone)]
struct Old {
    step: usize,
    physical: PathBuf,
    original: PathBuf,
}

/// The place of a file whose new version is in the Recycle Bin, and the old one maybe still as well.
struct Gap {
    old: Old,
    /// Where it is in the Recycle Bin, and where it was.
    new: (PathBuf, PathBuf),
}

impl Engine {
    pub(super) fn sync(&self, mut plan: SyncPlan) {
        let Some(ours) = Mark::in_folder(&plan.target) else {
            return self.shared.error(&plan.target, NOT_WRITABLE);
        };
        let theirs = Mark::in_folder(&plan.source);
        if overlap(&plan, &ours, theirs.as_ref()) {
            return self.shared.error(&plan.target, OVERLAP);
        }
        if free_space(&plan).is_some_and(|free| needed(&plan) > free) {
            return self.shared.error(&plan.target, NO_SPACE);
        }
        let errors = self.shared.error_count();
        let is_marked = theirs.is_some();
        // No longer than necessary.
        let theirs = theirs.filter(|_| !plan.recycle.is_empty());
        if !is_marked || is_remote(&plan.target) {
            // What is above the target does not tell, because nothing could be created in the source, or because a share does
            // not show what is above it. Then what is copied has to.
            for (_, sources) in &mut plan.copies {
                sources.retain(|path| {
                    let is_fine = self.shared.step(path) && !may_contain(path, &ours);
                    if self.shared.cancelled() {
                        return false;
                    }
                    if !is_fine {
                        self.shared.error(path, CHANGED);
                    }
                    is_fine
                });
            }
        }
        self.shared.begin_whole(plan.bytes);
        self.sync_files(&plan);
        self.shared.end_whole();
        if plan.recycle.is_empty() || self.shared.cancelled() {
            return;
        }
        if self.shared.error_count() > errors {
            return self.shared.error(&plan.recycle[0].path, NOT_ALL);
        }
        // Identities say nothing about folders of other computers, and nor does a folder in which nothing can be created.
        if !is_marked && is_remote(&plan.source) {
            return self.shared.error(&plan.target, NOT_APART);
        }
        let mut paths = Vec::new();
        for surplus in &plan.recycle {
            if !self.shared.step(&surplus.path) {
                return;
            }
            if !is_missing(&surplus.missing) {
                self.shared.error(&surplus.path, NOT_MISSING);
            } else if !is_as_before(surplus, theirs.as_ref()) {
                self.shared.error(&surplus.path, CHANGED);
            } else {
                paths.push(surplus.path.clone());
            }
        }
        if !paths.is_empty() {
            self.recycle_or_report(&paths);
        }
    }

    /// Returns false if something has disappeared without arriving in the Recycle Bin.
    fn recycle_or_report(&self, paths: &[PathBuf]) -> bool {
        let before = self.shared.record_count();
        self.recycle(paths);
        let records = self.shared.take_records_since(before);
        let recycled: HashSet<PathBuf> = records.iter().filter_map(original).cloned().collect();
        records.into_iter().for_each(|r| self.shared.record(r));
        let failed = self.shared.failed();
        // Windows may call the folder something else.
        let real = |path: &Path| {
            let folder = std::fs::canonicalize(on_disk(path.parent()?)).ok()?;
            Some(folder.join(path.file_name()?))
        };
        let mut others: Option<HashSet<PathBuf>> = None;
        let mut fine = true;
        for path in paths.iter().filter(|p| !recycled.contains(*p)) {
            if facts(path).is_ok() {
                // After the first item that the Recycle Bin does not take, Windows leaves out all others without a word.
                if !failed.contains(path) && !self.shared.cancelled() {
                    self.shared.error(path, REFUSED);
                }
                continue;
            }
            // It may also have been in a folder that is there now.
            if path.ancestors().skip(1).any(|a| recycled.contains(a)) {
                continue;
            }
            let others =
                others.get_or_insert_with(|| recycled.iter().filter_map(|p| real(p)).collect());
            let is_there = |p: &Path| real(p).is_some_and(|p| others.contains(&p));
            if !path.ancestors().any(is_there) {
                self.shared.error(path, GONE);
                fine = false;
            }
        }
        fine
    }

    /// Several steps, mostly those that undo something. A file does not go to the Recycle Bin if the one it has replaced cannot
    /// come back. Windows drops the oldest items when the Recycle Bin is full, so that can also happen in between.
    pub(super) fn run_batch(&self, steps: Vec<OpRequest>) {
        let mut gaps = Vec::new();
        self.run_each(self.with_successors_kept(steps), &mut gaps);
        self.fill(&mut gaps, usize::MAX);
    }

    fn run_each(&self, steps: Vec<OpRequest>, gaps: &mut Vec<Gap>) {
        let mut old: HashMap<Key, Vec<Old>> = HashMap::new();
        for (step, request) in steps.iter().enumerate() {
            if let OpRequest::Restore { items } = request {
                for (physical, original) in items {
                    old.entry(identity(original)).or_default().push(Old {
                        step,
                        physical: physical.clone(),
                        original: original.clone(),
                    });
                }
            }
        }
        // Whose old versions stay in the Recycle Bin.
        let mut kept: HashSet<Key> = HashSet::new();
        let mut stop = false;
        for (n, step) in steps.into_iter().enumerate() {
            if self.shared.cancelled() {
                return;
            }
            match step {
                OpRequest::Delete { paths, permanent } => {
                    if stop {
                        return;
                    }
                    let old = |new: &Path| old.get(&identity(new))?.iter().find(|o| o.step > n);
                    let paired: Vec<(&PathBuf, &Old)> =
                        paths.iter().filter_map(|p| Some((p, old(p)?))).collect();
                    let lost = paired.iter().filter(|(_, old)| is_gone(&old.physical));
                    for (path, _) in lost {
                        self.shared.error(path, NOTHING_MORE);
                        stop = true;
                    }
                    if stop {
                        return;
                    }
                    if permanent || paired.is_empty() {
                        self.run(OpRequest::Delete { paths, permanent });
                        continue;
                    }
                    let before = self.shared.record_count();
                    stop = !self.recycle_or_report(&paths);
                    let refused = paired.iter().filter(|(path, _)| facts(path).is_ok());
                    kept.extend(refused.map(|(path, _)| identity(path)));
                    for record in self.shared.take_records_since(before) {
                        if let OpRecord::Recycled { original, physical } = &record
                            && let Some(old) = old(original)
                        {
                            if is_gone(&old.physical) {
                                stop = true;
                                kept.insert(identity(original));
                                if self.return_from_bin(physical, original) {
                                    self.shared.error(original, NOTHING_MORE);
                                    continue;
                                }
                            } else {
                                gaps.push(Gap {
                                    old: old.clone(),
                                    new: (physical.clone(), original.clone()),
                                });
                            }
                        }
                        self.shared.record(record);
                    }
                }
                OpRequest::Restore { mut items } => {
                    items.retain(|(_, original)| !kept.contains(&identity(original)));
                    self.run(OpRequest::Restore { items });
                    self.fill(gaps, n);
                }
                other => self.run(other),
            }
        }
    }

    /// Also after cancelling, or if a single item could not be restored: where a file was, there has to be the old version or
    /// the new one. Up to this step.
    fn fill(&self, gaps: &mut Vec<Gap>, step: usize) {
        let mut returned: HashSet<PathBuf> = HashSet::new();
        gaps.retain(|Gap { old, new }| {
            if old.step > step {
                return true;
            }
            if !is_gone(&old.original) {
                return false;
            }
            // What has just failed would only fail again.
            let has_failed = self.shared.failed().contains(&old.original);
            if !has_failed
                && !is_gone(&old.physical)
                && self.return_from_bin(&old.physical, &old.original)
            {
                self.shared.record(OpRecord::Restored {
                    physical: old.physical.clone(),
                    to: old.original.clone(),
                });
            } else if self.return_from_bin(&new.0, &new.1) {
                returned.insert(new.0.clone());
            }
            false
        });
        if returned.is_empty() {
            return;
        }
        for record in self.shared.take_records_since(0) {
            if !matches!(&record, OpRecord::Recycled { physical, .. } if returned.contains(physical))
            {
                self.shared.record(record);
            }
        }
    }

    /// Without what is lost already when it begins.
    fn with_successors_kept(&self, mut steps: Vec<OpRequest>) -> Vec<OpRequest> {
        let mut successors: HashSet<Key> = HashSet::new();
        for step in &steps {
            if let OpRequest::Delete { paths, .. } = step {
                successors.extend(paths.iter().map(|p| identity(p)));
            }
        }
        let mut lost: HashSet<Key> = HashSet::new();
        for step in &mut steps {
            if let OpRequest::Restore { items } = step {
                items.retain(|(physical, original)| {
                    let key = identity(original);
                    let is_lost = successors.contains(&key) && is_gone(physical);
                    if is_lost {
                        self.shared.error(original, NOT_IN_BIN);
                        lost.insert(key);
                    }
                    !is_lost
                });
            }
        }
        if lost.is_empty() {
            return steps;
        }
        for step in &mut steps {
            if let OpRequest::Delete { paths, .. } = step {
                paths.retain(|p| !lost.contains(&identity(p)));
            }
        }
        steps.retain(|step| match step {
            OpRequest::Delete { paths, .. } => !paths.is_empty(),
            OpRequest::Restore { items } => !items.is_empty(),
            _ => true,
        });
        steps
    }

    /// Failures are reported.
    fn return_from_bin(&self, physical: &Path, original: &Path) -> bool {
        let is_back = self.undo_recycling(physical, original);
        if !is_back && facts(original).is_err() && !self.shared.failed().contains(original) {
            self.shared.error(original, NOT_BACK);
        }
        is_back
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
            let files = self.unchanged(&plan.replace);
            self.shared.agree(&files);
            self.sync_each(files.iter());
            return;
        }
        let mut rest = &plan.replace[..];
        while !rest.is_empty() && !self.shared.cancelled() {
            let mut bytes = 0;
            let fits = |r: &&Replace| {
                // Also of the old one, so that the Recycle Bin does not drop it before the new one is there.
                bytes += r.source.size.max(r.target.size);
                bytes <= ROUND_BYTES
            };
            let count = rest.iter().take(ROUND_FILES).take_while(fits).count();
            let (round, more) = rest.split_at(count.max(1));
            if !self.replace_round(round) {
                return;
            }
            rest = more;
        }
    }

    /// The others are reported.
    fn unchanged(&self, files: &[Replace]) -> Vec<Replace> {
        let is_fine = |r: &&Replace| {
            let changed = [&r.target, &r.source]
                .into_iter()
                .find(|s| !is_unchanged(s));
            if let Some(changed) = changed {
                self.shared.error(&changed.path, CHANGED);
            }
            changed.is_none()
        };
        files.iter().filter(is_fine).cloned().collect()
    }

    fn sync_into(&self, folder: &Path, sources: &[PathBuf]) {
        if !self.shared.cancelled() && self.shared.checkpoint() {
            self.shared.next_part();
            self.transfer(sources, folder, false, false);
        }
    }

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

    /// The new files only come when the old ones are out of the way. The other way round, under temporary names, they would
    /// have the rights and records of those. Should the computer stop in between, the old ones are in the Recycle Bin.
    /// Returns whether to go on with others.
    fn replace_round(&self, round: &[Replace]) -> bool {
        let round = self.unchanged(round);
        let old: Vec<PathBuf> = round.iter().map(|r| r.target.path.clone()).collect();
        let before = self.shared.record_count();
        let fine = old.is_empty() || self.recycle_or_report(&old);
        // What the Recycle Bin has refused stays, which has been reported.
        self.sync_each(round.iter().filter(|r| facts(&r.target.path).is_err()));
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
                && self.return_from_bin(physical, original)
            {
                continue;
            }
            self.shared.record(record);
        }
        fine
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

/// Certainly not there any more.
fn is_gone(path: &Path) -> bool {
    facts(path).is_err_and(|e| e.kind() == NotFound)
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
        && is_gone(path)
}

/// Also not if it contains the folder that is copied from.
pub(super) fn is_as_before(surplus: &Surplus, theirs: Option<&Mark>) -> bool {
    facts(&surplus.path).is_ok_and(|now| {
        now.is_dir() == surplus.is_folder
            && contents(on_disk(&surplus.path), &now, theirs)
                .is_ok_and(|c| c == Some(surplus.contents))
    })
}

/// A file with a name that nobody else has, for as long as this exists. Wherever it can be seen, it is the same folder, also
/// if the paths and the identities do not say so.
pub(super) struct Mark {
    name: OsString,
    path: PathBuf,
    /// Windows removes the file when this is closed, also if the program ends in between.
    file: Option<File>,
}

impl Mark {
    pub(super) fn in_folder(folder: &Path) -> Option<Self> {
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(windows)]
        let name = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{
                DELETE, FILE_ATTRIBUTE_HIDDEN, FILE_FLAG_DELETE_ON_CLOSE, FILE_GENERIC_WRITE,
            };
            options
                .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
                .attributes(FILE_ATTRIBUTE_HIDDEN.0)
                .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0);
            OsString::from(super::held::temporary_name())
        };
        #[cfg(not(windows))]
        let name = {
            let mut name = OsString::from(".");
            name.push(super::names::temporary("compare"));
            name
        };
        let path = on_disk(&folder.join(&name));
        let file = Some(options.open(&path).ok()?);
        Some(Self { name, path, file })
    }
    fn is_in(&self, folder: &Path) -> bool {
        facts(&folder.join(&self.name)).is_ok()
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        self.file = None;
        // Some drives do not remove it by themselves, and a virus scanner may be in the way for a moment.
        for _ in 0..5 {
            match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != NotFound => std::thread::sleep(Duration::from_millis(20)),
                _ => return,
            }
        }
    }
}

/// Whether one of the two folders is the other one, or inside it, as far as that can be seen from the way to them and from
/// the folders in which something is to be done.
fn overlap(plan: &SyncPlan, ours: &Mark, theirs: Option<&Mark>) -> bool {
    // Without the links on the way.
    let real = |folder: &Path| std::fs::canonicalize(on_disk(folder)).unwrap_or_default();
    let source = real(&plan.source);
    let mut above = plan.source.ancestors().chain(source.ancestors());
    if above.any(|folder| ours.is_in(folder)) {
        return true;
    }
    let Some(theirs) = theirs else { return false };
    let target = real(&plan.target);
    let copies = plan.copies.iter().map(|c| c.0.as_path());
    let replaced = plan.replace.iter().map(|r| r.dest_dir.as_path());
    let recycled = plan.recycle.iter().map(|s| s.path.as_path());
    let mut seen: HashSet<&Path> = HashSet::new();
    let folders = plan.folders.iter().map(PathBuf::as_path);
    [plan.target.as_path(), &target]
        .into_iter()
        .chain(copies)
        .chain(replaced)
        .chain(recycled)
        .chain(folders)
        .any(|path| {
            path.ancestors()
                .take_while(|folder| seen.insert(folder))
                .any(|folder| theirs.is_in(folder))
        })
}

/// Whether the mark may be somewhere in this folder. Also if there are links, which were not there before.
fn may_contain(folder: &Path, mark: &Mark) -> bool {
    facts(folder).is_ok_and(|now| {
        now.is_dir() && !matches!(contents(on_disk(folder), &now, Some(mark)), Ok(Some(_)))
    })
}

/// Free space for everything that is copied.
fn needed(plan: &SyncPlan) -> u64 {
    let replaced = plan.replace.iter().filter(|_| !plan.keep_old);
    replaced.fold(plan.bytes, |bytes, r| {
        bytes.saturating_sub(r.source.size.min(r.target.size))
    })
}

/// `None`: not known, or none is needed.
#[cfg(windows)]
fn free_space(plan: &SyncPlan) -> Option<u64> {
    Some(super::disk::Volume::of(&plan.target).free)
}

#[cfg(not(windows))]
fn free_space(plan: &SyncPlan) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let volume = super::disk::Dir::open(&plan.target).ok()?.volume().ok()?;
    let device = |folder: &Path| std::fs::metadata(folder).ok().map(|f| f.dev());
    // Copies within an APFS volume take no space.
    if volume.file_system == "apfs" && device(&plan.source) == device(&plan.target) {
        return None;
    }
    // macOS makes room by deleting what it can get again.
    Some(volume.free.max(super::room_for_the_user(&plan.target)))
}

fn is_remote(folder: &Path) -> bool {
    #[cfg(windows)]
    return super::disk::is_remote(folder);
    #[cfg(not(windows))]
    super::disk::Dir::open(folder)
        .and_then(|dir| dir.volume())
        .is_ok_and(|volume| !volume.local)
}

/// `None`: there are links, which were not there when the folders were compared, or the mark is there.
fn contents(
    path: PathBuf,
    facts: &Metadata,
    mark: Option<&Mark>,
) -> std::io::Result<Option<Contents>> {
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
        if mark.is_some_and(|m| names.contains(&m.name)) {
            return Ok(None);
        }
        for entry in &entries {
            if is_part(&entry.file_name(), &|n| names.contains(n)) {
                continue;
            }
            let facts = entry.metadata()?;
            if facts.is_file() && is_mark(&entry.file_name(), facts.len()) {
                continue;
            }
            if !add(entry.path(), &facts, &mut open) {
                return Ok(None);
            }
        }
    }
    Ok(Some(all))
}
