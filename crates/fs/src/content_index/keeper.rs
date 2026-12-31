//! Keeps the index files up to date while the app is running.
use super::build::{LOCK, UNFINISHED, need, rest};
use super::system::{self, Quiet};
use super::{Folder, INDEX, Identity, Store};
use fx_core::CancelToken;
use parking_lot::{Condvar, Mutex};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often to look whether there is anything to do.
const PAUSE: Duration = Duration::from_secs(30);

type Bell = (Mutex<()>, Condvar);

struct Keeper {
    store: Arc<Store>,
    cancel: CancelToken,
    /// Signalled together with `cancel`.
    bell: Arc<Bell>,
    thread: JoinHandle<()>,
}

static KEEPER: Mutex<Option<Keeper>> = Mutex::new(None);

pub(super) fn store() -> Option<Arc<Store>> {
    KEEPER.lock().as_ref().map(|k| k.store.clone())
}

/// From now on searches use the index in `dir`, which is kept up to date in the background for these folders. The work
/// begins after `first`. If there is one for other folders, `stop` it first.
pub fn start(dir: PathBuf, folders: Vec<PathBuf>, first: Duration) {
    let mut keeper = KEEPER.lock();
    // The files of the user are not to be written with the rights of an administrator.
    if system::is_elevated() || keeper.as_ref().is_some_and(|k| !k.thread.is_finished()) {
        return;
    }
    let store = Arc::new(Store::new(dir, folders));
    let cancel = CancelToken::new();
    let bell = Arc::new(Bell::default());
    let work = {
        let (store, cancel, bell) = (store.clone(), cancel.clone(), bell.clone());
        move || keep(&store, &cancel, &bell, first)
    };
    let thread = std::thread::Builder::new().name("fx-text-index".into());
    if let Ok(thread) = thread.spawn(work) {
        *keeper = Some(Keeper {
            store,
            cancel,
            bell,
            thread,
        });
    }
}

/// Searches read every file again. An index being made is given up, which can take a moment.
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

fn is_ours(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == INDEX)
        || path.ends_with(UNFINISHED)
        || path.ends_with(LOCK)
}

/// Delete the index files and their folder. Other windows notice that it is gone, and give up as well.
pub fn forget(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if is_ours(&entry.path()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    // Only if it is empty.
    let _ = std::fs::remove_dir(dir);
}

/// What there is for a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing yet.
    Waiting,
    /// An index is being made, and so many files have been looked at.
    Working { files: u64 },
    /// So many files are in it. `bytes`: its size.
    Ready { files: u64, bytes: u64 },
    /// It is not there, or on a drive that cannot have an index.
    Impossible,
}

/// `None` for a folder that is not kept. Does not look at the drive.
pub fn status(folder: &Path) -> Option<Status> {
    let store = store()?;
    let folder = store.folders.iter().find(|f| f.path == folder)?;
    let status = *folder.status.lock();
    Some(match status {
        Status::Working { .. } => Status::Working {
            files: folder.done.load(Ordering::Relaxed),
        },
        other => other,
    })
}

/// When the last index of a folder was made, and how long it is good enough.
#[derive(Default)]
struct Kept {
    rests_until: Option<Instant>,
    /// There has been a file.
    had_one: bool,
}

fn keep(store: &Store, cancel: &CancelToken, (look, bell): &Bell, first: Duration) {
    let _quiet = Quiet::new();
    let _ = std::fs::create_dir_all(&store.dir);
    store.discard_others();
    let mut kept: Vec<Kept> = store.folders.iter().map(|_| Kept::default()).collect();
    let mut wait = first;
    loop {
        {
            let mut look = look.lock();
            if !cancel.is_cancelled() {
                bell.wait_for(&mut look, wait);
            }
        }
        wait = PAUSE;
        for (folder, kept) in store.folders.iter().zip(&mut kept) {
            // Without the folder: switched off in another window.
            if cancel.is_cancelled() || !store.dir.is_dir() {
                return;
            }
            store.maintain(folder, kept, cancel);
        }
    }
}

impl Store {
    /// Delete the files for folders that have been taken from the list. Those that are not there at the moment, such as
    /// one on a drive that is not connected, are lost with them and made again.
    fn discard_others(&self) {
        let places = self.folders.iter().filter_map(|f| system::place(&f.path));
        let ours: Vec<PathBuf> = places.map(|p| self.path(p)).collect();
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == INDEX) && !ours.contains(&path) {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn maintain(&self, folder: &Folder, kept: &mut Kept, cancel: &CancelToken) {
        let Some(place) = system::place(&folder.path) else {
            *folder.status.lock() = Status::Impossible;
            return;
        };
        let is_there = self.path(place).is_file();
        // Taken from the list in another window.
        if kept.had_one && !is_there {
            return;
        }
        kept.had_one = is_there;
        self.look(folder, place, cancel);
        let Ok((_, first, next)) = system::position(&folder.path) else {
            // The list of changes has been switched off for this drive.
            *folder.status.lock() = Status::Impossible;
            return;
        };
        let need = need(folder.state.lock().as_ref(), (first, next), system::now());
        let Some(trust) = need else { return };
        if kept.rests_until.is_some_and(|at| Instant::now() < at)
            || system::is_saving_power()
            || !system::has_room(&self.dir)
        {
            return;
        }
        // Otherwise another window is at it.
        let Some(turn) = self.turn() else { return };
        folder.done.store(0, Ordering::Relaxed);
        *folder.status.lock() = Status::Working { files: 0 };
        let begun = Instant::now();
        let built = self.build(folder, trust, cancel, &turn);
        kept.had_one |= built.is_ok();
        kept.rests_until = Some(Instant::now() + rest(begun.elapsed()));
        self.look(folder, place, cancel);
    }

    /// Brings what is known about a folder up to date.
    fn look(&self, folder: &Folder, place: Identity, cancel: &CancelToken) {
        let _ = self.current(folder, place, &|| cancel.is_cancelled());
        let state = folder.state.lock();
        *folder.status.lock() = state.as_ref().map_or(Status::Waiting, |s| Status::Ready {
            files: s.header.files,
            bytes: s.len,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From the first start up to the moment it is switched off in another window.
    #[test]
    fn from_the_first_start_to_the_end() {
        if system::is_saving_power() || system::is_elevated() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/b"), "some words").unwrap();
        let dir = t.path().join("app").join("index");
        std::fs::create_dir_all(&dir).unwrap();
        // Of a folder that is not on the list any more.
        let old = dir
            .join("0000000000000001-0000000000000002")
            .with_extension(INDEX);
        std::fs::write(&old, "old").unwrap();
        let store = Store::new(dir.clone(), vec![root.clone(), t.path().join("missing")]);
        let cancel = CancelToken::new();
        let bell = Bell::default();
        std::thread::scope(|scope| {
            let keeper = scope.spawn(|| keep(&store, &cancel, &bell, Duration::ZERO));
            let start = Instant::now();
            let path = store.path(system::place(&root).unwrap());
            while !path.exists() && start.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let (made, old_gone) = (path.exists(), !old.exists());
            std::fs::write(dir.join("not ours"), "").unwrap();
            forget(&dir);
            let left = std::fs::read_dir(&dir).unwrap().count();
            std::fs::remove_file(dir.join("not ours")).unwrap();
            forget(&dir);
            let gone = !dir.exists();
            while !keeper.is_finished() && start.elapsed() < Duration::from_secs(60) {
                bell.1.notify_all();
                std::thread::sleep(Duration::from_millis(5));
            }
            let gave_up = keeper.is_finished();
            cancel.cancel();
            bell.1.notify_all();
            assert!(made && old_gone && gone && gave_up && !dir.exists());
            assert_eq!(left, 1);
        });
    }
}
