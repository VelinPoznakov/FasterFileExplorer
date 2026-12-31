//! Writes an index file. What has not changed is taken from the one before.
use super::file::{Listing, Origin, Page, Writer, encode};
use super::{Changes, Journal, LISTINGS, MARKS, Snapshot, Store, is_elevated, locate};
use crate::list::{self, DirBuffer, Ids};
use crate::walk::{self, Visitor};
use crate::win::is_win32;
use fx_core::CancelToken;
use parking_lot::Mutex;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::ERROR_JOURNAL_ENTRY_DELETED;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};

/// Few, so that the drive is left to others.
const THREADS: usize = 4;

/// The name of a large file until it is complete.
pub(super) const UNFINISHED: &str = "unfinished";
pub(super) const UNFINISHED_MARKS: &str = "unfinished-changes";
pub(super) const LOCK: &str = "lock";

/// The thread asks the drive only when nobody else does, and yields the processor.
pub(crate) struct Quiet;

impl Quiet {
    /// `None` if the thread already is quiet, or cannot be.
    pub fn new() -> Option<Self> {
        // SAFETY: the pseudo handle of the current thread is always valid.
        let begun = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        // Not `then_some`: what it does not return is dropped, which ends it.
        begun.is_ok().then(|| Self)
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        // SAFETY: as above.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
}

/// A quiet thread is an ordinary one again as long as this exists: while others may have to wait for it.
pub(crate) struct Loud;

impl Loud {
    /// `None` if the thread is not quiet.
    pub fn new() -> Option<Self> {
        // SAFETY: as above.
        let ended = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        // As above.
        ended.is_ok().then(|| Self)
    }
}

impl Drop for Loud {
    fn drop(&mut self) {
        // SAFETY: as above.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
}

static PAUSES: AtomicUsize = AtomicUsize::new(0);
/// Folders that are open at this moment.
static READING: AtomicUsize = AtomicUsize::new(0);

/// As long as this exists, no folders are read for the index of this window: nobody can rename a folder while one of those
/// below it is open.
#[derive(Debug)]
pub struct Pause(());

/// Waits until those just being read are closed, which takes a moment at most.
pub fn pause() -> Pause {
    PAUSES.fetch_add(1, Ordering::SeqCst);
    let start = Instant::now();
    while READING.load(Ordering::SeqCst) > 0 && start.elapsed() < Duration::from_millis(50) {
        std::thread::sleep(Duration::from_millis(1));
    }
    Pause(())
}

impl Drop for Pause {
    fn drop(&mut self) {
        PAUSES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether somebody is waiting for us to close what is open.
pub(crate) fn is_paused() -> bool {
    PAUSES.load(Ordering::SeqCst) > 0
}

pub(crate) struct Reading;

impl Reading {
    /// `None` if `stopped` while waiting.
    pub fn new(stopped: impl Fn() -> bool) -> Option<Self> {
        loop {
            READING.fetch_add(1, Ordering::SeqCst);
            let reading = Self;
            if PAUSES.load(Ordering::SeqCst) == 0 {
                return Some(reading);
            }
            drop(reading);
            if stopped() {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        READING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 100 ns since 1601.
pub(crate) fn now() -> u64 {
    const TO_1970: Duration = Duration::from_secs(11_644_473_600);
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    ((since.unwrap_or_default() + TO_1970).as_nanos() / 100) as u64
}

struct Builder<'a> {
    base: Option<&'a Snapshot>,
    writer: Writer,
    failed: Mutex<Option<io::Error>>,
    cancel: &'a CancelToken,
    quiet: bool,
}

struct Local {
    buffer: DirBuffer,
    listing: Listing,
    scratch: Vec<u8>,
    page: Page,
    _quiet: Option<Quiet>,
}

impl Builder<'_> {
    fn send(&self, page: &mut Page) {
        if let Err(e) = self.writer.write(page) {
            self.failed.lock().get_or_insert(e);
        }
    }
}

impl Visitor for Builder<'_> {
    /// A folder and its number.
    type Task = (PathBuf, u64);
    type Local = Local;

    fn local(&self) -> Local {
        Local {
            buffer: DirBuffer::new(),
            listing: Listing::default(),
            scratch: Vec::new(),
            page: Page::default(),
            _quiet: self.quiet.then(Quiet::new).flatten(),
        }
    }

    fn run(
        &self,
        (dir, id): Self::Task,
        local: &mut Local,
        spawn: &mut dyn FnMut(&mut Vec<Self::Task>),
    ) {
        let Local {
            buffer,
            listing,
            scratch,
            page,
            ..
        } = local;
        let mut below = Vec::new();
        let mut enter = |item: &list::RawEntry| {
            if item.is_dir() && !item.is_link() && item.id != 0 {
                below.push((list::child(&dir, &item.os_name()), item.id));
            }
        };
        let known = self.base.and_then(|b| b.listing(id, scratch));
        if let Some(known) = known.filter(|known| listing.decode(known)) {
            page.add(id, |out| {
                out.extend(known);
                true
            });
            listing.items().for_each(|item| enter(&item));
        } else {
            // A folder that cannot be read is left out, so whoever needs it will find out why.
            page.add(id, |out| {
                let Some(_reading) = Reading::new(|| self.stopped()) else {
                    return false;
                };
                let mut each = |chunk: list::Chunk| {
                    for item in chunk {
                        encode(out, &item);
                        enter(&item);
                    }
                };
                list::enumerate_with(&dir, Ids::Of(id), buffer, &|| self.stopped(), &mut each)
                    .is_ok()
                    && !self.stopped()
            });
        }
        spawn(&mut below);
        if page.is_full() {
            self.send(page);
        }
    }

    fn flush(&self, local: &mut Local) {
        self.send(&mut local.page);
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || self.failed.lock().is_some()
    }
}

/// Only one program at a time writes index files. Not without their folder: see `keeper::forget`.
pub(super) struct Turn(#[expect(dead_code, reason = "holds the lock")] File);

impl Store {
    pub(super) fn turn(&self) -> Option<Turn> {
        let file = File::create(self.dir.join(LOCK)).ok()?;
        file.try_lock().is_ok().then_some(Turn(file))
    }

    /// Write new files for everything below `root`. Afterwards call `tidy`. `base`: what may be taken from the last one.
    pub(super) fn build(
        &self,
        root: &Path,
        base: Option<&Snapshot>,
        quiet: bool,
        cancel: &CancelToken,
        turn: &Turn,
    ) -> io::Result<Origin> {
        let place = locate(root).ok_or(io::ErrorKind::Unsupported)?;
        let base = base.filter(|b| b.index.origin.root == place.id);
        // Before any folder is read.
        let mut journal = Journal::open(root)?;
        let written = now();
        let (origin, mut changes) = match base {
            // What is taken from there is true for that moment, and what is read now is read later.
            Some(base) => (
                Origin {
                    written,
                    ..base.index.origin
                },
                Changes {
                    changed: Arc::default(),
                    ..base.changes.clone()
                },
            ),
            None => {
                // Only to find out which files are being written.
                let mut attempts = 0;
                let before = loop {
                    let mut before = Changes {
                        next: journal.first,
                        ..Changes::default()
                    };
                    match before.follow(&journal, journal.id) {
                        Ok(()) => break before,
                        // While much is written to the drive, the beginning of the list goes at any moment.
                        Err(e) if attempts < 10 && is_win32(&e, &[ERROR_JOURNAL_ENTRY_DELETED]) => {
                            attempts += 1;
                            journal = Journal::open(root)?;
                        }
                        Err(e) => return Err(e),
                    }
                };
                let origin = Origin {
                    volume: place.volume,
                    root: place.id,
                    journal: journal.id,
                    written,
                    begun: written,
                    elevated: is_elevated(),
                };
                (
                    origin,
                    Changes {
                        changed: Arc::default(),
                        ..before
                    },
                )
            }
        };
        drop(journal);
        // Nobody else is writing: this is from a program that has ended too early.
        let unfinished = self.dir.join(UNFINISHED);
        let _ = std::fs::remove_file(&unfinished);
        // Also ends the walk when changes are lost.
        let cancel_walk = CancelToken::new();
        let builder = Builder {
            base,
            writer: Writer::new(File::create(&unfinished)?)?,
            failed: Mutex::default(),
            cancel: &cancel_walk,
            quiet,
        };
        let followed = std::thread::scope(|scope| {
            let walk = scope
                .spawn(|| walk::run_on(&builder, vec![(root.to_path_buf(), place.id)], THREADS));
            // The list of changes may not reach back to the beginning at the end.
            let mut pause = Duration::from_millis(1);
            let mut result = Ok(());
            while !walk.is_finished() {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(500));
                result =
                    result.and_then(|()| changes.follow(&Journal::open(root)?, origin.journal));
                if result.is_err() || cancel.is_cancelled() {
                    cancel_walk.cancel();
                }
            }
            result
        });
        let result = match builder.failed.into_inner() {
            Some(e) => Err(e),
            None if cancel.is_cancelled() => Err(io::ErrorKind::Interrupted.into()),
            None => followed,
        };
        let path = self.path(&origin, LISTINGS);
        let result = result
            .and_then(|()| builder.writer.finish(origin))
            .and_then(|()| self.save(&origin, &changes, turn))
            .and_then(|()| std::fs::rename(&unfinished, &path));
        if let Err(e) = result {
            let _ = std::fs::remove_file(&unfinished);
            let _ = std::fs::remove_file(path.with_extension(MARKS));
            return Err(e);
        }
        Ok(origin)
    }

    /// Write down what has changed, for the next start and for other windows.
    pub(super) fn save(&self, origin: &Origin, changes: &Changes, _turn: &Turn) -> io::Result<()> {
        let new = self.dir.join(UNFINISHED_MARKS);
        std::fs::write(&new, changes.marks(origin).to_bytes())?;
        std::fs::rename(&new, self.path(origin, MARKS))
    }

    /// Delete the files for this drive that `best` replaces. One that is still in use by another window stays until the
    /// next time.
    pub(super) fn tidy(&self, best: &Origin) {
        let state = self.state(best.volume);
        let old = state.lock().0.take_if(|(i, _)| i.origin != *best);
        drop(old);
        for path in self.files(best.volume) {
            if path != self.path(best, LISTINGS) && std::fs::remove_file(&path).is_ok() {
                let _ = std::fs::remove_file(path.with_extension(MARKS));
            }
        }
    }
}
