//! File operations. `transfer` copies and moves, `removing` deletes for good, `trash` asks the system to move something to
//! the Trash, and `exact` renames, restores and undoes. Below them, `disk` has the system calls.
//!
//! The rules behind all of it: nothing is replaced that the user has not agreed to lose, and only as it was when they were
//! asked. An original is deleted only if its copy is complete and certain to be on the disk. In doubt, both stay.
pub(super) mod attributes;
#[path = "../ops/copies.rs"]
mod copies;
mod copying;
mod disk;
mod emptying;
mod exact;
mod guard;
mod names;
mod removing;
mod shared;
#[path = "../ops/sync.rs"]
mod sync;
mod transfer;
mod trash;
mod tree;

#[cfg(test)]
#[path = "../ops/copies_tests.rs"]
mod copies_tests;
#[cfg(test)]
mod emptying_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod safety_tests;
#[cfg(test)]
#[path = "../ops/sync_tests.rs"]
mod sync_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod volume_tests;

pub use crate::types::Trash;
pub use emptying::list_trash;
pub(super) use trash::is_in_trash;

use crossbeam_channel::bounded;
use disk::{Dir, Facts, How, LOCKED, NOT_FOUND, Trouble};
use fx_core::ops::{
    OpControl, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, OpRequest, Wake,
};
use fx_core::rename::validate_name;
use guard::Guard;
use names::{NameSet, free_name, key, temporary};
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSNumber, NSURL, NSURLVolumeAvailableCapacityForImportantUsageKey};
use parking_lot::Mutex;
use shared::Shared;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use transfer::{Mode, Taken};

const INTO_ITSELF: &str = "The destination folder is inside the folder being copied or moved.";
const WHOLE_DRIVE: &str = "A whole drive cannot be deleted or moved.";

/// Whether the drive with this folder becomes slow when several large files are read at the same time. The one in the
/// computer never does; others may be of any kind.
pub fn is_slow_in_parallel(folder: &Path) -> bool {
    folder.starts_with("/Volumes")
}

/// Runs a file operation on its own thread. Name collisions are put to the UI through `OpControl::ask`, all at once and
/// before anything is changed. Supports every request except Compress and Extract (reports an error for those). Batch steps
/// run in order on the same thread and share one handle.
///
/// Symbolic links are never followed: they are copied, moved and deleted as what they are.
pub fn start(request: OpRequest, _: isize, wake: Wake) -> OpHandle {
    start_with(request, wake, Knobs::default())
}

/// For tests: what this computer cannot do otherwise.
#[derive(Clone, Default)]
struct Knobs {
    /// Treat every move as one to another volume.
    other_volume: bool,
    /// Copy byte by byte, also within a volume.
    no_clones: bool,
    /// The volume cannot rename without replacing, nor exchange two names.
    simple_renames: bool,
    #[cfg(test)]
    hook: Option<Hook>,
    /// A place that counts as needed by the system, instead of the real ones. No test may ask for the real ones to be
    /// deleted or moved: should the refusal fail, it would happen.
    #[cfg(test)]
    vital: Option<PathBuf>,
    /// The folder with the Trash that may be emptied. Without it, no test can empty any.
    #[cfg(test)]
    home: Option<PathBuf>,
    /// Stands for the Trash.
    #[cfg(test)]
    bin: Option<PathBuf>,
}

/// Called at the moments below with the name of the item. An error number makes the step fail.
#[cfg(test)]
type Hook = Arc<dyn Fn(Moment, &OsStr) -> Option<i32> + Send + Sync>;

/// Where tests interfere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Moment {
    /// The questions have been answered, and nothing has been done yet.
    Planned,
    Reading,
    /// All of a file has been read, but not yet checked.
    Checking,
    /// Before something finished gets its name.
    Placing,
    /// Between looking at the item that is to be replaced and replacing it.
    Replacing,
    Copied,
    Syncing,
    /// Before the original of something copied goes.
    Removing,
    /// Between looking at an original and deleting it.
    Unlinking,
    Deleting,
    Trashing,
}

fn start_with(request: OpRequest, wake: Wake, knobs: Knobs) -> OpHandle {
    /// Folders can lie deep inside of each other.
    const STACK: usize = 64 << 20;
    let progress = Arc::new(Mutex::new(OpProgress::default()));
    let control = Arc::new(OpControl::default());
    let (tx, outcome) = bounded(1);
    let shared = Shared::new(progress.clone(), control.clone(), wake.clone());
    let handle = OpHandle {
        progress,
        control,
        outcome,
    };
    let failed = tx.clone();
    let started = std::thread::Builder::new()
        .name("fx-op".into())
        .stack_size(STACK)
        .spawn(move || {
            let engine = Engine::new(shared, knobs);
            if catch_unwind(AssertUnwindSafe(|| engine.run(request))).is_err() {
                // What has been recorded so far is reported, but may not be all.
                engine.shared.unrecorded();
                let text = "The operation stopped because of an internal error.";
                engine.shared.error(Path::new(""), text);
            }
            let _ = tx.send(engine.shared.take_outcome());
            wake();
        });
    if started.is_err() {
        let error = OpError {
            path: PathBuf::new(),
            message: "macOS could not start another thread.".into(),
        };
        let _ = failed.send(OpOutcome {
            errors: vec![error],
            ..Default::default()
        });
    }
    handle
}

struct Engine {
    shared: Shared,
    knobs: Knobs,
    guard: OnceCell<Guard>,
}

/// A folder by its path without links. Opened when needed, because there can be more of them than files may be open.
struct Folder {
    real: PathBuf,
    facts: Facts,
    /// This folder and all around it.
    chain: HashSet<(i32, u64)>,
}

impl Folder {
    fn new(path: &Path) -> disk::Result<Self> {
        let real = path.canonicalize()?;
        let facts = Dir::open(&real)?.facts()?;
        Ok(Self {
            facts,
            chain: real.ancestors().filter_map(guard::id).collect(),
            real,
        })
    }
    fn open(&self) -> disk::Result<Dir> {
        let dir = Dir::open(&self.real)?;
        if dir.facts()?.id() != self.facts.id() {
            return Err(disk::CHANGED.into());
        }
        Ok(dir)
    }
}

/// An item of the request.
struct Selected {
    /// As the user knows it.
    path: PathBuf,
    folder: Rc<Folder>,
    name: OsString,
    facts: Facts,
}

impl Selected {
    /// Folders in which volumes appear belong to both.
    fn is_volume(&self) -> bool {
        self.facts.is_dir() && self.facts.device != self.folder.facts.device
    }
}

enum Replaced {
    Done,
    /// The item there is not the one that the user has agreed to lose. Nothing was done.
    Changed,
}

impl Engine {
    fn new(shared: Shared, knobs: Knobs) -> Self {
        Self {
            shared,
            knobs,
            guard: OnceCell::new(),
        }
    }

    #[cfg_attr(not(test), allow(clippy::unused_self))]
    fn moment(&self, _moment: Moment, _name: &OsStr) -> disk::Result<()> {
        #[cfg(test)]
        if let Some(code) = self.knobs.hook.as_ref().and_then(|h| h(_moment, _name)) {
            return Err(Trouble::Os(code));
        }
        Ok(())
    }

    fn run(&self, request: OpRequest) {
        disk::allow_many_files();
        match request {
            OpRequest::Copy {
                sources,
                dest_dir,
                keep_both,
            } => self.transfer(&sources, &dest_dir, keep_both, false),
            OpRequest::Move {
                sources,
                dest_dir,
                keep_both,
            } => self.transfer(&sources, &dest_dir, keep_both, true),
            OpRequest::Delete { paths, permanent } => self.delete(&paths, permanent),
            OpRequest::Rename { renames } => self.rename(&renames),
            OpRequest::CreateFolder { parent, name } => self.create(&parent, &name, true),
            OpRequest::CreateFile { parent, name } => self.create(&parent, &name, false),
            OpRequest::CreateShortcuts { targets, dest_dir } => {
                self.create_shortcuts(&targets, &dest_dir);
            }
            OpRequest::Restore { items } => self.restore(&items),
            OpRequest::MoveExact { pairs } => self.move_exact(&pairs),
            OpRequest::EmptyTrash { items, seen } => emptying::run(self, &items, &seen),
            OpRequest::Sync(plan) => self.sync(*plan),
            OpRequest::RecycleCopies(groups) => self.recycle_copies(&groups),
            // Nobody has said what would be lost.
            OpRequest::EmptyRecycleBin => self.shared.error(
                Path::new(""),
                "Only the Finder can empty the Recycle Bin. Open it there.",
            ),
            OpRequest::Compress { zip, .. } | OpRequest::Extract { zip, .. } => {
                let text = "Archives are not handled by this engine.";
                self.shared.error(&zip, text);
            }
            OpRequest::Batch(steps) => self.run_batch(steps),
        }
    }

    fn guard(&self) -> Guard {
        #[cfg(test)]
        if let Some(vital) = &self.knobs.vital {
            return Guard::of([vital.clone()]);
        }
        Guard::new()
    }

    // ---- What the user has selected ----

    fn look_up(&self, path: &Path, folder: Rc<Folder>) -> disk::Result<Selected> {
        let name = path.file_name().ok_or(NOT_FOUND)?.to_owned();
        let facts = folder.open()?.stat(&name)?;
        Ok(Selected {
            path: path.to_owned(),
            folder,
            name,
            facts,
        })
    }

    fn look_up_one(&self, path: &Path) -> disk::Result<Selected> {
        let parent = path.parent().ok_or(WHOLE_DRIVE)?;
        self.look_up(path, Rc::new(Folder::new(parent)?))
    }

    /// The folder that an item is in. `None`: that is not possible, which has been reported.
    fn open(&self, item: &Selected) -> Option<Dir> {
        item.folder
            .open()
            .map_err(|e| self.shared.error(&item.path, &e.text()))
            .ok()
    }

    /// The items, each of them once. What cannot be found is reported. `whole`: folders are taken with everything in them, so
    /// what lies in another selected one is left out.
    fn select(&self, paths: &[PathBuf], whole: bool, drive: &str) -> Vec<Selected> {
        let mut folders: HashMap<&Path, Rc<Folder>> = HashMap::new();
        let mut items: Vec<Selected> = Vec::new();
        let mut seen = HashSet::new();
        for path in paths {
            let Some(parent) = path.parent() else {
                self.shared.error(path, drive);
                continue;
            };
            let item = match folders.get(parent) {
                Some(folder) => Ok(folder.clone()),
                None => Folder::new(parent).map(|folder| {
                    let folder = Rc::new(folder);
                    folders.insert(parent, folder.clone());
                    folder
                }),
            }
            .and_then(|folder| self.look_up(path, folder));
            match item {
                // Hard links have the same number, but other names.
                Ok(item) => {
                    if seen.insert((item.folder.facts.id(), key(&item.name), item.facts.id())) {
                        items.push(item);
                    }
                }
                Err(e) => self.shared.error(path, &e.text()),
            }
        }
        if whole {
            let selected: HashSet<_> = items
                .iter()
                .filter(|i| i.facts.is_dir())
                .map(|i| i.facts.id())
                .collect();
            items.retain(|i| i.folder.chain.is_disjoint(&selected));
        }
        self.without_parts(&mut items);
        items
    }

    /// Leaves out files that belong to another selected one, see `tree::is_attribute_file`. The system takes them along, and
    /// would delete them there if they had arrived first.
    fn without_parts(&self, items: &mut Vec<Selected>) {
        let parts: HashSet<_> = items
            .iter()
            .filter(|i| tree::is_attribute_name(&i.name))
            .map(|i| {
                let owner = OsStr::from_bytes(&i.name.as_bytes()[2..]).to_owned();
                (i.folder.facts.id(), owner)
            })
            .collect();
        if parts.is_empty() {
            return;
        }
        let owners: HashSet<_> = items
            .iter()
            .map(|i| (i.folder.facts.id(), i.name.clone()))
            .filter(|owner| parts.contains(owner))
            .collect();
        items.retain(|i| {
            let Some(owner) = i.name.as_bytes().strip_prefix(b"._") else {
                return true;
            };
            let owner = (i.folder.facts.id(), OsStr::from_bytes(owner).to_owned());
            let is_part = |dir: Dir| {
                dir.volume().is_ok_and(|v| !v.attributes) && tree::is_attribute_file(&dir, &i.name)
            };
            !(owners.contains(&owner) && i.folder.open().is_ok_and(is_part))
        });
    }

    /// Why an item cannot be taken out of iCloud Drive by changing its name, if so: some of it is not on this computer.
    /// Since macOS 14, the system downloads it by itself.
    fn leaves_cloud(&self, item: &Selected, dest: &Folder) -> Option<Trouble> {
        fn search(engine: &Engine, dir: &Dir, name: &OsStr, facts: &Facts) -> disk::Result<()> {
            if !engine.shared.checkpoint() {
                return Err(Trouble::Cancelled);
            }
            if !facts.is_dir() {
                let missing = tree::is_only_in_cloud(dir, name);
                return if missing {
                    Err(tree::ONLY_IN_CLOUD.into())
                } else {
                    Ok(())
                };
            }
            let inside = dir.known_child(name, facts)?;
            for name in inside.names()? {
                if let Some(facts) = inside.look(&name)? {
                    search(engine, &inside, &name, &facts)?;
                }
            }
            Ok(())
        }
        let is_cloud = |folder: &Folder| {
            let names: Vec<&OsStr> = folder.real.iter().collect();
            names
                .windows(2)
                .any(|w| w[0] == "Library" && w[1] == "Mobile Documents")
        };
        if !is_cloud(&item.folder) || is_cloud(dest) {
            return None;
        }
        let dir = item.folder.open();
        dir.and_then(|dir| search(self, &dir, &item.name, &item.facts))
            .err()
    }

    /// Why an item must stay where it is, whatever happens to it afterwards.
    fn refusal(&self, item: &Selected) -> Option<&'static str> {
        if item.is_volume() {
            return Some(WHOLE_DRIVE);
        }
        self.guard.get_or_init(|| self.guard()).refusal(&item.facts)
    }

    // ---- The steps that nothing may be lost in ----

    /// Gives an item a new name, also in another folder of the volume. Fails if the name is taken.
    fn place(
        &self,
        (from, name): (&Dir, &OsStr),
        (to, new): (&Dir, &OsStr),
        is_dir: bool,
    ) -> disk::Result<()> {
        if !self.knobs.simple_renames && to.volume()?.exclusive_renames {
            match from.rename(name, to, new, How::New) {
                Err(e) if e.is_unsupported() => {}
                result => return result,
            }
        }
        // This volume (exFAT, FAT, some servers) would replace whatever has the name. So it is taken first, which cannot go
        // wrong unnoticed, by something empty that may be replaced.
        from.stat(name)?;
        if is_dir {
            to.make_folder(new, 0o700)?;
        } else {
            drop(to.create(new, 0o600)?);
        }
        let ours = to.stat(new)?;
        // A folder that something has been put into is not replaced by the system.
        let result = if !is_dir && ours.size != 0 {
            Err(Trouble::Exists)
        } else {
            from.rename(name, to, new, How::Over)
        };
        // Not if somebody has used it, or put something else there.
        if result.is_err()
            && to
                .stat(new)
                .is_ok_and(|now| now.is_unchanged(&ours, true) && (is_dir || now.size == 0))
        {
            let _ = to.unlink(new, is_dir);
        }
        result
    }

    /// Puts something finished in the place of `there`, which the user has agreed to lose. At every moment, one of the two
    /// is there under that name.
    fn replace(
        &self,
        (from, name): (&Dir, &OsStr),
        (to, new): (&Dir, &OsStr),
        there: &Facts,
    ) -> disk::Result<Replaced> {
        match to.look(new)? {
            Some(now) if now.is_unchanged(there, true) => {}
            _ => return Ok(Replaced::Changed),
        }
        if there.is_locked() {
            return Err(LOCKED.into());
        }
        self.moment(Moment::Replacing, new)?;
        let swap = || from.rename(name, to, new, How::Swap);
        let swapped = if self.knobs.simple_renames || !to.volume()?.swaps {
            Err(Trouble::Os(libc::ENOTSUP))
        } else {
            swap()
        };
        match swapped {
            Err(e) if e.is_unsupported() => {
                // Without looking at what goes. It was looked at a moment ago.
                return from
                    .rename(name, to, new, How::Over)
                    .map(|()| Replaced::Done);
            }
            Err(e) if e.is_gone() => {
                // One of the two; without ours there is nothing left to do.
                from.stat(name)?;
                return Ok(Replaced::Changed);
            }
            swapped => swapped?,
        }
        // Now it has our name, and nobody else looks for it there.
        let result = match from.look(name) {
            // Gone already, whoever has done that.
            Ok(None) => Ok(Replaced::Done),
            Ok(Some(old)) if old.has_same_content(there, true) => {
                from.unlink(name, false).map(|()| Replaced::Done)
            }
            Ok(Some(_)) => Ok(Replaced::Changed),
            Err(e) => Err(e),
        };
        if matches!(result, Ok(Replaced::Done)) {
            return result;
        }
        match swap() {
            Ok(()) => result,
            Err(e) => {
                self.shared.unrecorded();
                Err(kept_name(name, &e))
            }
        }
    }

    /// Deletes an original for good, if it is exactly what was seen. Returns what is known about the file afterwards, in case
    /// it has other names: their time of change is a new one now.
    fn remove_exactly(
        &self,
        dir: &Dir,
        name: &OsStr,
        seen: &Facts,
        lasting: bool,
    ) -> disk::Result<Option<Facts>> {
        let Some(now) = dir.look(name)? else {
            return Ok(None);
        };
        if !now.is_unchanged(seen, lasting) {
            return Err(disk::CHANGED.into());
        }
        self.moment(Moment::Unlinking, name)?;
        // Under another name, nobody can exchange it between the last look and the end.
        let aside = temporary("remove");
        dir.rename(name, dir, &aside, How::Over)?;
        let is_seen = dir
            .stat(&aside)
            .is_ok_and(|now| now.has_same_content(seen, lasting));
        let file = (seen.links > 1).then(|| dir.item(&aside).ok()).flatten();
        let result = if is_seen {
            dir.unlink(&aside, false)
        } else {
            Err(disk::CHANGED.into())
        };
        if result.is_err()
            && let Err(e) = self.place((dir, &aside), (dir, name), false)
        {
            self.shared.unrecorded();
            return Err(kept_name(&aside, &e));
        }
        result.map(|()| file.and_then(|file| disk::facts(&file).ok()))
    }

    // ---- Requests ----

    fn destination(&self, path: &Path) -> Option<Folder> {
        Folder::new(path)
            .map_err(|e| {
                let missing = e.is_gone() || e == Trouble::Os(libc::ENOTDIR);
                let text = if missing {
                    "The destination folder could not be found.".to_owned()
                } else {
                    e.text()
                };
                self.shared.error(path, &text);
            })
            .ok()
    }

    fn transfer(&self, sources: &[PathBuf], dest_dir: &Path, keep_both: bool, moving: bool) {
        let Some(dest) = self.destination(dest_dir) else {
            return;
        };
        let drive = "A whole drive cannot be copied or moved. Select its contents instead.";
        let (mut beside, mut other) = (Vec::new(), Vec::new());
        for item in self.select(sources, moving, drive) {
            let is_dest = item.folder.facts.id() == dest.facts.id();
            let refusal = if item.facts.is_dir() && dest.chain.contains(&item.facts.id()) {
                Some(INTO_ITSELF.into())
            } else if moving && is_dest {
                Some("The item is already in this folder.".into())
            } else if moving {
                let refusal = self.refusal(&item).map(Trouble::from);
                refusal.or_else(|| self.leaves_cloud(&item, &dest))
            } else {
                None
            };
            if let Some(refusal) = refusal {
                if refusal == Trouble::Cancelled {
                    return;
                }
                self.shared.error(&item.path, &refusal.text());
            } else if is_dest {
                beside.push((item, None));
            } else {
                other.push(item);
            }
        }
        let dest = (&dest, dest_dir);
        if !beside.is_empty() {
            transfer::run(self, beside, dest, Taken::Copy, Mode::Copy);
        }
        let taken = match (keep_both, moving) {
            (false, _) => Taken::Ask,
            (true, true) => Taken::Number,
            (true, false) => Taken::Copy,
        };
        // Items of the same name from different folders come one after the other, so that the later ones find the earlier
        // ones in place and the user can be asked.
        type Round = (NameSet, Vec<(Selected, Option<OsString>)>);
        let mut rounds: Vec<Round> = Vec::new();
        for item in other {
            let free = rounds
                .iter()
                .position(|(names, _)| keep_both || !names.contains(&item.name));
            let round = free.unwrap_or_else(|| {
                rounds.push(Default::default());
                rounds.len() - 1
            });
            rounds[round].0.insert(&item.name);
            rounds[round].1.push((item, None));
        }
        for (_, items) in rounds {
            let (near, far): (Vec<_>, Vec<_>) = items
                .into_iter()
                .partition(|(item, _)| moving && self.is_near(item, dest.0));
            let far_mode = if moving { Mode::Far } else { Mode::Copy };
            for (items, mode) in [(near, Mode::Near), (far, far_mode)] {
                if !items.is_empty() && !self.shared.cancelled() {
                    transfer::run(self, items, dest, taken, mode);
                }
            }
        }
    }

    /// Whether an item can be moved into this folder just by changing its name.
    fn is_near(&self, item: &Selected, dest: &Folder) -> bool {
        !self.knobs.other_volume && item.facts.device == dest.facts.device
    }

    /// What cannot go to the Trash stays: the system deletes nothing for good.
    fn recycle(&self, paths: &[PathBuf]) {
        self.delete(paths, false);
    }

    fn delete(&self, paths: &[PathBuf], permanent: bool) {
        #[cfg(test)]
        if let Some(bin) = self.knobs.bin.as_ref().filter(|_| !permanent) {
            // Each of the two has other things happen to its items.
            return if self.shared.expected.is_set() {
                copies_tests::recycle(&self.shared, paths, bin)
            } else {
                sync_tests::recycle(&self.shared, paths, bin)
            };
        }
        let mut items = self.select(paths, true, WHOLE_DRIVE);
        items.retain(|item| match self.refusal(item) {
            Some(refusal) => {
                self.shared.error(&item.path, refusal);
                false
            }
            None => true,
        });
        if permanent {
            removing::run(self, items, None);
        } else {
            trash::run(self, items);
        }
    }

    /// "name (2)" if the name is taken; an existing item is never touched.
    fn create(&self, parent: &Path, name: &str, is_dir: bool) {
        let path = parent.join(name);
        if let Err(e) = validate_name(name) {
            return self.shared.error(&path, &format!("{e}."));
        }
        let make = |dir: &Dir, name: &OsStr| {
            if is_dir {
                // Less what the user does not want others to do in general.
                dir.make_folder(name, 0o777)
            } else {
                dir.create(name, 0o666).map(drop)
            }
        };
        match self.make_new(parent, name.as_ref(), is_dir, make) {
            Ok(path) => self.shared.record(OpRecord::Created { path }),
            Err(e) => self.shared.error(&path, &e.text()),
        }
    }

    /// Under the first free name.
    fn make_new(
        &self,
        parent: &Path,
        wanted: &OsStr,
        is_dir: bool,
        make: impl Fn(&Dir, &OsStr) -> disk::Result<()>,
    ) -> disk::Result<PathBuf> {
        let dir = Dir::open(parent).map_err(|e| match e {
            Trouble::Os(libc::ENOENT | libc::ENOTDIR) => "The folder could not be found.".into(),
            e => e,
        })?;
        let mut name = wanted.to_owned();
        for _ in 0..100 {
            match make(&dir, &name) {
                Err(Trouble::Exists) => name = free_name(wanted, is_dir, &|n| dir.is_taken(n)),
                result => return result.map(|()| parent.join(name)),
            }
        }
        Err(Trouble::Exists)
    }

    /// Symbolic links: every program follows them, unlike the aliases of the Finder, which are files with a description that
    /// only the Finder and the open dialogs understand.
    fn create_shortcuts(&self, targets: &[PathBuf], dest_dir: &Path) {
        if self.destination(dest_dir).is_none() {
            return;
        }
        for target in targets {
            if !self.shared.step(target) {
                return;
            }
            let made = self.look_up_one(target).and_then(|item| {
                let is_dir = item.facts.is_dir();
                let name = names::shortcut_name(&item.name, is_dir);
                self.make_new(dest_dir, &name, is_dir, |dir, name| {
                    dir.make_link(name, target.as_os_str())
                })
            });
            match made {
                Ok(path) => self.shared.record(OpRecord::Created { path }),
                Err(e) => self.shared.error(target, &e.text()),
            }
        }
    }
}

fn kept_name(name: &OsStr, error: &Trouble) -> Trouble {
    let (name, error) = (name.to_string_lossy(), error.text());
    Trouble::Text(format!(
        "The item had to keep the temporary name \u{201c}{name}\u{201d}: {error}"
    ))
}

/// Free space including what macOS would make room for by deleting copies of things that it can get again. 0 = unknown.
fn room_for_the_user(folder: &Path) -> u64 {
    autoreleasepool(|_| {
        let url = NSURL::from_directory_path(folder)?;
        let mut value = None;
        // SAFETY: the value of this key is a number, which is checked below.
        unsafe {
            url.getResourceValue_forKey_error(
                &mut value,
                NSURLVolumeAvailableCapacityForImportantUsageKey,
            )
        }
        .ok()?;
        let number = value?.downcast::<NSNumber>().ok()?;
        u64::try_from(number.longLongValue()).ok()
    })
    .unwrap_or(0)
}
