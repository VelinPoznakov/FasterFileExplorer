//! Progress, pause/cancel and the outcome of one archive operation.
use fx_core::ops::{OpControl, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, Wake};
use parking_lot::Mutex;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const REPORT_INTERVAL: Duration = Duration::from_millis(33);

pub(super) struct Job {
    control: Arc<OpControl>,
    progress: Arc<Mutex<OpProgress>>,
    wake: Wake,
    outcome: Mutex<OpOutcome>,
    done: AtomicU64,
    reported: Mutex<Instant>,
    /// A problem which makes it pointless to go on, such as a full disk.
    fatal: AtomicBool,
}

/// Run `work` on a new thread. The outcome is sent exactly once, whatever happens in there. `subject` is the path to
/// blame when the operation breaks down as a whole.
pub(super) fn start(
    wake: Wake,
    subject: PathBuf,
    work: impl FnOnce(&Job) + Send + 'static,
) -> OpHandle {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let progress = Arc::new(Mutex::new(OpProgress {
        in_bytes: true,
        ..OpProgress::default()
    }));
    let control = Arc::new(OpControl::default());
    let handle = OpHandle {
        progress: progress.clone(),
        control: control.clone(),
        outcome: rx,
    };
    let job = Job {
        control,
        progress,
        wake: wake.clone(),
        outcome: Mutex::default(),
        done: AtomicU64::new(0),
        reported: Mutex::new(Instant::now()),
        fatal: AtomicBool::new(false),
    };
    let failed = tx.clone();
    let blame = subject.clone();
    let spawned = std::thread::Builder::new()
        .name("fx-archive".into())
        .spawn(move || {
            if catch_unwind(AssertUnwindSafe(|| work(&job))).is_err() {
                job.error(subject, "Internal error: the operation was stopped");
                // Something may have been written without a record.
                job.outcome.lock().not_undoable = true;
            }
            let outcome = std::mem::take(&mut *job.outcome.lock());
            // The receiver may be gone, then nobody is interested.
            let _ = tx.send(outcome);
            (job.wake)();
        });
    if let Err(e) = spawned {
        let error = OpError {
            path: blame,
            message: e.to_string(),
        };
        let _ = failed.send(OpOutcome {
            errors: vec![error],
            ..OpOutcome::default()
        });
        wake();
    }
    handle
}

impl Job {
    /// To be asked between chunks: blocks while paused, false = clean up and return.
    pub fn go_on(&self) -> bool {
        if !self.control.checkpoint() {
            self.outcome.lock().aborted = true;
            return false;
        }
        !self.fatal.load(Ordering::Relaxed)
    }

    /// Stop everything because of this error.
    pub fn fail(&self, path: impl Into<PathBuf>, message: impl Into<String>) {
        // Several threads run into a full disk at the same time; one message is enough.
        if !self.fatal.swap(true, Ordering::Relaxed) {
            self.error(path, message);
        }
    }

    pub fn error(&self, path: impl Into<PathBuf>, message: impl Into<String>) {
        self.outcome.lock().errors.push(OpError {
            path: path.into(),
            message: message.into(),
        });
    }

    pub fn created(&self, path: PathBuf) {
        self.outcome.lock().records.push(OpRecord::Created { path });
    }

    pub fn set_total(&self, total: u64) {
        // 0 would mean "unknown".
        self.progress.lock().total = total.max(1);
        (self.wake)();
    }

    /// `bytes` more are done, while working on `current`.
    pub fn advance(&self, bytes: u64, current: &str) {
        let done = self
            .done
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        let Some(mut reported) = self.reported.try_lock() else {
            return;
        };
        if reported.elapsed() < REPORT_INTERVAL {
            return;
        }
        *reported = Instant::now();
        {
            let mut progress = self.progress.lock();
            // Files may have grown since they were counted.
            progress.done = if progress.total == 0 {
                0
            } else {
                done.min(progress.total)
            };
            if progress.current != current {
                progress.current = current.to_owned();
            }
        }
        (self.wake)();
    }

    pub fn completed(&self) {
        let mut progress = self.progress.lock();
        progress.done = progress.total;
    }
}
