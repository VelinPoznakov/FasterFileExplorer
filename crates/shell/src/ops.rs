//! File operations. The work is done by our own engine: `copying` (also moves to other volumes), `moving` (within a
//! volume), `removing` (permanent deletion) and `exact` (rename, restore, undo). Windows' engine (IFileOperation) is only
//! asked for what belongs to it: the Recycle Bin, registered folders such as Documents, and items that need
//! administrator rights.
#[cfg(test)]
mod change_tests;
#[cfg(test)]
mod check_tests;
mod clock;
mod copies;
#[cfg(test)]
mod copies_tests;
mod copying;
mod crew;
mod disk;
mod exact;
#[cfg(test)]
mod fidelity;
mod guard;
mod held;
mod large;
#[cfg(test)]
mod model_tests;
mod moving;
mod names;
mod removing;
#[cfg(test)]
mod safety_tests;
mod same;
mod sink;
#[cfg(test)]
mod speed_tests;
mod sync;
#[cfg(test)]
mod sync_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transfer_tests;

pub use crate::types::Trash;

use crate::places::{attributes, info_file, recycle_bin_info};
use crate::util::{
    Apartment, Items, Pidl, disk_path, hwnd, literal, message, plain, pump_pending, shell_path,
};
use copying::{Copying, Item, Taken};
use crossbeam_channel::bounded;
use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use fx_core::i18n::trf;
use fx_core::ops::{
    OpControl, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, OpRequest, Wake,
};
use fx_core::rename::validate_name;
use guard::Guard;
use moving::Moving;
use names::{NameSet, key};
use parking_lot::Mutex;
use sink::{Job, Shared, engine_message, is_cancel};
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile,
};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FOFX_SHOWELEVATIONPROMPT, FileOperation, IFileOperation,
    IFileOperationProgressSink, IShellItem, IShellLinkW, SHCNE_UPDATEDIR, SHCNF_PATHW,
    SHChangeNotify, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHEmptyRecycleBinW, ShellLink,
};
use windows::core::{HSTRING, Interface, PCWSTR};

const NOT_FOUND: &str = "This item could not be found. It may have been moved, renamed or deleted.";
const EXISTS: &str = "There is already an item with this name in this location.";
const INTO_ITSELF: &str = "The destination folder is inside the folder being copied or moved.";

/// Only macOS needs it: Windows tells what is in the Recycle Bin (`places::recycle_bin_info`) and empties it.
pub fn list_trash(_: &fx_core::CancelToken) -> Result<Trash, String> {
    Err("Only macOS has a Trash.".into())
}

/// Whether the drive with this folder becomes slow when several large files are read at the same time.
pub fn is_slow_in_parallel(folder: &Path) -> bool {
    disk::one_by_one(folder)
}

/// Run a file operation on its own thread. Name collisions are put to the UI through `OpControl::ask`, all at once and
/// before anything is changed; `hwnd` is only the owner of the few dialogs Windows itself may show (administrator
/// rights, items that do not fit into the Recycle Bin). Supports every request except Compress / Extract (reports an
/// error for those). Batch steps run in order on the same thread and share one handle.
///
/// Links (junctions, symbolic links) are never followed when moving or deleting. When copying they behave as in
/// Explorer: a file link yields a copy of the file, a folder link an empty folder.
pub fn start(req: OpRequest, hwnd: isize, wake: Wake) -> OpHandle {
    start_engine(req, hwnd, wake, false)
}

static CHECK: AtomicBool = AtomicBool::new(false);

/// Whether operations started from now on read every copy of a file back from its drive and compare it with the original.
/// Not those that Windows itself has to do because they need administrator rights.
pub fn check_copies(on: bool) {
    CHECK.store(on, Ordering::Relaxed);
}

/// `other_volume`: treat every move as one to another volume (for tests).
fn start_engine(req: OpRequest, hwnd: isize, wake: Wake, other_volume: bool) -> OpHandle {
    let progress = Arc::new(Mutex::new(OpProgress::default()));
    let control = Arc::new(OpControl::default());
    let (tx, outcome) = bounded(1);
    let shared = Arc::new(Shared::new(progress.clone(), control.clone(), wake.clone()));
    let handle = OpHandle {
        progress,
        control,
        outcome,
    };

    let failed = tx.clone();
    let started = std::thread::Builder::new()
        .name("fx-op".into())
        .spawn(move || {
            let _ = tx.send(outcome_of(&shared, || {
                let mut engine = Engine::new(shared.clone(), hwnd, other_volume);
                engine.check = CHECK.load(Ordering::Relaxed);
                engine.run(req);
            }));
            wake();
        });
    if started.is_err() {
        let error = OpError {
            path: PathBuf::new(),
            message: "Windows could not start another thread.".into(),
        };
        let _ = failed.send(OpOutcome {
            errors: vec![error],
            ..Default::default()
        });
    }
    handle
}

/// What `work` has achieved, also if it panics.
fn outcome_of(shared: &Shared, work: impl FnOnce()) -> OpOutcome {
    if catch_unwind(AssertUnwindSafe(work)).is_err() {
        // What has been recorded so far is reported, but may not be all.
        shared.unrecorded();
        shared.error(
            Path::new(""),
            "The operation stopped because of an internal error.",
        );
    }
    shared.take_outcome()
}

struct Engine {
    shared: Arc<Shared>,
    hwnd: isize,
    other_volume: bool,
    /// Treat the destination as a file system without named streams (for tests).
    no_streams: bool,
    /// Treat the destination as a file system of which nobody knows in which order it writes (for tests).
    no_order: bool,
    /// Compare every copy with its original.
    check: bool,
    guard: OnceCell<Guard>,
    items: RefCell<Items>,
    /// Stands for the Recycle Bin (for tests).
    #[cfg(test)]
    bin: Option<PathBuf>,
    /// Only entered when Windows' engine is needed. Last, because COM objects must be gone before it is left.
    com: OnceCell<Apartment>,
}

/// A folder by its path without links, and as the user knows it.
struct Shown {
    real: PathBuf,
    given: PathBuf,
}

impl Shown {
    /// `path`, which is in the folder, as the user knows it.
    fn path(&self, path: &Path) -> PathBuf {
        path.strip_prefix(&self.real)
            .map_or_else(|_| plain(path), |rest| self.given.join(rest))
    }
}

/// What Windows' engine is to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Copy,
    Move,
    Delete,
}

/// An item that is left to Windows' engine.
#[derive(Debug)]
struct Leftover {
    source: PathBuf,
    /// Where it goes, and its name there.
    folder: PathBuf,
    name: OsString,
    /// One of the items of the request, so that success is worth a record. For others the outcome says that not
    /// everything can be undone.
    selected: bool,
}

impl Engine {
    fn new(shared: Arc<Shared>, hwnd: isize, other_volume: bool) -> Self {
        Self {
            shared,
            hwnd,
            other_volume,
            no_streams: false,
            no_order: false,
            check: false,
            #[cfg(test)]
            bin: None,
            guard: OnceCell::new(),
            items: RefCell::default(),
            com: OnceCell::new(),
        }
    }

    fn run(&self, req: OpRequest) {
        match req {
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
                self.create_shortcuts(&targets, &dest_dir)
            }
            OpRequest::Restore { items } => self.restore(&items),
            OpRequest::MoveExact { pairs } => self.move_exact(&pairs),
            OpRequest::EmptyRecycleBin => self.empty_recycle_bin(),
            OpRequest::EmptyTrash { .. } => {
                self.shared.error(Path::new(""), "Only macOS has a Trash.");
            }
            OpRequest::Sync(plan) => self.sync(*plan),
            OpRequest::RecycleCopies(groups) => self.recycle_copies(&groups),
            OpRequest::Compress { zip, .. } | OpRequest::Extract { zip, .. } => {
                self.shared
                    .error(&zip, "Archives are not handled by this engine.");
            }
            OpRequest::Batch(steps) => self.run_batch(steps),
        }
    }

    fn guard(&self) -> &Guard {
        self.guard.get_or_init(Guard::new)
    }

    /// One pass of Windows' copy engine. `queue` adds the work; it returns how many items were queued.
    fn perform(
        &self,
        flags: FILEOPERATION_FLAGS,
        job: Job,
        queue: impl FnOnce(&IFileOperation) -> usize,
    ) {
        #[cfg(test)]
        tests::require_windows();
        self.com.get_or_init(Apartment::ole);
        let first = job.any_path();
        // Files that merely belong together ("page.htm" + "page_files") stay put unless they were selected too.
        let flags =
            flags | FOFX_SHOWELEVATIONPROMPT | FOF_NOCONFIRMMKDIR | FOF_NO_CONNECTED_ELEMENTS;
        self.shared.begin(job);
        // SAFETY: plain COM calls on this STA thread; the sink is unregistered before the operation is released.
        let result = unsafe {
            (|| {
                let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
                op.SetOperationFlags(flags)?;
                if self.hwnd != 0 {
                    // Only for the placement of dialogs, so a stale window does no harm.
                    let _ = op.SetOwnerWindow(hwnd(self.hwnd));
                }
                if queue(&op) == 0 {
                    return Ok(());
                }
                let sink: IFileOperationProgressSink = sink::Sink::new(self.shared.clone()).into();
                let cookie = op.Advise(&sink)?;
                let result = op.PerformOperations();
                let _ = op.Unadvise(cookie);
                result
            })()
        };
        if let Err(e) = result {
            if is_cancel(e.code()) {
                self.shared.set_cancelled();
            } else if !self.shared.has_new_errors() {
                self.shared.error(
                    &first,
                    &engine_message(e.code()).unwrap_or_else(|| message(&e)),
                );
            }
        }
        self.shared.verify();
        pump_pending();
    }

    /// Shell item for an existing path, or an error entry.
    fn item(&self, path: &Path) -> Option<IShellItem> {
        if attributes(path).is_none() {
            self.shared.error(path, NOT_FOUND);
            return None;
        }
        self.com.get_or_init(Apartment::ole);
        self.items
            .borrow_mut()
            .get(path)
            .map_err(|e| self.shared.error(path, &message(&e)))
            .ok()
    }

    fn check(&self, path: &Path, queued: windows::core::Result<()>) -> usize {
        match queued {
            Ok(()) => 1,
            Err(e) => {
                self.shared.error(path, &message(&e));
                0
            }
        }
    }

    /// Single items our own engine has no right to touch: Windows can ask for permission, or wait for a folder in use.
    /// `rename`: give an item another name if its own is taken. `dest_dir`: destination of the selected items.
    fn by_shell(&self, how: How, left: Vec<Leftover>, dest_dir: &Path, rename: bool) {
        if left.is_empty() || self.shared.cancelled() {
            return;
        }
        #[cfg(test)]
        if !tests::windows_allowed() {
            for left in left {
                self.shared.error(&left.source, "Access was denied.");
            }
            return;
        }
        let mut folders = Items::default();
        let mut work = Vec::new();
        let mut asks = false;
        for left in left {
            let Some(item) = self.item(&left.source) else {
                continue;
            };
            let folder = match how {
                How::Delete => None,
                _ => match folders.get(&left.folder) {
                    Ok(folder) => Some(folder),
                    Err(e) => {
                        self.shared.error(&left.source, &message(&e));
                        continue;
                    }
                },
            };
            asks |= folder.is_some() && attributes(&left.folder.join(&left.name)).is_some();
            work.push((left, item, folder));
        }
        if work.is_empty() {
            return;
        }
        let dest = if how == How::Delete {
            None
        } else {
            Items::default().get(&real(dest_dir)).ok()
        };
        let selected = work
            .iter()
            .filter(|w| w.0.selected)
            .map(|w| (w.0.source.as_path(), &w.1));
        let job = Job::new(selected, dest.as_ref().map(|d| (dest_dir, d)));
        let flags = match how {
            // The user has confirmed the deletion in our own UI. For everything else Windows has to ask itself, even if
            // the user has agreed to replace a file: "yes to all" would also agree to losing encryption and the like.
            How::Delete => FOF_NOCONFIRMATION | FOF_SILENT,
            _ if rename => FOF_RENAMEONCOLLISION | FOF_SILENT,
            // Only with its own window does Windows show its current "Replace or Skip Files" dialog.
            _ if asks => FILEOPERATION_FLAGS(0),
            _ => FOF_SILENT,
        };
        self.perform(flags, job, |op| {
            let mut queued = 0;
            for (left, item, folder) in &work {
                let name = HSTRING::from(left.name.as_os_str());
                // SAFETY: plain COM calls with live items and strings.
                let result = unsafe {
                    match (how, folder) {
                        (How::Copy, Some(folder)) => op.CopyItem(item, folder, &name, None),
                        (How::Move, Some(folder)) => op.MoveItem(item, folder, &name, None),
                        _ => op.DeleteItem(item, None),
                    }
                };
                queued += self.check(&left.source, result);
            }
            queued
        });
    }

    fn transfer(&self, sources: &[PathBuf], dest_dir: &Path, keep_both: bool, moving: bool) {
        if !std::fs::metadata(disk_path(dest_dir)).is_ok_and(|m| m.is_dir()) {
            return self
                .shared
                .error(dest_dir, "The destination folder could not be found.");
        }
        let dest_real = real(dest_dir);
        let dest_volume = held::facts(&dest_real, true).ok().map(|f| f.id.volume);
        let sources = if moving {
            without_nested(sources)
        } else {
            without_duplicates(sources)
        };
        let (mut beside, mut other, mut known) = (Vec::new(), Vec::new(), Vec::new());
        let mut origins: HashMap<PathBuf, Origin> = HashMap::new();
        let mut counts: HashMap<PathBuf, usize> = HashMap::new();
        for parent in sources.iter().filter_map(|s| s.parent()) {
            match counts.get_mut(parent) {
                Some(count) => *count += 1,
                None => drop(counts.insert(parent.to_owned(), 1)),
            }
        }
        for source in sources {
            let (Some(parent), Some(name)) = (source.parent(), source.file_name()) else {
                let text = match attributes(&source) {
                    None => NOT_FOUND,
                    Some(_) => {
                        "A whole drive cannot be copied or moved. Select its contents instead."
                    }
                };
                self.shared.error(&source, text);
                continue;
            };
            let origin = match origins.get(parent) {
                Some(origin) => origin,
                None => origins
                    .entry(parent.to_owned())
                    .or_insert_with(|| Origin::new(parent, &dest_real, counts[parent])),
            };
            let listed = origin.listing.as_ref().and_then(|l| l.get(name).copied());
            let look = || held::facts(&origin.folder.join(name), false);
            let facts = match listed.map_or_else(look, Ok) {
                Ok(facts) => facts,
                Err(e) => {
                    let denied = e == disk::Trouble::Denied;
                    let text = if denied {
                        e.text()
                    } else {
                        NOT_FOUND.to_owned()
                    };
                    self.shared.error(&source, &text);
                    continue;
                }
            };
            let name = name.to_owned();
            // A file is no place that Windows needs, nor does it contain one. Should a folder take its name before its
            // turn comes, its identity gives it away, provided that there are any.
            if moving
                && (facts.is_dir() || !facts.id.is_known())
                && let Some(refusal) = self.guard().refusal(&source)
            {
                self.shared.error(&source, refusal);
                continue;
            }
            let is_link = facts.attrs & ATTR_REPARSE_POINT != 0;
            // Moving a link into the folder it points to is fine; anything else would never end.
            let inside = facts.is_dir() && is_inside(dest_dir, &source, !(is_link && moving));
            if inside {
                self.shared.error(&source, INTO_ITSELF);
            } else if origin.is_dest && moving {
                self.shared
                    .error(&source, "The item is already in this folder.");
            } else if origin.is_dest {
                beside.push(Item {
                    source,
                    name,
                    seen: Some(facts),
                });
            } else if moving && facts.is_dir() && self.guard().is_known_folder(&source) {
                known.push(Leftover {
                    source,
                    folder: dest_dir.into(),
                    name,
                    selected: true,
                });
            } else {
                // Moved just by changing its name. The copy of a drive can have the same number, hence both conditions.
                let near = moving
                    && !self.other_volume
                    && origin.same_drive
                    && dest_volume == Some(facts.id.volume);
                let seen = Some(facts);
                other.push((Item { source, name, seen }, near));
            }
        }
        if !beside.is_empty() {
            Copying::run(self, beside, dest_dir, Taken::NewName, false);
        }
        let taken = if keep_both {
            Taken::NewName
        } else {
            Taken::Ask
        };
        // Items of the same name from different folders come one after the other, so that the later ones find the
        // earlier ones in place and the user can be asked.
        let mut rounds: Vec<(NameSet, Vec<(Item, bool)>)> = Vec::new();
        for item in other {
            let free = rounds
                .iter()
                .position(|(names, _)| keep_both || !names.contains(&item.0.name));
            let round = free.unwrap_or_else(|| {
                rounds.push(Default::default());
                rounds.len() - 1
            });
            rounds[round].0.insert(&item.0.name);
            rounds[round].1.push(item);
        }
        for (n, (_, mut items)) in rounds.into_iter().enumerate() {
            if n > 0 {
                // The user may have taken a long time to answer the questions of the round before.
                items.iter_mut().for_each(|(item, _)| item.seen = None);
            }
            if self.shared.cancelled() {
                return;
            }
            let (near, far): (Vec<_>, Vec<_>) = items.into_iter().partition(|(_, near)| *near);
            let items = |list: Vec<(Item, bool)>| list.into_iter().map(|(item, _)| item).collect();
            if !moving {
                Copying::run(self, items(far), dest_dir, taken, false);
                continue;
            }
            if !near.is_empty() {
                Moving::run(self, items(near), dest_dir, taken);
            }
            if !far.is_empty() && !self.shared.cancelled() {
                Copying::run(self, items(far), dest_dir, taken, true);
            }
        }
        self.by_shell(How::Move, known, dest_dir, keep_both);
    }

    /// Whether `source` can be moved into `folder` just by changing its name.
    fn same_volume(&self, source: &Path, folder: &Path) -> bool {
        let (Some(source), Some(folder)) = (literal(source), literal(folder)) else {
            return false;
        };
        // The copy of a drive can have the same number.
        !self.other_volume
            && source
                .parent()
                .is_some_and(|p| held::drive(&real(p)) == held::drive(&real(&folder)))
            && match (held::facts(&source, false), held::facts(&folder, true)) {
                (Ok(a), Ok(b)) => a.id.volume == b.id.volume,
                _ => false,
            }
    }

    /// What cannot go to the Recycle Bin stays.
    fn recycle(&self, paths: &[PathBuf]) {
        self.shared.only_recycle(true);
        self.delete(paths, false);
        self.shared.only_recycle(false);
    }

    fn delete(&self, paths: &[PathBuf], permanent: bool) {
        #[cfg(test)]
        if let Some(bin) = self.bin.as_ref().filter(|_| !permanent) {
            // Each of the two has other things happen to its items.
            return if self.shared.expected.is_set() {
                copies_tests::recycle(&self.shared, paths, bin)
            } else {
                sync_tests::recycle(&self.shared, paths, bin)
            };
        }
        let mut wanted = Vec::new();
        for path in without_nested(paths) {
            if let Some(refusal) = self.guard().refusal(&path) {
                self.shared.error(&path, refusal);
            } else if !permanent && in_recycle_bin(&path) {
                self.shared
                    .error(&path, "The item is already in the Recycle Bin.");
            } else {
                wanted.push(path);
            }
        }
        if permanent {
            let recycled: Vec<_> = wanted
                .iter()
                .filter(|p| in_recycle_bin(p))
                .cloned()
                .collect();
            removing::run(self, wanted);
            for path in recycled {
                forget_recycled(&path);
            }
            return;
        }
        let items: Vec<_> = wanted
            .into_iter()
            .filter_map(|p| Some((self.item(&p)?, p)))
            .collect();
        if items.is_empty() {
            return;
        }
        let job = Job::new(items.iter().map(|(i, p)| (p.as_path(), i)), None);
        // Whatever cannot go to the Recycle Bin is only destroyed after the system has asked.
        let flags = FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING | FOF_SILENT;
        self.perform(flags, job, |op| {
            // SAFETY: plain COM calls with live items.
            items
                .iter()
                .map(|(item, path)| self.check(path, unsafe { op.DeleteItem(item, None) }))
                .sum()
        });
    }

    /// "name (2)" if the name is taken; an existing item is never touched.
    fn create(&self, parent: &Path, name: &str, is_dir: bool) {
        let path = parent.join(name);
        if let Err(e) = validate_name(name) {
            return self.shared.error(&path, &format!("{e}."));
        }
        let Some(folder) =
            literal(parent).filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_dir()))
        else {
            return self.shared.error(parent, "The folder could not be found.");
        };
        let mut name = OsString::from(name);
        for _ in 0..100 {
            let path = folder.join(&name);
            let on_disk = names::taken_in(&folder);
            let made = if is_dir {
                disk::make_folder(&path)
            } else {
                std::fs::File::create_new(&path)
                    .map(drop)
                    .map_err(Into::into)
            };
            match made {
                Ok(()) => {
                    notify_folder(parent);
                    return self.shared.record(OpRecord::Created {
                        path: parent.join(name),
                    });
                }
                Err(_) if std::fs::symlink_metadata(&path).is_ok() => {
                    name = names::free_name(&name, is_dir, &on_disk);
                }
                Err(disk::Trouble::Denied) => return self.create_by_shell(parent, &name, is_dir),
                Err(e) => return self.shared.error(&parent.join(name), &e.text()),
            }
        }
        self.shared.error(&path, EXISTS);
    }

    /// Asks for administrator rights.
    fn create_by_shell(&self, parent: &Path, name: &OsStr, is_dir: bool) {
        let Some(folder) = self.item(parent) else {
            return;
        };
        let attrs = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        self.perform(
            FOF_SILENT | FOF_RENAMEONCOLLISION,
            Job::new([], Some((parent, &folder))),
            |op| {
                // SAFETY: plain COM call with a live item and string.
                self.check(&parent.join(name), unsafe {
                    op.NewItem(&folder, attrs.0, &HSTRING::from(name), None, None)
                })
            },
        );
    }

    fn create_shortcuts(&self, targets: &[PathBuf], dest_dir: &Path) {
        self.com.get_or_init(Apartment::ole);
        if !std::fs::metadata(disk_path(dest_dir)).is_ok_and(|m| m.is_dir()) {
            return self
                .shared
                .error(dest_dir, "The destination folder could not be found.");
        }
        for target in targets {
            if !self.shared.step(target) {
                return;
            }
            let Some(item) = self.item(target) else {
                continue;
            };
            match create_shortcut(target, &item, dest_dir) {
                Ok(path) => self.shared.record(OpRecord::Created { path }),
                Err(e) => self.shared.error(target, &e),
            }
        }
    }

    fn empty_recycle_bin(&self) {
        #[cfg(test)]
        tests::require_windows();
        self.com.get_or_init(Apartment::ole);
        if recycle_bin_info().0 == 0 {
            return;
        }
        // SAFETY: plain call. Our own UI has asked for confirmation already.
        let result = unsafe {
            let owner = (self.hwnd != 0).then(|| hwnd(self.hwnd));
            SHEmptyRecycleBinW(
                owner,
                PCWSTR::null(),
                SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI,
            )
        };
        match result {
            // No records tell about it, and nothing can bring the items back.
            Ok(()) => self.shared.unrecorded(),
            Err(e) if is_cancel(e.code()) => self.shared.set_cancelled(),
            Err(e) if recycle_bin_info().0 != 0 => {
                self.shared.error(Path::new("Recycle Bin"), &message(&e))
            }
            _ => {}
        }
    }
}

/// The folder some of the items are in, looked at once for all of them.
struct Origin {
    /// Without links.
    folder: PathBuf,
    is_dest: bool,
    same_drive: bool,
    /// If there are many items from there.
    listing: Option<held::Listing>,
}

impl Origin {
    fn new(folder: &Path, dest: &Path, items: usize) -> Self {
        let folder = real(folder);
        Self {
            listing: held::Listing::of(&folder, items),
            is_dest: held::is_same_folder(&folder, dest),
            same_drive: held::drive(&folder) == held::drive(dest),
            folder,
        }
    }
}

/// Whether `dir` is `item` or lies below it. `resolve` also looks through links and substituted drives.
fn is_inside(dir: &Path, item: &Path, resolve: bool) -> bool {
    let below = |dir: String, item: String| dir == item || dir.starts_with(&(item + "\\"));
    if below(names::exact(dir), names::exact(item)) {
        return true;
    }
    if below(key(dir), key(item)) {
        // Usually the same place written differently, but in case-sensitive folders "a" and "A" are two. `dir` may not
        // exist yet, but some folder above it does.
        let own = dir
            .ancestors()
            .find_map(held::own_path)
            .zip(held::own_path(item));
        if own.is_none_or(|(dir, item)| dir.starts_with(item)) {
            return true;
        }
    }
    resolve && real(dir).starts_with(real(item))
}

/// Tells Explorer windows that the contents of a folder have changed.
fn notify_folder(path: &Path) {
    if cfg!(test) {
        return;
    }
    let path = HSTRING::from(plain(path).as_path());
    let _com = Apartment::enter();
    // SAFETY: with SHCNF_PATHW the item is a NUL-terminated string, read during the call.
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEDIR,
            SHCNF_PATHW,
            Some(path.as_ptr().cast()),
            None,
        )
    };
}

/// Path with links, substituted drives and short names resolved, for comparing locations.
fn real(path: &Path) -> PathBuf {
    disk_path(path)
        .canonicalize()
        .unwrap_or_else(|_| literal(path).unwrap_or_else(|| path.to_owned()))
}

/// Drops paths that certainly lead to the same item as an earlier one. Whatever is in doubt stays, and is worked on or
/// reported.
fn without_duplicates(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    let mut out = Vec::new();
    for path in paths {
        let alike = seen.entry(key(path)).or_default();
        if !alike
            .iter()
            .any(|p| held::same_entry(p, path) == Some(true))
        {
            alike.push(path);
            out.push(path.clone());
        }
    }
    out
}

/// Drops duplicates and items inside other selected folders: those are taken along with the folder. What is reached
/// through a selected link is not, because only the link itself is worked on.
fn without_nested(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut selected: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    for path in paths {
        selected.entry(key(path)).or_default().push(path);
    }
    let takes_along = |folder: &Path, ancestor: &Path| {
        held::same_entry(folder, ancestor) == Some(true)
            && !literal(folder).is_some_and(|p| held::facts(&p, false).is_ok_and(|f| f.is_link))
    };
    let is_nested = |path: &Path| {
        path.ancestors().skip(1).any(|a| {
            selected
                .get(&key(a))
                .is_some_and(|s| s.iter().any(|folder| takes_along(folder, a)))
        })
    };
    let mut out = without_duplicates(paths);
    out.retain(|p| !is_nested(p));
    out
}

/// `X:\$Recycle.Bin\<SID>\$R...`
fn in_recycle_bin(path: &Path) -> bool {
    info_file(path).is_some()
        && path
            .ancestors()
            .nth(2)
            .and_then(Path::file_name)
            .is_some_and(|n| n.eq_ignore_ascii_case(OsStr::new("$Recycle.Bin")))
}

/// Removes the `$I` description of an item that has left the Recycle Bin.
fn forget_recycled(physical: &Path) {
    if attributes(physical).is_none()
        && let Some(info) = info_file(physical)
    {
        let _ = std::fs::remove_file(disk_path(&info));
    }
}

fn create_shortcut(target: &Path, item: &IShellItem, dest_dir: &Path) -> Result<PathBuf, String> {
    let name = match target.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => target.to_string_lossy().replace(['\\', ':', '/'], ""),
    };
    let name = trf("{name} - Shortcut", &[("name", &name)]);
    // Reserve the name first: saving a link would overwrite an existing file.
    let mut number = 1;
    let path = loop {
        let suffix = if number == 1 {
            String::new()
        } else {
            format!(" ({number})")
        };
        let path = dest_dir.join(format!("{name}{suffix}.lnk"));
        match std::fs::File::create_new(disk_path(&path)) {
            Ok(_) => break path,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && number < 10_000 => {
                number += 1
            }
            Err(e) => return Err(message(&e.into())),
        }
    };
    // SAFETY: plain COM calls; all strings and the item list outlive them.
    let saved = unsafe {
        (|| {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            // The item list has no length limit, unlike a path.
            link.SetIDList(Pidl::of(item)?.as_ptr())?;
            if attributes(target).is_some_and(|a| a & ATTR_DIRECTORY == 0)
                && let Some(dir) = target.parent()
            {
                let _ = link.SetWorkingDirectory(&HSTRING::from(dir));
            }
            link.cast::<IPersistFile>()?.Save(&shell_path(&path)?, true)
        })()
    };
    saved.map(|()| path.clone()).map_err(|e| {
        let _ = std::fs::remove_file(disk_path(&path));
        message(&e)
    })
}
