//! Parallel processing of a growing set of tasks (folders to visit, files to read) on private threads. The global rayon
//! pool is deliberately not used: blocking disk or network calls there would stall every other user of it.
use crate::read::without_downloads;
use parking_lot::{Condvar, Mutex};
use std::thread::Scope;
use std::time::Duration;

pub(crate) trait Visitor: Sync {
    type Task: Send;
    /// Per-thread state.
    type Local;

    fn local(&self) -> Self::Local;
    /// Process one task; more tasks go to `spawn`, which drains the vector.
    fn run(
        &self,
        task: Self::Task,
        local: &mut Self::Local,
        spawn: &mut dyn FnMut(&mut Vec<Self::Task>),
    );
    /// The thread is about to wait or to end: publish what `local` still holds.
    fn flush(&self, local: &mut Self::Local);
    fn stopped(&self) -> bool;
}

struct State<T> {
    /// Last in, first out: depth first keeps the number of waiting tasks small.
    tasks: Vec<T>,
    running: usize,
    idle: usize,
    threads: usize,
    panicked: bool,
}

struct Pool<'a, V: Visitor> {
    visitor: &'a V,
    state: Mutex<State<V::Task>>,
    changed: Condvar,
    max_threads: usize,
}

/// Run `tasks` and everything they spawn. The calling thread takes part; helpers are started only when there is enough
/// work. Returns when all is done or soon after `stopped()`.
pub(crate) fn run<V: Visitor>(visitor: &V, tasks: Vec<V::Task>) {
    let max_threads = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(2, 16);
    run_on(visitor, tasks, max_threads);
}

/// The same on at most `max_threads` threads.
pub(crate) fn run_on<V: Visitor>(visitor: &V, tasks: Vec<V::Task>, max_threads: usize) {
    let pool = Pool {
        visitor,
        state: Mutex::new(State {
            tasks,
            running: 0,
            idle: 0,
            threads: 1,
            panicked: false,
        }),
        changed: Condvar::new(),
        max_threads,
    };
    std::thread::scope(|scope| pool.work(scope));
}

/// Marks a task as finished even when it panics, so that the other threads do not wait for it forever.
struct Running<'p, 'a, V: Visitor>(&'p Pool<'a, V>);

impl<V: Visitor> Drop for Running<'_, '_, V> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.running -= 1;
        state.panicked |= std::thread::panicking();
        if state.panicked || (state.running == 0 && state.tasks.is_empty()) {
            self.0.changed.notify_all();
        }
    }
}

impl<V: Visitor> Pool<'_, V> {
    fn work<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>) {
        let mut local = self.visitor.local();
        while let Some(task) = self.next(&mut local) {
            let _running = Running(self);
            without_downloads(|| {
                self.visitor
                    .run(task, &mut local, &mut |tasks| self.push(scope, tasks));
            });
        }
        self.visitor.flush(&mut local);
    }

    fn next(&self, local: &mut V::Local) -> Option<V::Task> {
        let mut flushed = false;
        let mut state = self.state.lock();
        loop {
            if state.panicked || self.visitor.stopped() {
                return None;
            }
            if let Some(task) = state.tasks.pop() {
                state.running += 1;
                return Some(task);
            }
            if state.running == 0 {
                return None;
            }
            if !flushed {
                drop(state);
                self.visitor.flush(local);
                flushed = true;
                state = self.state.lock();
                continue;
            }
            state.idle += 1;
            // The timeout is for `stopped()`, which nobody announces.
            self.changed.wait_for(&mut state, Duration::from_millis(20));
            state.idle -= 1;
        }
    }

    fn push<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>, tasks: &mut Vec<V::Task>) {
        if tasks.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        let added = tasks.len();
        state.tasks.append(tasks);
        for _ in 0..added.min(state.idle) {
            self.changed.notify_one();
        }
        // One waiting task is left to the thread that pushed it.
        if state.idle == 0 && state.tasks.len() > 1 && state.threads < self.max_threads {
            state.threads += 1;
            drop(state);
            if std::thread::Builder::new()
                .name("fx-walk".into())
                .spawn_scoped(scope, || {
                    yield_to_other_programs();
                    self.work(scope)
                })
                .is_err()
            {
                self.state.lock().threads -= 1;
            }
        }
    }
}

/// Helpers use idle processor time only, so that a search or a size calculation over a whole drive does not slow down
/// whatever else is running. The calling thread keeps its priority, so the walk always makes progress.
#[cfg(windows)]
fn yield_to_other_programs() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: the pseudo handle of the current thread is always valid.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

#[cfg(target_os = "macos")]
use crate::mac::yield_to_other_programs;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    /// Every task n spawns the tasks 2n+1 and 2n+2 up to a limit.
    struct Tree {
        limit: u64,
        sum: AtomicU64,
        stop: AtomicBool,
        panic_at: Option<u64>,
    }

    impl Visitor for Tree {
        type Task = u64;
        type Local = u64;
        fn local(&self) -> u64 {
            0
        }
        fn run(&self, n: u64, local: &mut u64, spawn: &mut dyn FnMut(&mut Vec<u64>)) {
            assert_ne!(Some(n), self.panic_at, "expected by the test");
            *local = local.wrapping_add(n);
            spawn(
                &mut [2 * n + 1, 2 * n + 2]
                    .into_iter()
                    .filter(|&c| c < self.limit)
                    .collect(),
            );
        }
        fn flush(&self, local: &mut u64) {
            self.sum.fetch_add(std::mem::take(local), Ordering::Relaxed);
        }
        fn stopped(&self) -> bool {
            self.stop.load(Ordering::Relaxed)
        }
    }

    fn tree(limit: u64, panic_at: Option<u64>) -> Tree {
        Tree {
            limit,
            sum: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            panic_at,
        }
    }

    #[test]
    fn processes_every_task_once() {
        for limit in [1, 2, 3, 1000, 100_000] {
            let t = tree(limit, None);
            run(&t, vec![0]);
            assert_eq!(t.sum.into_inner(), limit * (limit - 1) / 2);
        }
        run(&tree(1, None), Vec::new());
    }

    #[test]
    fn stops_early_and_propagates_panics() {
        let t = tree(u64::MAX / 4, None);
        std::thread::scope(|s| {
            s.spawn(|| run(&t, vec![0]));
            std::thread::sleep(Duration::from_millis(5));
            t.stop.store(true, Ordering::Relaxed);
        });
        let t = tree(100_000, Some(777));
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&t, vec![0]))).is_err()
        );
    }
}
