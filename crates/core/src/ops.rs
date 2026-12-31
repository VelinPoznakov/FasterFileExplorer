//! File-operation requests and results shared by the engines (`fx_shell::ops`, `fx_fs::archive`) and the UI.
use crossbeam_channel::Receiver;
use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpRequest {
    /// `keep_both`: colliding names get " - Copy" / " (2)" instead of asking.
    Copy {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        keep_both: bool,
    },
    Move {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        keep_both: bool,
    },
    /// `permanent == false` recycles. The engine must never silently destroy an item that cannot be recycled.
    Delete {
        paths: Vec<PathBuf>,
        permanent: bool,
    },
    /// New leaf names.
    Rename {
        renames: Vec<(PathBuf, String)>,
    },
    CreateFolder {
        parent: PathBuf,
        name: String,
    },
    CreateFile {
        parent: PathBuf,
        name: String,
    },
    /// `.lnk` files named "X - Shortcut.lnk".
    CreateShortcuts {
        targets: Vec<PathBuf>,
        dest_dir: PathBuf,
    },
    /// (physical `$R` path, full original path).
    Restore {
        items: Vec<(PathBuf, PathBuf)>,
    },
    /// Exact from -> to moves (used by undo). Fails per item, never overwrites.
    MoveExact {
        pairs: Vec<(PathBuf, PathBuf)>,
    },
    /// Copies of files that stay. The engine compares them once more; in doubt they stay as well.
    RecycleCopies(Vec<EqualFiles>),
    EmptyRecycleBin,
    /// macOS: deletes these items of the Trash for good. What is not in `seen`, or was changed since, stays.
    EmptyTrash {
        items: Vec<TrashItem>,
        seen: Arc<TrashTimes>,
    },
    Compress {
        sources: Vec<PathBuf>,
        zip: PathBuf,
    },
    /// `entries == None` extracts everything; otherwise inner paths ('/' separated, folders included recursively).
    Extract {
        zip: PathBuf,
        dest_dir: PathBuf,
        entries: Option<Vec<String>>,
    },
    /// Run in order; stops at the first aborted step.
    Batch(Vec<OpRequest>),
    /// Makes a folder more like another one it has been compared with.
    Sync(Box<SyncPlan>),
}

/// Everything was agreed to by the user as it was when the folders were compared. What has changed since is not touched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    /// The folder that is copied from, and the one that is changed.
    pub source: PathBuf,
    pub target: PathBuf,
    /// To be created before anything else, outermost first. They may exist by now.
    pub folders: Vec<PathBuf>,
    /// Folders, and what is to be copied into each because it is missing there.
    pub copies: Vec<(PathBuf, Vec<PathBuf>)>,
    pub replace: Vec<Replace>,
    /// Moved to the Recycle Bin, and only if everything else has worked.
    pub recycle: Vec<Surplus>,
    /// Files that are replaced go to the Recycle Bin. Otherwise they are lost, as after any other copying: for drives that
    /// have none.
    pub keep_old: bool,
    /// Of all files that are copied.
    pub bytes: u64,
}

/// A file as it was when it was looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub path: PathBuf,
    pub size: u64,
    /// FILETIME ticks.
    pub modified: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replace {
    pub source: Seen,
    /// In `dest_dir`, maybe with other upper and lower case letters.
    pub target: Seen,
    pub dest_dir: PathBuf,
}

/// Something that is only in the folder that is changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Surplus {
    pub path: PathBuf,
    pub is_folder: bool,
    pub contents: Contents,
    /// Where nothing was found in the other folder.
    pub missing: PathBuf,
}

/// What a folder contains, itself included, or a single file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    /// Latest change of a file, FILETIME ticks.
    pub newest: u64,
}

/// When everything in the Trash was last changed (seconds, nanoseconds), by the number of the file. As the disk says it: its
/// clock may be another one than that of the computer.
pub type TrashTimes = HashMap<u64, (i64, i64)>;

/// An item that lies in the Trash of macOS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashItem {
    pub path: PathBuf,
    /// Of the file. Another item with the same name has another one.
    pub number: u64,
}

/// A file as it was when its content was compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compared {
    pub path: PathBuf,
    pub size: u64,
    /// FILETIME ticks.
    pub modified: u64,
    /// Last change of anything. Unlike the date, no program can set it. 0 where the file system does not have it.
    pub changed: u64,
    pub volume: u64,
    pub id: u128,
}

/// Files with the same content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EqualFiles {
    /// At least one of these must still be there, and unchanged.
    pub keep: Vec<Compared>,
    pub remove: Vec<Compared>,
}

/// What actually happened, item by item; the input for undo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpRecord {
    Created {
        path: PathBuf,
    },
    Copied {
        from: PathBuf,
        to: PathBuf,
        replaced: bool,
    },
    Moved {
        from: PathBuf,
        to: PathBuf,
        replaced: bool,
    },
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
    Recycled {
        original: PathBuf,
        physical: PathBuf,
    },
    Restored {
        physical: PathBuf,
        to: PathBuf,
    },
    DeletedForever {
        path: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpError {
    pub path: PathBuf,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpOutcome {
    pub records: Vec<OpRecord>,
    pub errors: Vec<OpError>,
    /// Cancelled by the user (possibly after some items completed; see `records`).
    pub aborted: bool,
    /// Something was done that `records` do not cover, so undoing them would not restore the state before the operation.
    /// Also set after an internal error, when nobody knows.
    pub not_undoable: bool,
}

#[derive(Clone, Debug, Default)]
pub struct OpProgress {
    /// Item currently being processed.
    pub current: String,
    /// 0 totals = not known yet (indeterminate bar).
    pub done: u64,
    pub total: u64,
    /// `done`/`total` are bytes (else abstract work units).
    pub in_bytes: bool,
}

/// Facts about one side of a name collision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictSide {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    /// FILETIME ticks.
    pub modified: u64,
}

/// A file about to be copied or moved onto an existing item. Two folders of the same name are merged without asking;
/// only the files inside that collide are listed. A file meeting a folder can only be skipped or kept twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub source: ConflictSide,
    pub target: ConflictSide,
}

impl Conflict {
    pub fn can_replace(&self) -> bool {
        !self.source.is_dir && !self.target.is_dir
    }

    /// Whether this is what the user has agreed to, and nothing has changed since.
    pub fn is_agreed(&self, agreed: &HashMap<PathBuf, Replace>) -> bool {
        let is = |side: &ConflictSide, seen: &Seen| {
            (side.size, side.modified) == (seen.size, seen.modified)
        };
        self.can_replace()
            && agreed
                .get(&self.target.path)
                .is_some_and(|r| is(&self.source, &r.source) && is(&self.target, &r.target))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Replace,
    Skip,
    /// The new item gets a free name.
    KeepBoth,
}

#[derive(Debug, Default)]
enum Question {
    #[default]
    None,
    Asked(Arc<Vec<Conflict>>),
    Answered(Vec<Resolution>),
}

#[derive(Debug, Default)]
pub struct OpControl {
    cancel: AtomicBool,
    pause: AtomicBool,
    question: Mutex<Question>,
    answered: Condvar,
}

impl OpControl {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        // Taking the lock closes the gap between the check and the wait in `ask`.
        let _guard = self.question.lock();
        self.answered.notify_all();
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn set_paused(&self, on: bool) {
        self.pause.store(on, Ordering::Release);
    }
    pub fn is_paused(&self) -> bool {
        self.pause.load(Ordering::Acquire)
    }
    /// Called by engines between chunks/items: blocks while paused; returns false once cancelled.
    pub fn checkpoint(&self) -> bool {
        while self.is_paused() && !self.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        !self.is_cancelled()
    }
    /// ENGINE, one thread at a time. Blocks until the user has decided about every conflict, in the same order.
    /// `None` = cancelled. `wake` tells the UI that there is something to show.
    pub fn ask(&self, conflicts: Vec<Conflict>, wake: &Wake) -> Option<Vec<Resolution>> {
        if conflicts.is_empty() {
            return Some(Vec::new());
        }
        *self.question.lock() = Question::Asked(Arc::new(conflicts));
        wake();
        let mut q = self.question.lock();
        loop {
            if self.is_cancelled() {
                *q = Question::None;
                return None;
            }
            if let Question::Answered(_) = &*q
                && let Question::Answered(answers) = std::mem::take(&mut *q)
            {
                return Some(answers);
            }
            self.answered.wait(&mut q);
        }
    }
    /// UI. Conflicts waiting for a decision.
    pub fn question(&self) -> Option<Arc<Vec<Conflict>>> {
        match &*self.question.lock() {
            Question::Asked(c) => Some(Arc::clone(c)),
            _ => None,
        }
    }
    /// UI. Decide; missing answers and impossible replacements become `Skip`, the choice that changes nothing.
    pub fn answer(&self, mut answers: Vec<Resolution>) {
        let mut q = self.question.lock();
        if let Question::Asked(conflicts) = &*q {
            answers.resize(conflicts.len(), Resolution::Skip);
            for (a, c) in answers.iter_mut().zip(conflicts.iter()) {
                if *a == Resolution::Replace && !c.can_replace() {
                    *a = Resolution::Skip;
                }
            }
            *q = Question::Answered(answers);
            self.answered.notify_all();
        }
    }
}

/// UI side of a running operation.
#[derive(Clone)]
pub struct OpHandle {
    pub progress: Arc<Mutex<OpProgress>>,
    pub control: Arc<OpControl>,
    /// Receives exactly one message, when the operation has finished.
    pub outcome: Receiver<OpOutcome>,
}

/// Called (from any thread) when progress changed or the operation finished; typically `ctx.request_repaint()`.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkpoint_blocks_while_paused_and_reports_cancellation() {
        let control = Arc::new(OpControl::default());
        assert!(control.checkpoint());
        control.set_paused(true);
        let worker = std::thread::spawn({
            let control = control.clone();
            move || control.checkpoint()
        });
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert!(!worker.is_finished());
        control.set_paused(false);
        assert!(worker.join().unwrap());
        control.set_paused(true);
        control.cancel();
        assert!(!control.checkpoint(), "cancelling must also end a pause");
    }
}

#[cfg(test)]
mod conflict_tests {
    use super::*;
    use std::time::Duration;

    fn side(is_dir: bool) -> ConflictSide {
        ConflictSide {
            path: "x".into(),
            is_dir,
            size: 1,
            modified: 1,
        }
    }
    fn conflicts() -> Vec<Conflict> {
        vec![
            Conflict {
                source: side(false),
                target: side(false),
            },
            Conflict {
                source: side(false),
                target: side(true),
            },
            Conflict {
                source: side(false),
                target: side(false),
            },
        ]
    }
    fn ask(control: &Arc<OpControl>) -> std::thread::JoinHandle<Option<Vec<Resolution>>> {
        let c = Arc::clone(control);
        let worker = std::thread::spawn(move || {
            let wake: Wake = Arc::new(|| {});
            c.ask(conflicts(), &wake)
        });
        while control.question().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        worker
    }

    #[test]
    fn answers_reach_the_engine_and_default_to_skip() {
        let control = Arc::new(OpControl::default());
        for _ in 0..2 {
            let worker = ask(&control);
            control.answer(vec![Resolution::Replace, Resolution::Replace]);
            let got = worker.join().unwrap().unwrap();
            // A folder is never replaced by a file, and an unanswered item is left alone.
            assert_eq!(
                got,
                [Resolution::Replace, Resolution::Skip, Resolution::Skip]
            );
            assert!(control.question().is_none());
        }
    }

    #[test]
    fn cancel_releases_a_waiting_engine() {
        let control = Arc::new(OpControl::default());
        let worker = ask(&control);
        control.cancel();
        assert_eq!(worker.join().unwrap(), None);
        assert!(control.question().is_none());
    }

    #[test]
    fn stray_answers_are_ignored() {
        let control = OpControl::default();
        control.answer(vec![Resolution::Replace]);
        assert!(control.question().is_none());
        let wake: Wake = Arc::new(|| {});
        assert_eq!(control.ask(Vec::new(), &wake), Some(Vec::new()));
    }
}
