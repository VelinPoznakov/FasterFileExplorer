//! Keeps the index files up to date while the app is running.
use super::build::{LOCK, Quiet, UNFINISHED, UNFINISHED_MARKS, now};
use super::{Journal, LISTINGS, MARKS, Snapshot, Store, locate};
use fx_core::CancelToken;
use parking_lot::{Condvar, Mutex};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::core::HSTRING;

/// The start of the app comes first.
const FIRST: Duration = Duration::from_secs(10);
/// The list of changes is limited, so it has to be read before the oldest ones are dropped: how often depends on how much
/// is going on. Looking whether there is anything new takes some microseconds.
const OFTEN: Duration = Duration::from_secs(1);
const SELDOM: Duration = Duration::from_secs(30);
/// Between two large files for a drive.
const REST: Duration = Duration::from_secs(60 * 60);
/// So many folders are read from the drive without anybody noticing.
const FEW: usize = 5000;
/// After that everything is read anew. In 100 ns.
const MAX_AGE: u64 = 7 * 24 * 60 * 60 * 10_000_000;
const FORGOTTEN: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Free space that has to be left for others.
const ROOM: u64 = 2 << 30;

struct Keeper {
    store: Arc<Store>,
    cancel: CancelToken,
    /// Signalled together with `cancel`.
    bell: Arc<(Mutex<()>, Condvar)>,
    thread: JoinHandle<()>,
}

static KEEPER: Mutex<Option<Keeper>> = Mutex::new(None);

pub(super) fn store() -> Option<Arc<Store>> {
    KEEPER.lock().as_ref().map(|k| k.store.clone())
}

/// From now on searches use the index in `dir`, which is kept up to date in the background.
pub fn start(dir: PathBuf) {
    let mut keeper = KEEPER.lock();
    // The files of the user are not to be written with the rights of an administrator.
    if super::is_elevated() || keeper.as_ref().is_some_and(|k| !k.thread.is_finished()) {
        return;
    }
    let store = Arc::new(Store::new(dir));
    let cancel = CancelToken::new();
    let bell = Arc::new((Mutex::new(()), Condvar::new()));
    let work = {
        let (store, cancel, bell) = (store.clone(), cancel.clone(), bell.clone());
        move || keep(&store, &cancel, &bell, FIRST, &drives)
    };
    let thread = std::thread::Builder::new().name("fx-index".into());
    if let Ok(thread) = thread.spawn(work) {
        *keeper = Some(Keeper {
            store,
            cancel,
            bell,
            thread,
        });
    }
}

/// Searches read every folder again. A file being written is given up, which can take a moment.
pub fn stop() {
    let Some(keeper) = KEEPER.lock().take() else {
        return;
    };
    keeper.cancel.cancel();
    {
        // Under the lock, so that it cannot come between looking and waiting.
        let _look = keeper.bell.0.lock();
        keeper.bell.1.notify_all();
    }
    let _ = keeper.thread.join();
}

/// Delete the index files and their folder. Other windows notice that it is gone, and give up as well.
pub fn forget(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let ours = path
            .extension()
            .is_some_and(|e| e == LISTINGS || e == MARKS);
        if ours
            || [UNFINISHED, UNFINISHED_MARKS, LOCK]
                .map(|n| path.ends_with(n))
                .contains(&true)
        {
            let _ = std::fs::remove_file(path);
        }
    }
    // Only if it is empty.
    let _ = std::fs::remove_dir(dir);
}

/// Files of drives that have not been here for a long time.
fn discard_old(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        // The small one is written every now and then.
        let used = [MARKS, LISTINGS].map(|e| path.with_extension(e).metadata());
        let used = used.into_iter().flatten().filter_map(|m| m.modified().ok());
        if path
            .extension()
            .is_some_and(|e| e == LISTINGS || e == MARKS)
            && used.max().and_then(|at| at.elapsed().ok()) > Some(FORGOTTEN)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// `drives`: the folders to keep an index for.
fn keep(
    store: &Store,
    cancel: &CancelToken,
    (look, bell): &(Mutex<()>, Condvar),
    first: Duration,
    drives: &dyn Fn() -> Vec<PathBuf>,
) {
    let _quiet = Quiet::new();
    let _ = std::fs::create_dir_all(&store.dir);
    discard_old(&store.dir);
    let mut wait = first;
    let mut kept: Vec<Kept> = Vec::new();
    loop {
        {
            let mut look = look.lock();
            if !cancel.is_cancelled() {
                bell.wait_for(&mut look, wait);
            }
        }
        // Without the folder: switched off in another window.
        if cancel.is_cancelled() || !store.dir.is_dir() {
            return;
        }
        wait = SELDOM;
        for root in drives() {
            let at = kept.iter().position(|k| k.root == root);
            let at = at.unwrap_or_else(|| {
                kept.push(Kept::new(root));
                kept.len() - 1
            });
            wait = wait.min(kept[at].maintain(store, cancel).unwrap_or(SELDOM));
        }
    }
}

/// Roots of the drives in this computer.
fn drives() -> Vec<PathBuf> {
    // SAFETY: no arguments; then a valid string.
    let present = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| present & 1 << i != 0)
        .map(|i| format!("{}:\\", char::from(b'A' + i)))
        .filter(|root| unsafe { GetDriveTypeW(&HSTRING::from(root)) } == super::DRIVE_FIXED)
        .map(PathBuf::from)
        .collect()
}

/// What to do about the index of a drive.
#[derive(Debug, PartialEq, Eq)]
enum Need {
    Nothing,
    /// Read what has changed.
    Refresh,
    /// Read everything.
    Anew,
}

fn need(known: Option<&Snapshot>, now: u64) -> Need {
    let Some(known) = known else {
        return Need::Anew;
    };
    // Also after the clock was set back.
    if now.wrapping_sub(known.index.origin.begun) > MAX_AGE {
        return Need::Anew;
    }
    if known.changes.changed.len() > FEW.max(known.index.folders() / 20) {
        return Need::Refresh;
    }
    Need::Nothing
}

/// When to look again, so that nothing is dropped from the list of changes in between: it holds `window`, and `new` of that
/// has come in `time`.
fn pause(window: i64, new: i64, time: Duration) -> Duration {
    // Things can get busier all of a sudden.
    let speed = new.max(1) as f64 / time.as_secs_f64().max(0.001);
    Duration::from_secs_f64((window.max(0) as f64 / 8.0 / speed).min(1e6)).clamp(OFTEN, SELDOM)
}

/// One drive.
struct Kept {
    root: PathBuf,
    /// When the last large file was begun, or tried.
    built: Option<Instant>,
    /// Position in the list of changes, and when that was.
    seen: Option<(i64, Instant)>,
    /// The position in the small file.
    saved: i64,
}

impl Kept {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            built: None,
            seen: None,
            saved: 0,
        }
    }

    /// Returns when to come back, if there is anything to do for this drive at all.
    fn maintain(&mut self, store: &Store, cancel: &CancelToken) -> Option<Duration> {
        let place = locate(&self.root)?;
        let known = store.snapshot(place.volume, &self.root);
        let journal = Journal::open(&self.root).ok()?;
        let window = journal.next - journal.first;
        let now_seen = (journal.next, Instant::now());
        drop(journal);
        let before = self.seen.replace(now_seen);
        let wait = before.map_or(OFTEN, |(at, when)| {
            pause(window, now_seen.0 - at, now_seen.1 - when)
        });

        let need = need(known.as_ref(), now());
        let rested = self.built.is_none_or(|at| at.elapsed() >= REST);
        if need != Need::Nothing && rested && !is_saving_power() && has_room(&store.dir)
            // Otherwise another window is at it.
            && let Some(turn) = store.turn()
        {
            self.built = Some(Instant::now());
            let base = known.as_ref().filter(|_| need == Need::Refresh);
            let built = store.build(&self.root, base, true, cancel, &turn);
            // Windows does not delete files that are in use, not even by us.
            drop(known);
            if let Ok(origin) = built {
                store.tidy(&origin);
            }
            self.seen = None;
            return Some(OFTEN);
        }
        if let Some(known) = known
            && (known.changes.next - self.saved).abs() > window / 8
            && let Some(turn) = store.turn()
            && store
                .save(&known.index.origin, &known.changes, &turn)
                .is_ok()
        {
            self.saved = known.changes.next;
        }
        Some(wait)
    }
}

pub(crate) fn is_saving_power() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: valid out pointer.
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.SystemStatusFlag == 1
}

/// How many bytes are free. None at all if that cannot be found out.
pub(crate) fn free(dir: &Path) -> u64 {
    let mut free = 0;
    // SAFETY: a valid string and out pointer.
    let asked = unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) };
    asked.map_or(0, |()| free)
}

fn has_room(dir: &Path) -> bool {
    free(dir) > ROOM
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a computer that has never had an index, up to the moment it is switched off in another window.
    #[test]
    fn from_the_first_start_to_the_end() {
        if is_saving_power() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        let dir = t.path().join("app").join("index");
        let store = Store::new(dir.clone());
        let cancel = CancelToken::new();
        let bell = Default::default();
        let volume = locate(&root).unwrap().volume;
        std::thread::scope(|scope| {
            let keeper = scope.spawn(|| {
                keep(&store, &cancel, &bell, Duration::ZERO, &|| {
                    vec![root.clone()]
                });
            });
            // Only against real hangs: the keeper lets everybody else go first, and waits while all processors are busy.
            let start = Instant::now();
            while store.files(volume).is_empty() && start.elapsed() < Duration::from_secs(300) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let known = store.snapshot(volume, &root).map(|s| s.index.folders());
            std::fs::write(dir.join("not ours"), "").unwrap();
            forget(&dir);
            assert!(dir.is_dir());
            std::fs::remove_file(dir.join("not ours")).unwrap();
            forget(&dir);
            let gone = !dir.exists();
            while !keeper.is_finished() && start.elapsed() < Duration::from_secs(600) {
                bell.1.notify_all();
                std::thread::sleep(Duration::from_millis(5));
            }
            let gave_up = keeper.is_finished();
            cancel.cancel();
            bell.1.notify_all();
            assert_eq!(known, Some(3));
            assert!(gone && gave_up && !dir.exists());
        });
    }

    #[test]
    fn looks_more_often_when_more_is_going_on() {
        let second = Duration::from_secs(1);
        assert_eq!(pause(32 << 20, 0, second), SELDOM);
        assert_eq!(pause(32 << 20, 1 << 10, second), SELDOM);
        assert_eq!(pause(32 << 20, 500 << 10, second).as_secs(), 8);
        assert_eq!(pause(32 << 20, 100 << 20, second), OFTEN);
        assert_eq!(pause(0, 0, Duration::ZERO), OFTEN);
    }
}
