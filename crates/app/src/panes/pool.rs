//! Threads for blocking work. They are reused, and vanish when there has been nothing to do for a while. The rayon pool is
//! reserved for sorting: there, one dead network drive would hold up everything.
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

type Work = Box<dyn FnOnce() + Send>;

/// Enough for some jobs hanging on dead network drives next to normal work.
const MAX_THREADS: usize = 16;
const IDLE: Duration = Duration::from_secs(10);

struct State {
    queue: VecDeque<Work>,
    threads: usize,
    idle: usize,
}

static STATE: Mutex<State> = Mutex::new(State {
    queue: VecDeque::new(),
    threads: 0,
    idle: 0,
});
static NEWS: Condvar = Condvar::new();

/// If the work can't run or panics, it is dropped, which the receiver of its result notices.
pub fn run(work: impl FnOnce() + Send + 'static) {
    let mut s = STATE.lock();
    s.queue.push_back(Box::new(work));
    if s.idle >= s.queue.len() {
        NEWS.notify_one();
    } else if s.threads < MAX_THREADS {
        s.threads += 1;
        if std::thread::Builder::new()
            .name("worker".into())
            .spawn(serve)
            .is_err()
        {
            s.threads -= 1;
            if s.threads == 0 {
                s.queue.clear();
            }
        }
    }
}

fn serve() {
    let mut s = STATE.lock();
    loop {
        if let Some(work) = s.queue.pop_front() {
            drop(s);
            // The panic message has been printed; the thread stays usable.
            let _ = catch_unwind(AssertUnwindSafe(work));
            s = STATE.lock();
            continue;
        }
        s.idle += 1;
        let waited = NEWS.wait_for(&mut s, IDLE);
        s.idle -= 1;
        if waited.timed_out() && s.queue.is_empty() {
            s.threads -= 1;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_bounded_and_survive_panics() {
        let (tx, rx) = crossbeam_channel::unbounded();
        run(|| panic!("expected in this test"));
        for i in 0..500 {
            let tx = tx.clone();
            run(move || {
                std::thread::sleep(Duration::from_micros(200));
                let _ = tx.send(i);
            });
        }
        drop(tx);
        assert!(STATE.lock().threads <= MAX_THREADS);
        assert_eq!(
            rx.iter().count(),
            500,
            "the channel closes, so nothing is left hanging"
        );
    }
}
