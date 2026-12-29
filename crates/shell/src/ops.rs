//! File operations through the shell's copy engine, plus plain Win32 moves where an exact target is required.
mod exact;
mod names;
mod sink;
#[cfg(test)]
mod tests;

use crate::places::{attributes, info_file, recycle_bin_info};
use crate::util::{Apartment, Items, Pidl, disk_path, hwnd, message, pump_pending, shell_path};
use crossbeam_channel::bounded;
use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use fx_core::ops::{
    OpControl, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, OpRequest, Wake,
};
use fx_core::rename::validate_name;
use names::key;
use parking_lot::Mutex;
use sink::{Job, Shared, engine_message, is_cancel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile,
};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION,
    FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, FOF_SILENT, FOF_WANTNUKEWARNING,
    FOFX_RECYCLEONDELETE, FOFX_SHOWELEVATIONPROMPT, FileOperation, IFileOperation,
    IFileOperationProgressSink, IShellItem, IShellLinkW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI,
    SHEmptyRecycleBinW, ShellLink,
};
use windows::core::{HSTRING, Interface, PCWSTR};

const NOT_FOUND: &str = "This item could not be found. It may have been moved, renamed or deleted.";
const EXISTS: &str = "There is already an item with this name in this location.";
const INTO_ITSELF: &str = "The destination folder is inside the folder being copied or moved.";

/// Run a file operation on its own STA thread through IFileOperation, so security, alternate streams, cloud files,
/// elevation, conflict and error dialogs behave exactly like Explorer. Our UI draws the progress (FOF_SILENT), fed by an
/// IFileOperationProgressSink, which also implements cancel and pause and collects `OpRecord`s.
/// `hwnd` centres system dialogs. Supports every request except Compress / Extract (report an error for those).
/// Batch steps run in order on the same thread and share one handle.
///
/// When items with the same name already exist at the destination, the system's own operation window is allowed to
/// appear as well: only then does Windows offer its current "Replace or Skip Files" dialog.
pub fn start(req: OpRequest, hwnd: isize, wake: Wake) -> OpHandle {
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
            let ran = catch_unwind(AssertUnwindSafe(|| {
                let _com = Apartment::ole();
                Engine {
                    shared: shared.clone(),
                    hwnd,
                    items: RefCell::default(),
                }
                .run(req);
                pump_pending();
            }));
            if ran.is_err() {
                shared.error(
                    Path::new(""),
                    "The operation stopped because of an internal error.",
                );
            }
            let _ = tx.send(shared.take_outcome());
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

struct Engine {
    shared: Arc<Shared>,
    hwnd: isize,
    items: RefCell<Items>,
}

impl Engine {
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
            OpRequest::CreateFolder { parent, name } => {
                self.create(&parent, &name, FILE_ATTRIBUTE_DIRECTORY.0)
            }
            OpRequest::CreateFile { parent, name } => {
                self.create(&parent, &name, FILE_ATTRIBUTE_NORMAL.0)
            }
            OpRequest::CreateShortcuts { targets, dest_dir } => {
                self.create_shortcuts(&targets, &dest_dir)
            }
            OpRequest::Restore { items } => self.restore(&items),
            OpRequest::MoveExact { pairs } => self.move_exact(&pairs),
            OpRequest::EmptyRecycleBin => self.empty_recycle_bin(),
            OpRequest::Compress { zip, .. } | OpRequest::Extract { zip, .. } => {
                self.shared
                    .error(&zip, "Archives are not handled by the shell engine.");
            }
            OpRequest::Batch(steps) => {
                for step in steps {
                    if self.shared.cancelled() {
                        break;
                    }
                    self.run(step);
                }
            }
        }
    }

    /// One pass of the copy engine. `queue` adds the work; it returns how many items were queued.
    fn perform(
        &self,
        flags: FILEOPERATION_FLAGS,
        job: Job,
        queue: impl FnOnce(&IFileOperation) -> usize,
    ) {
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
    }

    /// Shell item for an existing path, or an error entry.
    fn item(&self, path: &Path) -> Option<IShellItem> {
        if attributes(path).is_none() {
            self.shared.error(path, NOT_FOUND);
            return None;
        }
        self.items
            .borrow_mut()
            .get(path)
            .map_err(|e| self.shared.error(path, &message(&e)))
            .ok()
    }

    fn folder(&self, path: &Path) -> Option<IShellItem> {
        if std::fs::metadata(disk_path(path)).is_ok_and(|m| m.is_dir()) {
            return self.item(path);
        }
        self.shared
            .error(path, "The destination folder could not be found.");
        None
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

    fn transfer(&self, sources: &[PathBuf], dest_dir: &Path, keep_both: bool, moving: bool) {
        let Some(dest) = self.folder(dest_dir) else {
            return;
        };
        let dest_real = real(dest_dir);
        let sources = if moving {
            without_nested(sources)
        } else {
            without_duplicates(sources)
        };
        // Copies next to the original always get a new name; they need their own pass with that flag set.
        let (mut beside, mut other) = (Vec::new(), Vec::new());
        let mut conflicts = false;
        let mut incoming = HashSet::new();
        let mut last_parent = (PathBuf::new(), false);
        for source in sources {
            let Some(attrs) = attributes(&source) else {
                self.shared.error(&source, NOT_FOUND);
                continue;
            };
            let is_link = attrs & ATTR_REPARSE_POINT != 0;
            // Moving a link into the folder it points to is fine; anything else would never end.
            let resolve = attrs & ATTR_DIRECTORY != 0 && !(is_link && moving);
            let inside = is_inside(dest_dir, &source, resolve);
            if let Some(parent) = source.parent().filter(|p| **p != last_parent.0) {
                last_parent = (parent.to_owned(), real(parent) == dest_real);
            }
            let same_dir = last_parent.1 && source.parent().is_some();
            if inside {
                self.shared.error(&source, INTO_ITSELF);
            } else if same_dir && moving {
                self.shared
                    .error(&source, "The item is already in this folder.");
            } else if same_dir {
                beside.extend(self.item(&source).map(|item| (source, item)));
            } else {
                // Taken already, or wanted by two of the items.
                conflicts |= source.file_name().is_some_and(|n| {
                    !incoming.insert(n.to_ascii_lowercase())
                        || attributes(&dest_dir.join(n)).is_some()
                });
                let item = self.items.borrow_mut().get(&source);
                match item {
                    Ok(item) => other.push((source, item)),
                    Err(e) => self.transfer_directly(source, dest_dir, moving, &e),
                }
            }
        }
        let rename = FOF_RENAMEONCOLLISION | FOF_SILENT;
        let ask = if conflicts {
            FILEOPERATION_FLAGS(0)
        } else {
            FOF_SILENT
        };
        for (items, flags) in [
            (beside, rename),
            (other, if keep_both { rename } else { ask }),
        ] {
            if items.is_empty() || self.shared.cancelled() {
                continue;
            }
            let job = Job::new(
                items.iter().map(|(p, i)| (p.as_path(), i)),
                Some((dest_dir, &dest)),
            );
            self.perform(flags, job, |op| {
                let mut queued = 0;
                for (path, item) in &items {
                    // SAFETY: plain COM calls with live items.
                    let result = unsafe {
                        if moving {
                            op.MoveItem(item, &dest, None, None)
                        } else {
                            op.CopyItem(item, &dest, None, None)
                        }
                    };
                    queued += self.check(path, result);
                }
                queued
            });
        }
    }

    /// For a name the shell cannot address (`nul`, trailing dot): it can still be moved within its volume.
    fn transfer_directly(
        &self,
        source: PathBuf,
        dest_dir: &Path,
        moving: bool,
        problem: &windows::core::Error,
    ) {
        let to = dest_dir.join(source.file_name().unwrap_or_default());
        if !moving {
            return self.shared.error(&source, &message(problem));
        }
        match self.relocate(&source, &to) {
            Ok(Some(to)) => self.shared.record(OpRecord::Moved {
                from: source,
                to,
                replaced: false,
            }),
            Ok(None) => {}
            Err(e) => self.shared.error(&source, &e),
        }
    }

    /// The same for deleting.
    fn delete_directly(&self, path: PathBuf) {
        let disk = disk_path(&path);
        let is_folder = attributes(&path)
            .is_some_and(|a| a & (ATTR_DIRECTORY | ATTR_REPARSE_POINT) == ATTR_DIRECTORY);
        let result = if is_folder {
            std::fs::remove_dir_all(disk)
        } else {
            std::fs::remove_file(&disk).or_else(|e| std::fs::remove_dir(&disk).map_err(|_| e))
        };
        match result {
            Ok(()) => self.shared.record(OpRecord::DeletedForever { path }),
            Err(e) => self.shared.error(&path, &message(&e.into())),
        }
    }

    fn delete(&self, paths: &[PathBuf], permanent: bool) {
        let mut items = Vec::new();
        for path in without_nested(paths) {
            if path.file_name().is_none() {
                self.shared.error(&path, "A drive cannot be deleted.");
            } else if !permanent && in_recycle_bin(&path) {
                self.shared
                    .error(&path, "The item is already in the Recycle Bin.");
            } else if attributes(&path).is_none() {
                self.shared.error(&path, NOT_FOUND);
            } else {
                let item = self.items.borrow_mut().get(&path);
                match item {
                    Ok(item) => items.push((path, item)),
                    Err(_) if permanent => self.delete_directly(path),
                    Err(e) => self.shared.error(&path, &message(&e)),
                }
            }
        }
        if items.is_empty() {
            return;
        }
        // Recycling: whatever cannot go to the Recycle Bin is only destroyed after the system has asked.
        // Permanent: our own UI has asked already.
        let flags = if permanent {
            FOF_NOCONFIRMATION
        } else {
            FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING
        };
        let job = Job::new(items.iter().map(|(p, i)| (p.as_path(), i)), None);
        self.perform(flags | FOF_SILENT, job, |op| {
            // SAFETY: plain COM calls with live items.
            items
                .iter()
                .map(|(path, item)| self.check(path, unsafe { op.DeleteItem(item, None) }))
                .sum()
        });
        for (path, _) in items.iter().filter(|(p, _)| in_recycle_bin(p)) {
            forget_recycled(path);
        }
    }

    fn create(&self, parent: &Path, name: &str, attrs: u32) {
        let path = parent.join(name);
        if let Err(e) = validate_name(name) {
            return self.shared.error(&path, &format!("{e}."));
        }
        let Some(folder) = self.folder(parent) else {
            return;
        };
        // Without RENAMEONCOLLISION an existing file of this name could be replaced by an empty one.
        self.perform(
            FOF_SILENT | FOF_RENAMEONCOLLISION,
            Job::new([], Some((parent, &folder))),
            |op| {
                // SAFETY: plain COM call with a live item and string.
                self.check(&path, unsafe {
                    op.NewItem(&folder, attrs, &HSTRING::from(name), None, None)
                })
            },
        );
    }

    fn create_shortcuts(&self, targets: &[PathBuf], dest_dir: &Path) {
        if self.folder(dest_dir).is_none() {
            return;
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
            Err(e) if is_cancel(e.code()) => self.shared.set_cancelled(),
            Err(e) if recycle_bin_info().0 != 0 => {
                self.shared.error(Path::new("Recycle Bin"), &message(&e))
            }
            _ => {}
        }
    }
}

/// Whether `dir` is `item` or lies below it. `resolve` also looks through links and substituted drives.
fn is_inside(dir: &Path, item: &Path, resolve: bool) -> bool {
    let (d, i) = (key(dir), key(item));
    d == i || d.starts_with(&(i + "\\")) || (resolve && real(dir).starts_with(real(item)))
}

/// Path with links, substituted drives and short names resolved, for comparing locations.
fn real(path: &Path) -> PathBuf {
    disk_path(path)
        .canonicalize()
        .unwrap_or_else(|_| path.to_owned())
}

fn without_duplicates(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    paths
        .iter()
        .filter(|p| seen.insert(key(p)))
        .cloned()
        .collect()
}

/// Drops duplicates and items inside other selected folders: those are taken along with the folder.
fn without_nested(paths: &[PathBuf]) -> Vec<PathBuf> {
    let keys: HashSet<String> = paths.iter().map(|p| key(p)).collect();
    without_duplicates(paths)
        .into_iter()
        .filter(|p| !p.ancestors().skip(1).any(|a| keys.contains(&key(a))))
        .collect()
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
    // Reserve the name first: saving a link would overwrite an existing file.
    let mut number = 1;
    let path = loop {
        let suffix = if number == 1 {
            String::new()
        } else {
            format!(" ({number})")
        };
        let path = dest_dir.join(format!("{name} - Shortcut{suffix}.lnk"));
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
