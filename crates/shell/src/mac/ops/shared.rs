//! What a running operation has in common with the UI: progress, pause, questions, and what happened to each item.
use super::copies::Expected;
use super::sync::CHANGED;
use fx_core::ops::{
    Conflict, OpControl, OpError, OpOutcome, OpProgress, OpRecord, Replace, Resolution, Wake,
};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Shared {
    progress: Arc<Mutex<OpProgress>>,
    control: Arc<OpControl>,
    wake: Wake,
    state: Mutex<State>,
    /// By the place where they are.
    agreed: Mutex<HashMap<PathBuf, Replace>>,
    whole: Mutex<Option<Whole>>,
    pub expected: Expected,
}

/// Progress of several copies together.
#[derive(Default)]
struct Whole {
    total: u64,
    /// When the current one began.
    before: u64,
    reached: u64,
}

struct State {
    out: OpOutcome,
    last_wake: Instant,
}

impl Shared {
    pub fn new(progress: Arc<Mutex<OpProgress>>, control: Arc<OpControl>, wake: Wake) -> Self {
        let state = State {
            out: OpOutcome::default(),
            last_wake: Instant::now(),
        };
        Self {
            progress,
            control,
            wake,
            state: Mutex::new(state),
            agreed: Mutex::default(),
            whole: Mutex::default(),
            expected: Expected::default(),
        }
    }

    /// Something was done that no record will tell about.
    pub fn unrecorded(&self) {
        self.state.lock().out.not_undoable = true;
    }
    pub fn take_outcome(&self) -> OpOutcome {
        std::mem::take(&mut self.state.lock().out)
    }
    pub fn error(&self, path: &Path, message: &str) {
        self.state.lock().out.errors.push(OpError {
            path: path.to_owned(),
            message: message.to_owned(),
        });
    }
    /// Items for which an error has been reported.
    pub fn failed(&self) -> HashSet<PathBuf> {
        let errors = &self.state.lock().out.errors;
        errors.iter().map(|e| e.path.clone()).collect()
    }
    #[cfg(test)]
    pub fn control(&self) -> &OpControl {
        &self.control
    }
    pub fn error_count(&self) -> usize {
        self.state.lock().out.errors.len()
    }
    /// Items for which an error has been reported after the first `count`.
    pub fn failed_since(&self, count: usize) -> HashSet<PathBuf> {
        let errors = &self.state.lock().out.errors;
        errors.iter().skip(count).map(|e| e.path.clone()).collect()
    }
    pub fn record(&self, record: OpRecord) {
        self.state.lock().out.records.push(record);
    }
    pub fn record_count(&self) -> usize {
        self.state.lock().out.records.len()
    }
    pub fn take_records_since(&self, count: usize) -> Vec<OpRecord> {
        self.state.lock().out.records.split_off(count)
    }
    /// A temporary name was given up again: the item is back (`None`) or got another name.
    pub fn correct_move(&self, original: &Path, temporary: &Path, new: Option<PathBuf>) {
        let records = &mut self.state.lock().out.records;
        let found = records.iter().position(|r| match r {
            OpRecord::Renamed { from, to } | OpRecord::Moved { from, to, .. } => {
                from == original && to == temporary
            }
            _ => false,
        });
        let Some(at) = found else { return };
        match (&mut records[at], new) {
            (OpRecord::Renamed { to, .. } | OpRecord::Moved { to, .. }, Some(new)) => *to = new,
            _ => drop(records.remove(at)),
        }
    }
    pub fn cancelled(&self) -> bool {
        self.state.lock().out.aborted
    }

    /// Between items: announces the next one. False = stop.
    pub fn step(&self, path: &Path) -> bool {
        self.progress.lock().current = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        self.notify();
        self.checkpoint()
    }

    /// Has the user decide about collisions. `None` = cancelled.
    pub fn ask(&self, conflicts: Vec<Conflict>) -> Option<Vec<Resolution>> {
        if self.whole.lock().is_some() {
            return Some(self.as_agreed(&conflicts));
        }
        let answers = self.control.ask(conflicts, &self.wake);
        if answers.is_none() {
            self.state.lock().out.aborted = true;
        }
        answers
    }

    /// What nobody could have expected when it was agreed to is left alone.
    fn as_agreed(&self, conflicts: &[Conflict]) -> Vec<Resolution> {
        let agreed = self.agreed.lock();
        let answer = |conflict: &Conflict| {
            if conflict.is_agreed(&agreed) {
                return Resolution::Replace;
            }
            self.error(&conflict.target.path, CHANGED);
            Resolution::Skip
        };
        conflicts.iter().map(answer).collect()
    }

    /// These files may be replaced without another question, as long as nothing has changed.
    pub fn agree(&self, files: &[Replace]) {
        let place = |r: &Replace| Some((r.dest_dir.join(r.source.path.file_name()?), r.clone()));
        self.agreed.lock().extend(files.iter().filter_map(place));
    }

    /// Several copies follow that are to look like a single one, and about which there are no questions.
    pub fn begin_whole(&self, bytes: u64) {
        *self.whole.lock() = Some(Whole {
            total: bytes,
            ..Whole::default()
        });
    }
    pub fn next_part(&self) {
        if let Some(whole) = &mut *self.whole.lock() {
            whole.before = whole.reached;
        }
    }
    pub fn end_whole(&self) {
        *self.whole.lock() = None;
    }

    pub fn show(&self, current: Option<&OsStr>, done: u64, total: u64, in_bytes: bool) {
        {
            let mut progress = self.progress.lock();
            match &mut *self.whole.lock() {
                Some(whole) if in_bytes => {
                    whole.reached = whole.before + done.min(total);
                    let all = whole.total.max(whole.before + total);
                    (progress.done, progress.total, progress.in_bytes) = (whole.reached, all, true);
                }
                Some(_) => {}
                // Those who compare first have a progress of their own.
                None if !in_bytes && self.expected.is_set() => {}
                None => {
                    (progress.done, progress.total, progress.in_bytes) =
                        (done.min(total), total, in_bytes);
                }
            }
            if let Some(name) = current {
                progress.current = name.to_string_lossy().into_owned();
            }
        }
        self.notify();
    }

    /// Name of the item that is being worked on.
    pub fn current(&self) -> String {
        self.progress.lock().current.clone()
    }
    pub fn advance(&self, done: u64) {
        {
            let mut progress = self.progress.lock();
            let mut whole = self.whole.lock();
            let before = whole.as_ref().map_or(0, |w| w.before);
            progress.done = (before + done).min(progress.total);
            if let Some(whole) = &mut *whole {
                whole.reached = progress.done;
            }
        }
        self.notify();
    }

    /// Waits while paused. False once cancelled.
    pub fn checkpoint(&self) -> bool {
        let go_on = self.control.checkpoint();
        if !go_on {
            self.state.lock().out.aborted = true;
        }
        go_on
    }

    fn notify(&self) {
        {
            let mut state = self.state.lock();
            if state.last_wake.elapsed() < Duration::from_millis(30) {
                return;
            }
            state.last_wake = Instant::now();
        }
        (self.wake)();
    }
}
