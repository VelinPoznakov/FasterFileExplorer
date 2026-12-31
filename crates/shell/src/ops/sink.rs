//! Feedback from the copy engine: progress, cancel, pause and what happened to each item.
use super::copies::Expected;
use super::names::{exact, key, leaf};
use super::sync::CHANGED;
use crate::places::attributes;
use crate::util::{hresult_message, item_path, pump_pending};
use fx_core::ops::{
    Conflict, OpControl, OpError, OpOutcome, OpProgress, OpRecord, Replace, Resolution, Wake,
};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{E_ABORT, ERROR_CANCELLED};
use windows::Win32::UI::Shell::*;
use windows::core::{HRESULT, PCWSTR, Ref, Result, implement};

/// The items of one pass, by the path under which the shell reports them.
#[derive(Default)]
pub struct Job {
    /// By exact path, because in case-sensitive folders "a" and "A" are two items.
    items: HashMap<String, PathBuf>,
    /// Exact paths by key, in case the shell writes one differently.
    alike: HashMap<String, Vec<String>>,
    /// Key as reported by the shell, and the path as requested.
    dest: Option<(String, PathBuf)>,
    /// Name planned for each item and whether it was taken right before the item's turn.
    planned: HashMap<String, (String, bool)>,
}

impl Job {
    pub fn new<'a>(
        items: impl IntoIterator<Item = (&'a Path, &'a IShellItem)>,
        dest: Option<(&Path, &IShellItem)>,
    ) -> Self {
        let shell_path =
            |path: &Path, item: &IShellItem| item_path(item).unwrap_or_else(|| path.to_owned());
        let mut job = Self {
            dest: dest.map(|(p, i)| (key(&shell_path(p, i)), p.to_owned())),
            ..Self::default()
        };
        for (path, item) in items {
            let known = shell_path(path, item);
            job.alike
                .entry(key(&known))
                .or_default()
                .push(exact(&known));
            job.items.insert(exact(&known), path.to_owned());
        }
        job
    }
    /// Under which an item reported by the shell is filed in `items` and `planned`.
    fn id(&self, path: &Path) -> String {
        let exact = exact(path);
        if self.items.contains_key(&exact) {
            return exact;
        }
        match self.alike.get(&key(path)).map(Vec::as_slice) {
            Some([only]) => only.clone(),
            _ => exact,
        }
    }
    pub fn any_path(&self) -> PathBuf {
        self.items
            .values()
            .next()
            .or(self.dest.as_ref().map(|d| &d.1))
            .cloned()
            .unwrap_or_default()
    }
}

/// Operations (by the address of their control) that have come to a stop because of a pause.
#[cfg(test)]
pub static WAITING: Mutex<std::collections::BTreeSet<usize>> =
    Mutex::new(std::collections::BTreeSet::new());

pub struct Shared {
    progress: Arc<Mutex<OpProgress>>,
    control: Arc<OpControl>,
    wake: Wake,
    state: Mutex<State>,
    /// By the place where they are.
    agreed: Mutex<HashMap<PathBuf, Replace>>,
    whole: Mutex<Option<Whole>>,
    pub expected: Expected,
    /// Nothing may be deleted that the Recycle Bin does not take, whoever agrees to it.
    only_recycle: AtomicBool,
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
    job: Job,
    out: OpOutcome,
    /// Records up to here have been checked against the disk.
    verified: usize,
    /// Number of errors from before the current pass.
    errors_before: usize,
    /// Keys of items the current pass has dealt with: those that got a record, and those that did not. The latter are
    /// normally the contents of one of the former, which is reported last.
    filed: HashSet<String>,
    loose: Vec<String>,
    last_wake: Instant,
}

impl State {
    /// How the item that the shell reports under this path was called in the request.
    fn requested(&self, path: &Path) -> Option<PathBuf> {
        self.job.items.get(&self.job.id(path)).cloned()
    }
}

enum Fate {
    Done,
    Skipped,
    /// The engine will come back to this item.
    Later,
    Cancelled,
    Failed,
}

pub fn is_cancel(hr: HRESULT) -> bool {
    hr == COPYENGINE_E_USER_CANCELLED
        || hr == COPYENGINE_E_CANCELLED
        || hr == E_ABORT
        || hr == ERROR_CANCELLED.to_hresult()
}

fn fate(hr: HRESULT) -> Fate {
    match hr {
        COPYENGINE_S_PENDING | COPYENGINE_S_USER_RETRY | COPYENGINE_S_PROGRESS_PAUSE => Fate::Later,
        COPYENGINE_S_USER_IGNORED => Fate::Skipped,
        _ if is_cancel(hr) => Fate::Cancelled,
        _ if hr.is_err() => Fate::Failed,
        _ => Fate::Done,
    }
}

#[cfg(test)]
impl Drop for Shared {
    fn drop(&mut self) {
        // Another control may get the same address later.
        WAITING
            .lock()
            .remove(&(Arc::as_ptr(&self.control) as usize));
    }
}

impl Shared {
    #[cfg(test)]
    pub fn note_pause(&self) {
        if self.control.is_paused() {
            WAITING.lock().insert(Arc::as_ptr(&self.control) as usize);
        }
    }

    pub fn new(progress: Arc<Mutex<OpProgress>>, control: Arc<OpControl>, wake: Wake) -> Self {
        let state = State {
            job: Job::default(),
            out: OpOutcome::default(),
            verified: 0,
            errors_before: 0,
            filed: HashSet::new(),
            loose: Vec::new(),
            last_wake: Instant::now(),
        };
        Self {
            progress,
            control,
            wake,
            state: Mutex::new(state),
            agreed: Mutex::default(),
            whole: Mutex::default(),
            only_recycle: AtomicBool::new(false),
            expected: Expected::default(),
        }
    }

    pub fn begin(&self, job: Job) {
        let mut state = self.state.lock();
        state.job = job;
        state.verified = state.out.records.len();
        state.errors_before = state.out.errors.len();
        state.filed.clear();
        state.loose.clear();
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
    /// Whether the current pass has reported any error itself.
    pub fn has_new_errors(&self) -> bool {
        let state = self.state.lock();
        state.out.errors.len() > state.errors_before
    }
    pub fn record(&self, record: OpRecord) {
        self.state.lock().out.records.push(record);
    }
    pub fn record_count(&self) -> usize {
        self.state.lock().out.records.len()
    }
    pub fn take_records_since(&self, count: usize) -> Vec<OpRecord> {
        let mut state = self.state.lock();
        state.verified = state.verified.min(count);
        let at = count.min(state.out.records.len());
        state.out.records.split_off(at)
    }
    /// A temporary name was given up again: the item is back (`None`) or got another name.
    pub fn correct_move(&self, original: &Path, temporary: &Path, new: Option<PathBuf>) {
        let records = &mut self.state.lock().out.records;
        let found = records.iter_mut().enumerate().find_map(|(at, r)| match r {
            OpRecord::Renamed { from, to } | OpRecord::Moved { from, to, .. }
                if from == original && to == temporary =>
            {
                Some((at, to))
            }
            _ => None,
        });
        match (found, new) {
            (Some((_, to)), Some(new)) => *to = new,
            (Some((at, _)), None) => drop(records.remove(at)),
            (None, _) => {}
        }
    }
    pub fn set_cancelled(&self) {
        self.state.lock().out.aborted = true;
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

    pub fn control(&self) -> &OpControl {
        &self.control
    }

    /// Items for which an error has been reported.
    pub fn failed(&self) -> HashSet<PathBuf> {
        let errors = &self.state.lock().out.errors;
        errors.iter().map(|e| e.path.clone()).collect()
    }
    pub fn error_count(&self) -> usize {
        self.state.lock().out.errors.len()
    }

    /// Items for which an error has been reported after the first `count`.
    pub fn failed_since(&self, count: usize) -> HashSet<PathBuf> {
        let errors = &self.state.lock().out.errors;
        errors.iter().skip(count).map(|e| e.path.clone()).collect()
    }

    /// Whether this item is one of those that are to go, and still what it was. If not, that is reported.
    fn is_expected(&self, item: Option<&IShellItem>) -> bool {
        if !self.expected.is_set() {
            return true;
        }
        let path = item.and_then(item_path);
        let requested = path.as_ref().and_then(|p| self.state.lock().requested(p));
        match self.expected.allows(requested.as_deref()) {
            Ok(()) => true,
            Err(why) => {
                self.error(&requested.or(path).unwrap_or_default(), why);
                false
            }
        }
    }

    /// Has the user decide about collisions. `None` = cancelled.
    pub fn ask(&self, conflicts: Vec<Conflict>) -> Option<Vec<Resolution>> {
        if self.whole.lock().is_some() {
            return Some(self.as_agreed(&conflicts));
        }
        let answers = self.control.ask(conflicts, &self.wake);
        if answers.is_none() {
            self.set_cancelled();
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

    /// See the field.
    pub fn only_recycle(&self, on: bool) {
        self.only_recycle.store(on, Ordering::Relaxed);
    }

    /// Progress of our own engine.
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

    /// Waits while paused. False once cancelled.
    pub fn checkpoint(&self) -> bool {
        while self.control.is_paused() && !self.control.is_cancelled() {
            #[cfg(test)]
            self.note_pause();
            std::thread::sleep(Duration::from_millis(30));
            // This thread owns (hidden) windows, so it has to stay responsive.
            pump_pending();
        }
        if self.control.is_cancelled() {
            self.set_cancelled();
            return false;
        }
        true
    }

    fn notify(&self) {
        {
            let mut state = self.state.lock();
            if state.last_wake.elapsed() < Duration::from_millis(30) {
                return;
            }
            state.last_wake = Instant::now();
        }
        // Runs inside COM callbacks, which must never unwind.
        let _ = catch_unwind(AssertUnwindSafe(|| (self.wake)()));
    }

    /// The engine reports some items before their contents are done: keep only what is really true now.
    pub fn verify(&self) {
        let mut state = self.state.lock();
        let State {
            out,
            verified,
            errors_before,
            filed,
            loose,
            ..
        } = &mut *state;
        let is_filed = |key: &String| {
            Path::new(key)
                .ancestors()
                .any(|a| a.to_str().is_some_and(|a| filed.contains(a)))
        };
        out.not_undoable |= !loose.iter().all(is_filed);
        let mut unfinished = Vec::new();
        let recent = out.records.split_off((*verified).min(out.records.len()));
        for record in recent {
            let (path, fine) = match &record {
                OpRecord::DeletedForever { path } => (path, attributes(path).is_none()),
                OpRecord::Recycled { original, physical } => {
                    (original, attributes(physical).is_some())
                }
                OpRecord::Copied { from, to, .. } | OpRecord::Moved { from, to, .. } => {
                    (from, attributes(to).is_some())
                }
                _ => (&PathBuf::new(), true),
            };
            if fine {
                out.records.push(record)
            } else {
                unfinished.push(path.clone())
            }
        }
        *verified = out.records.len();
        out.not_undoable |= !unfinished.is_empty();
        if !out.aborted && out.errors.len() == *errors_before {
            let message = "The operation could not be completed for this item.";
            out.errors
                .extend(unfinished.into_iter().map(|path| OpError {
                    path,
                    message: message.to_owned(),
                }));
        }
    }

    /// Before an item: false = stop.
    fn before(
        &self,
        item: Ref<IShellItem>,
        folder: Option<Ref<IShellItem>>,
        name: &PCWSTR,
    ) -> Result<()> {
        if let Some(path) = path_of(item) {
            let name = text(name)
                .or_else(|| Some(path.file_name()?.to_string_lossy().into_owned()))
                .unwrap_or_default();
            let mut state = self.state.lock();
            if let Some((_, dest)) = state.job.matches(&path, folder) {
                let taken = attributes(&dest.join(&name)).is_some();
                let id = state.job.id(&path);
                state.job.planned.insert(id, (name.clone(), taken));
            }
            drop(state);
            self.progress.lock().current = name;
        }
        self.notify();
        if self.checkpoint() {
            Ok(())
        } else {
            Err(COPYENGINE_E_USER_CANCELLED.into())
        }
    }

    /// After an item: files the result. `make` builds the record from (requested path, final path, replaced).
    fn after(
        &self,
        hr: HRESULT,
        item: Ref<IShellItem>,
        folder: Option<Ref<IShellItem>>,
        new: Ref<IShellItem>,
        make: impl FnOnce(PathBuf, Option<PathBuf>, PathBuf, bool) -> Option<OpRecord>,
    ) {
        let Some(path) = path_of(item) else { return };
        let mut state = self.state.lock();
        match fate(hr) {
            Fate::Later | Fate::Skipped => {}
            Fate::Cancelled => state.out.aborted = true,
            Fate::Failed => {
                // The refusal of `is_expected` comes back in other words.
                let last = state.out.errors.last().map(|e| &e.path);
                if self.expected.is_set()
                    && last.is_some()
                    && last == state.requested(&path).as_ref()
                {
                    return;
                }
                let message = engine_message(hr).unwrap_or_else(|| hresult_message(hr));
                state.out.errors.push(OpError { path, message });
            }
            Fate::Done => {
                let Some((requested, dest)) = state.job.matches(&path, folder) else {
                    state.loose.push(key(&path));
                    return;
                };
                let id = state.job.id(&path);
                let (planned, taken) = state
                    .job
                    .planned
                    .remove(&id)
                    .unwrap_or((String::new(), true));
                let created = path_of(new);
                let name = created
                    .as_deref()
                    .and_then(leaf)
                    .unwrap_or_else(|| planned.clone().into());
                // A name of its own means the engine avoided a collision; the planned one may have replaced something.
                let own_name =
                    !planned.is_empty() && !name.to_string_lossy().eq_ignore_ascii_case(&planned);
                let replaced = hr == COPYENGINE_S_MERGE || (taken && !own_name);
                let target = dest.join(name);
                state.job.items.remove(&id);
                if let Some(record) = make(requested, created, target, replaced) {
                    state.out.records.push(record);
                    state.filed.insert(key(&path));
                } else {
                    state.loose.push(key(&path));
                }
            }
        }
    }
}

impl Job {
    /// For a requested item (not one nested in a requested folder): its path as requested and its new folder.
    fn matches(&self, path: &Path, folder: Option<Ref<IShellItem>>) -> Option<(PathBuf, PathBuf)> {
        let requested = self.items.get(&self.id(path))?;
        let dest = match folder {
            None => requested.parent().unwrap_or(requested).to_owned(),
            Some(folder) => {
                let (dest_key, dest) = self.dest.as_ref()?;
                if key(&path_of(folder)?) != *dest_key {
                    return None;
                }
                dest.clone()
            }
        };
        Some((requested.clone(), dest))
    }
}

fn path_of(item: Ref<IShellItem>) -> Option<PathBuf> {
    item.as_ref().and_then(item_path)
}

fn text(s: &PCWSTR) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: the engine passes NUL-terminated strings.
    Some(String::from_utf16_lossy(unsafe { s.as_wide() })).filter(|s| !s.is_empty())
}

#[implement(IFileOperationProgressSink)]
pub struct Sink {
    shared: Arc<Shared>,
}

impl Sink {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self { shared }
    }
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, item: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        self.shared.before(item, None, name)
    }
    fn PostRenameItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.shared.after(hr, item, None, new, |from, _, to, _| {
            // Merged into another folder at the user's request: nothing that could be renamed back.
            (hr != COPYENGINE_S_MERGE).then_some(OpRecord::Renamed { from, to })
        });
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        name: &PCWSTR,
    ) -> Result<()> {
        self.shared.before(item, Some(folder), name)
    }
    fn PostMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.shared
            .after(hr, item, Some(folder), new, |from, _, to, replaced| {
                Some(OpRecord::Moved { from, to, replaced })
            });
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        name: &PCWSTR,
    ) -> Result<()> {
        self.shared.before(item, Some(folder), name)
    }
    fn PostCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        folder: Ref<IShellItem>,
        _: &PCWSTR,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.shared
            .after(hr, item, Some(folder), new, |from, _, to, replaced| {
                Some(OpRecord::Copied { from, to, replaced })
            });
        Ok(())
    }
    fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> Result<()> {
        // Without this flag the item would be deleted for good.
        if self.shared.only_recycle.load(Ordering::Relaxed)
            && flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0
        {
            return Err(COPYENGINE_E_RECYCLE_BIN_NOT_FOUND.into());
        }
        let file = item.cloned();
        // Waits as long as the operation is paused.
        self.shared.before(item, None, &PCWSTR::null())?;
        if !self.shared.is_expected(file.as_ref()) {
            return Err(COPYENGINE_E_PATH_NOT_FOUND_SRC.into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        self.shared
            .after(hr, item, None, new, |path, physical, _, _| {
                Some(match physical {
                    Some(physical) => OpRecord::Recycled {
                        original: path,
                        physical,
                    },
                    None => OpRecord::DeletedForever { path },
                })
            });
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        name: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        hr: HRESULT,
        new: Ref<IShellItem>,
    ) -> Result<()> {
        let mut state = self.shared.state.lock();
        let Some((_, dest)) = state.job.dest.clone() else {
            return Ok(());
        };
        match fate(hr) {
            Fate::Later | Fate::Skipped => {}
            Fate::Cancelled => state.out.aborted = true,
            Fate::Done => {
                let name = path_of(new)
                    .as_deref()
                    .and_then(leaf)
                    .or_else(|| text(name).map(Into::into));
                if let Some(name) = name {
                    state.out.records.push(OpRecord::Created {
                        path: dest.join(name),
                    });
                }
            }
            Fate::Failed => {
                let path = dest.join(text(name).unwrap_or_default());
                let message = engine_message(hr).unwrap_or_else(|| hresult_message(hr));
                state.out.errors.push(OpError { path, message });
            }
        }
        Ok(())
    }
    fn UpdateProgress(&self, total: u32, done: u32) -> Result<()> {
        if self.shared.whole.lock().is_none() && !self.shared.expected.is_set() {
            let mut progress = self.shared.progress.lock();
            progress.in_bytes = false;
            (progress.total, progress.done) = (u64::from(total), u64::from(done.min(total)));
        }
        self.shared.notify();
        if self.shared.checkpoint() {
            Ok(())
        } else {
            Err(COPYENGINE_E_USER_CANCELLED.into())
        }
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

/// The copy engine has its own error codes, for which Windows offers no public texts.
pub fn engine_message(hr: HRESULT) -> Option<String> {
    let text = match hr {
        COPYENGINE_E_REQUIRES_ELEVATION => "Administrator permission is needed.",
        COPYENGINE_E_ACCESS_DENIED_SRC => "Access to this item was denied.",
        COPYENGINE_E_ACCESS_DENIED_DEST => {
            "You do not have permission to write to the destination folder."
        }
        COPYENGINE_E_ACCESSDENIED_READONLY => "The item is read-only.",
        COPYENGINE_E_SAME_FILE => "The source and the destination are the same.",
        COPYENGINE_E_DEST_SUBTREE | COPYENGINE_E_DEST_SAME_TREE => super::INTO_ITSELF,
        COPYENGINE_E_FLD_IS_FILE_DEST => {
            "The destination already has a file with the name of this folder."
        }
        COPYENGINE_E_FILE_IS_FLD_DEST => {
            "The destination already has a folder with the name of this file."
        }
        COPYENGINE_E_ALREADY_EXISTS_NORMAL
        | COPYENGINE_E_ALREADY_EXISTS_READONLY
        | COPYENGINE_E_ALREADY_EXISTS_SYSTEM
        | COPYENGINE_E_ALREADY_EXISTS_FOLDER => super::EXISTS,
        COPYENGINE_E_FILE_TOO_LARGE => "The file is too large for the destination file system.",
        COPYENGINE_E_DISK_FULL | COPYENGINE_E_DISK_FULL_CLEAN | COPYENGINE_E_REMOVABLE_FULL => {
            "There is not enough space on the destination disk."
        }
        COPYENGINE_E_PATH_NOT_FOUND_SRC | COPYENGINE_E_CANT_REACH_SOURCE => super::NOT_FOUND,
        COPYENGINE_E_PATH_NOT_FOUND_DEST => "The destination folder could not be found.",
        COPYENGINE_E_PATH_TOO_DEEP_SRC | COPYENGINE_E_PATH_TOO_DEEP_DEST => "The path is too long.",
        COPYENGINE_E_NEWFILE_NAME_TOO_LONG | COPYENGINE_E_NEWFOLDER_NAME_TOO_LONG => {
            "The name is too long."
        }
        COPYENGINE_E_INVALID_FILES_SRC | COPYENGINE_E_INVALID_FILES_DEST => {
            "The name is not valid there."
        }
        COPYENGINE_E_ROOT_DIR_SRC | COPYENGINE_E_ROOT_DIR_DEST => {
            "This cannot be done with a whole drive."
        }
        COPYENGINE_E_NET_DISCONNECT_SRC | COPYENGINE_E_NET_DISCONNECT_DEST => {
            "The network connection was lost."
        }
        COPYENGINE_E_SHARING_VIOLATION_SRC | COPYENGINE_E_SHARING_VIOLATION_DEST => {
            "The item is in use by another program."
        }
        COPYENGINE_E_DIR_NOT_EMPTY => "The folder is not empty.",
        COPYENGINE_E_INTERNET_ITEM_UNAVAILABLE => "The online file is not available right now.",
        COPYENGINE_E_RECYCLE_FORCE_NUKE
        | COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
        | COPYENGINE_E_RECYCLE_PATH_TOO_LONG
        | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND => "The item cannot be moved to the Recycle Bin.",
        // FACILITY_SHELL codes that Windows has no text for.
        _ if hr.0 as u32 & 0xFFFF_0000 == 0x8027_0000 => {
            return Some(format!(
                "Windows could not complete this item (error 0x{:08X}).",
                hr.0
            ));
        }
        _ => return None,
    };
    Some(text.to_owned())
}
