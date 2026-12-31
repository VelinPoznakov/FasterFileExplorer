//! A few threads working through a list, with progress, pause and cancel.
use super::sink::Shared;
use crate::util::pump_pending;
use parking_lot::Mutex;
use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// So many folders are read before what is in them is looked at. They may stay open until then.
pub const READ_AT_ONCE: usize = 256;

pub struct Crew<'a> {
    shared: &'a Shared,
    /// Watched by the system while it copies a file: non-zero = stop. Also set to give up without the user's doing.
    pub stop: AtomicI32,
    done: AtomicU64,
    total: AtomicU64,
    in_bytes: bool,
    latest: Mutex<OsString>,
}

impl<'a> Crew<'a> {
    pub fn new(shared: &'a Shared, total: u64, in_bytes: bool) -> Self {
        let crew = Self {
            shared,
            stop: AtomicI32::new(0),
            done: AtomicU64::new(0),
            total: AtomicU64::new(total),
            in_bytes,
            latest: Mutex::default(),
        };
        crew.show();
        crew
    }

    pub fn starting(&self, name: &OsStr) {
        // Only for display: whoever cannot get the lock at once is not shown.
        if let Some(mut latest) = self.latest.try_lock() {
            latest.clear();
            latest.push(name);
        }
    }
    pub fn add(&self, amount: u64) {
        self.done.fetch_add(amount, Ordering::Relaxed);
    }
    /// There is more to do than was thought at first.
    pub fn expect(&self, amount: u64) {
        self.total.fetch_add(amount, Ordering::Relaxed);
    }
    pub fn take_back(&self, amount: u64) {
        self.done.fetch_sub(amount, Ordering::Relaxed);
    }

    /// Waits while paused. False = stop.
    pub fn go_on(&self) -> bool {
        #[cfg(test)]
        self.shared.note_pause();
        self.shared.control().checkpoint() && self.stop.load(Ordering::Relaxed) == 0
    }

    fn show(&self) {
        let name = self.latest.lock().clone();
        let name = (!name.is_empty()).then_some(&*name);
        self.shared.show(
            name,
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
            self.in_bytes,
        );
    }

    /// Calls `work` for everything `next` returns, on up to `threads` threads. Returns when all are done or stopped.
    pub fn run<T>(
        &self,
        threads: usize,
        next: impl Fn() -> Option<T> + Sync,
        work: impl Fn(T) + Sync,
    ) {
        let active = AtomicUsize::new(0);
        let waiting = std::thread::current();
        let labour = || {
            let _sign_off = SignOff {
                active: &active,
                waiting: &waiting,
            };
            while self.go_on() {
                let Some(item) = next() else { return };
                work(item);
            }
        };
        std::thread::scope(|scope| {
            for _ in 0..threads.max(1) {
                active.fetch_add(1, Ordering::AcqRel);
                let builder = std::thread::Builder::new().name("fx-copy".into());
                if builder.spawn_scoped(scope, labour).is_err() {
                    active.fetch_sub(1, Ordering::AcqRel);
                }
            }
            // Not a single one could be started. Nothing may be left undone without a word.
            if active.load(Ordering::Acquire) == 0 {
                active.fetch_add(1, Ordering::AcqRel);
                labour();
            }
            while active.load(Ordering::Acquire) > 0 {
                std::thread::park_timeout(Duration::from_millis(15));
                if self.shared.control().is_cancelled() {
                    self.stop.store(1, Ordering::Relaxed);
                }
                // This thread owns (hidden) windows, so it has to stay responsive.
                pump_pending();
                self.show();
            }
        });
        self.show();
    }

    /// `work` for folders that have to be read before anything is done with what is in them. `None`: stopped before that.
    pub fn read<T: Send>(
        &self,
        threads: usize,
        count: usize,
        work: impl Fn(usize) -> T + Sync,
    ) -> Vec<Option<T>> {
        /// Starting threads takes as long as reading a few folders.
        const FEW: usize = 6;
        let results: Vec<_> = (0..count).map(|_| Mutex::new(None)).collect();
        let read = |i: usize| *results[i].lock() = Some(work(i));
        if count < FEW {
            (0..count).take_while(|_| self.go_on()).for_each(read);
        } else {
            self.each_apart(threads, count, read);
        }
        results.into_iter().map(Mutex::into_inner).collect()
    }

    /// `work` for every index below `count`.
    pub fn each(&self, threads: usize, count: usize, work: impl Fn(usize) + Sync) {
        if count <= 2 {
            (0..count).take_while(|_| self.go_on()).for_each(work);
            return;
        }
        self.each_apart(threads, count, work);
    }

    /// Same for work that can take long even for a single item: this thread only shows how it is getting on.
    pub fn each_apart(&self, threads: usize, count: usize, work: impl Fn(usize) + Sync) {
        let index = AtomicUsize::new(0);
        let next = || Some(index.fetch_add(1, Ordering::Relaxed)).filter(|i| *i < count);
        self.run(threads.min(count), next, work);
    }
}

/// Signs a worker off, also after a panic.
struct SignOff<'a> {
    active: &'a AtomicUsize,
    waiting: &'a std::thread::Thread,
}
impl Drop for SignOff<'_> {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
        self.waiting.unpark();
    }
}
