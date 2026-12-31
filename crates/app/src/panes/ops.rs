//! Running file operations and everything that has to happen when one is finished.
use super::loader::Pending;
use super::util::paced_wake;
use super::{Then, merge, pool, rename, sync, undoing};
use crate::state::{App, RunningOp};
use crate::{Action, chrome};
use crossbeam_channel::TryRecvError;
use eframe::egui;
use fx_core::Location;
use fx_core::i18n::{tr, trf};
use fx_core::ops::{
    EqualFiles, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, OpRequest, Wake,
};
use fx_core::undo::UndoEntry;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Normal,
    Undo,
    Redo,
    /// A by-product (e.g. extracting a file in order to open it): no undo step, no message on success.
    Quiet,
}

type Run = dyn Fn(OpRequest, isize, Wake) -> OpHandle + Send + Sync;
type Open = dyn Fn(&Path) -> Result<(), String> + Send + Sync;

/// The outside world, replaceable so that tests neither touch the Recycle Bin nor start programs.
#[derive(Clone)]
pub struct Engine {
    /// Carries out file operations (except on archives).
    pub run: Arc<Run>,
    /// Opens a file with its program.
    pub open: Arc<Open>,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            run: Arc::new(fx_shell::ops::start),
            open: Arc::new(fx_shell::launch::open),
        }
    }
}

/// Bookkeeping of a running operation.
#[derive(Default)]
pub struct OpInner {
    pub(super) kind: Kind,
    /// Pane that started it; new items are selected there.
    pub(super) pane: Option<u64>,
    /// Start renaming the new item.
    pub(super) rename: bool,
    /// Paste of a cut (`FileClip::cut`): take it off the clipboard afterwards.
    pub(super) cut: Option<u32>,
    pub(super) then: Option<Finish>,
    /// What an undo or redo was asked to do.
    pub(super) entry: Option<UndoEntry>,
    /// `PaneInner::moves` of every pane when the operation was started.
    pub(super) moves: Vec<(u64, u64)>,
    /// Where somebody waits for what has happened.
    pub(super) report: Option<Report>,
    /// See `UndoEntry::no_redo`.
    pub(super) no_redo: bool,
    /// Until it has ended.
    pub(super) pause: Option<fx_fs::index::Pause>,
}

/// Filled when the operation has ended.
pub type Report = Arc<Mutex<Option<OpOutcome>>>;

pub(super) type Finish = Box<dyn FnOnce(&mut App, &OpOutcome) + Send>;

impl OpInner {
    pub fn for_pane(id: u64) -> Self {
        Self {
            pane: Some(id),
            ..Self::default()
        }
    }
}

pub fn start(app: &mut App, label: String, request: OpRequest, mut inner: OpInner) {
    expect_renames(app, &request);
    let panes = app.tabs.iter().flat_map(|t| &t.panes);
    inner.moves = panes.map(|p| (p.id, p.inner.moves)).collect();
    let op = Prepared {
        label,
        request,
        inner,
    };
    undoing::launch_or_hold(app, op);
}

/// Whether any operation is running or about to: it could take away the last copy of a file.
pub fn is_pending(app: &App) -> bool {
    !app.ops.is_empty() || undoing::is_pending(app) || chrome::native_command_running(app)
}

pub fn recycle_copies(app: &mut App, label: String, groups: Vec<EqualFiles>) -> Report {
    let report = Report::default();
    let inner = OpInner {
        report: Some(report.clone()),
        // It would be an ordinary deletion, without comparing the files again.
        no_redo: true,
        ..OpInner::default()
    };
    start(app, label, OpRequest::RecycleCopies(groups), inner);
    report
}

fn reporting<'a>(app: &'a App, report: &Report) -> Option<&'a RunningOp> {
    let is_wanted = |op: &&RunningOp| {
        let own = op.inner.report.as_ref();
        own.is_some_and(|r| Arc::ptr_eq(r, report))
    };
    app.ops.iter().find(is_wanted)
}

/// `None`: the operation has not begun yet, or has ended.
pub fn progress(app: &App, report: &Report) -> Option<OpProgress> {
    Some(reporting(app, report)?.handle.progress.lock().clone())
}

pub fn cancel(app: &App, report: &Report) {
    if let Some(op) = reporting(app, report) {
        op.handle.control.cancel();
    }
}

pub struct Prepared {
    pub label: String,
    pub request: OpRequest,
    pub inner: OpInner,
}

pub fn launch(app: &mut App, op: Prepared) {
    let Prepared {
        label,
        request,
        mut inner,
    } = op;
    inner.pause = Some(fx_fs::index::pause());
    let wake = paced_wake(&app.ctx);
    let handle = match request {
        OpRequest::Compress { sources, zip } => fx_fs::archive::start_compress(sources, zip, wake),
        OpRequest::Extract {
            zip,
            dest_dir,
            entries,
        } => fx_fs::archive::start_extract(zip, dest_dir, entries, wake),
        #[cfg(windows)]
        request => {
            fx_shell::ops::check_copies(app.settings.check_copies);
            (app.panes.engine.run)(request, app.hwnd, wake)
        }
        #[cfg(not(windows))]
        request => (app.panes.engine.run)(request, app.hwnd, wake),
    };
    app.ops.push(RunningOp {
        label,
        handle,
        started: Instant::now(),
        inner,
    });
}

/// Renaming must not make an item lose its selection, even if the watcher notices before the operation reports back.
fn expect_renames(app: &mut App, request: &OpRequest) {
    let mut pairs: Vec<(&Path, OsString, OsString)> = Vec::new();
    collect_renames(request, &mut pairs);
    if pairs.is_empty() {
        return;
    }
    for pane in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
        let Some(dir) = pane.location().folder().map(folder_key) else {
            continue;
        };
        for (parent, old, new) in &pairs {
            if folder_key(parent) == dir {
                rename::expect(pane, old.clone(), new.clone());
            }
        }
    }
}

fn collect_renames<'a>(request: &'a OpRequest, out: &mut Vec<(&'a Path, OsString, OsString)>) {
    match request {
        OpRequest::Rename { renames } => {
            for (path, name) in renames {
                if let (Some(dir), Some(old)) = (path.parent(), path.file_name()) {
                    out.push((dir, old.to_owned(), name.into()));
                }
            }
        }
        OpRequest::MoveExact { pairs } => {
            for (from, to) in pairs {
                if let (Some(dir), Some(old), Some(new)) =
                    (from.parent(), from.file_name(), to.file_name())
                    && to
                        .parent()
                        .is_some_and(|d| folder_key(d) == folder_key(dir))
                {
                    out.push((dir, old.to_owned(), new.to_owned()));
                }
            }
        }
        OpRequest::Batch(steps) => steps.iter().for_each(|s| collect_renames(s, out)),
        _ => {}
    }
}

pub fn folder_key(path: &Path) -> OsString {
    let key = merge::key(path.as_os_str());
    match key.to_str().and_then(|s| s.strip_suffix(MAIN_SEPARATOR)) {
        Some(s) => s.into(),
        None => key,
    }
}

pub fn pump(ctx: &egui::Context, app: &mut App) {
    let mut i = 0;
    while i < app.ops.len() {
        let outcome = match app.ops[i].handle.outcome.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => {
                i += 1;
                continue;
            }
            // The engine died without a report. What it did is unknown.
            Err(TryRecvError::Disconnected) => OpOutcome {
                errors: vec![OpError {
                    path: PathBuf::new(),
                    message: tr("The operation was interrupted unexpectedly.").into(),
                }],
                not_undoable: true,
                ..Default::default()
            },
        };
        let op = app.ops.remove(i);
        finish(app, op, outcome);
        ctx.request_repaint();
    }
}

fn finish(app: &mut App, op: RunningOp, outcome: OpOutcome) {
    let RunningOp {
        label, mut inner, ..
    } = op;
    let entry = inner.entry.take();
    // Where the toast's "Undo" leads; the new entry on either stack still has to learn what it is about.
    let (mut undo, mut new) = (None, None);
    if outcome.not_undoable && inner.kind == Kind::Undo {
        // Nobody knows the state now; nothing older or newer may build on it unnoticed.
        app.undo.barrier(label.clone());
    }
    match (inner.kind, entry) {
        (Kind::Normal, _) => {
            undo = if inner.no_redo {
                app.undo.push_without_redo(label.clone(), &outcome)
            } else {
                app.undo.push(label.clone(), &outcome)
            };
            new = app.undo.unstamped();
        }
        // What was done can be reversed again; what was not can be tried again.
        (Kind::Undo, entry) => {
            // Redoing this after a newer operation would be out of turn.
            let overtaken = undoing::overtaken(app);
            if entry.as_ref().is_some_and(|e| e.no_redo) {
                if !overtaken && !outcome.records.is_empty() {
                    app.undo.forget_redo();
                }
            } else if !overtaken {
                new = app.undo.undone(label.clone(), &outcome);
            }
            if let Some(entry) = entry {
                if !outcome.records.is_empty() {
                    undoing::report_lost(app, &label, entry.lost);
                }
                if let Some(rest) = remaining(entry.undo.clone(), &outcome) {
                    try_again(
                        app,
                        UndoEntry {
                            undo: rest,
                            ..entry
                        },
                        false,
                        &outcome,
                    );
                }
            }
        }
        (Kind::Redo, entry) => {
            new = if outcome.not_undoable {
                // Like a new operation: everything that was built on the old state is void.
                app.undo.push(label.clone(), &outcome);
                app.undo.unstamped()
            } else {
                app.undo.redone(label.clone(), &outcome)
            };
            if let Some(entry) = entry
                && let Some(rest) = remaining(entry.redo.clone(), &outcome)
            {
                try_again(
                    app,
                    UndoEntry {
                        redo: rest,
                        ..entry
                    },
                    true,
                    &outcome,
                );
            }
        }
        (Kind::Quiet, _) => {}
    }
    if !outcome.records.is_empty() {
        undoing::stamp(app, new);
    }
    if let Some(cut) = inner.cut
        && !outcome.records.is_empty()
    {
        super::transfer::finish_cut(app, cut);
    }
    app.tags.follow(&outcome.records);
    touch(app, &outcome);
    for pane in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
        rename::settle(pane);
    }
    app.panes.trouble |= !outcome.errors.is_empty();
    let failed = !outcome.errors.is_empty() || outcome.aborted;
    if let Some(pane) = inner
        .pane
        .and_then(|id| super::nav::find(app, id))
        .filter(|_| failed)
    {
        // Failed renames get their old name back.
        pane.inner.renaming.clear();
    }
    select_new(app, &outcome, &inner);
    if let Some(then) = inner.then {
        then(app, &outcome);
    }
    if let Some(report) = inner.report {
        *report.lock() = Some(outcome.clone());
    }
    if inner.kind != Kind::Quiet || !outcome.errors.is_empty() {
        app.push(Action::OpFinished {
            label,
            outcome,
            was_undo: inner.kind == Kind::Undo,
            undo,
        });
    }
    if matches!(inner.kind, Kind::Undo | Kind::Redo) {
        undoing::finished(app);
    }
}

/// An undo or redo was cancelled or failed. If trying again does not help either, it must not block the way to older ones.
fn try_again(app: &mut App, mut entry: UndoEntry, redo: bool, outcome: &OpOutcome) {
    let useless = outcome.records.is_empty() && !outcome.aborted;
    if useless && entry.failed {
        let text = trf(
            "“{action}” has been given up and removed from the list.",
            &[("action", &entry.label)],
        );
        app.push(toast(text));
        return;
    }
    entry.failed = useless;
    undoing::put_back(app, entry, redo);
}

/// Select what was created, in the pane that asked for it and in the panes on screen (e.g. the target of a drop).
fn select_new(app: &mut App, outcome: &OpOutcome, inner: &OpInner) {
    let Some(origin) = inner.pane else { return };
    let created: Vec<&PathBuf> = outcome.records.iter().filter_map(new_item).collect();
    if created.is_empty() {
        return;
    }
    let active = app.active_tab;
    for (t, tab) in app.tabs.iter_mut().enumerate() {
        for pane in &mut tab.panes {
            if pane.id != origin && t != active {
                continue;
            }
            // The user has turned to something else: keys pressed now are meant for that.
            let untouched = inner.moves.contains(&(pane.id, pane.inner.moves));
            if !untouched || pane.inner.rename.is_some() {
                continue;
            }
            let Some(dir) = pane.location().folder().map(folder_key) else {
                continue;
            };
            let here: Vec<OsString> = created
                .iter()
                .filter(|p| p.parent().is_some_and(|d| folder_key(d) == dir))
                .filter_map(|p| p.file_name().map(OsString::from))
                .collect();
            let rename = inner.rename && pane.id == origin;
            sync::select_when_listed(pane, here, rename);
        }
    }
}

/// The part of an undo or redo request that did not happen. Those consist of moves, restores and recycling only.
fn remaining(request: OpRequest, outcome: &OpOutcome) -> Option<OpRequest> {
    if outcome.errors.is_empty() && !outcome.aborted {
        return None;
    }
    let done: HashSet<OsString> = outcome
        .records
        .iter()
        .filter_map(|r| match r {
            OpRecord::Moved { from, .. } | OpRecord::Renamed { from, .. } => Some(from),
            OpRecord::Recycled { original, .. } => Some(original),
            OpRecord::Restored { physical, .. } => Some(physical),
            _ => None,
        })
        .map(|p| folder_key(p))
        .collect();
    fn strip(request: OpRequest, open: &dyn Fn(&Path) -> bool) -> Option<OpRequest> {
        match request {
            OpRequest::MoveExact { mut pairs } => {
                pairs.retain(|(from, _)| open(from));
                (!pairs.is_empty()).then_some(OpRequest::MoveExact { pairs })
            }
            OpRequest::Restore { mut items } => {
                items.retain(|(physical, _)| open(physical));
                (!items.is_empty()).then_some(OpRequest::Restore { items })
            }
            OpRequest::Delete {
                mut paths,
                permanent: false,
            } => {
                paths.retain(|p| open(p));
                (!paths.is_empty()).then_some(OpRequest::Delete {
                    paths,
                    permanent: false,
                })
            }
            OpRequest::Batch(steps) => {
                let steps: Vec<OpRequest> =
                    steps.into_iter().filter_map(|s| strip(s, open)).collect();
                (!steps.is_empty()).then_some(OpRequest::Batch(steps))
            }
            _ => None,
        }
    }
    strip(request, &|p| !done.contains(&folder_key(p)))
}

/// Item that an operation left behind and that should be selected.
fn new_item(record: &OpRecord) -> Option<&PathBuf> {
    match record {
        OpRecord::Created { path } => Some(path),
        OpRecord::Copied { to, .. } | OpRecord::Restored { to, .. } => Some(to),
        // A rename keeps whatever is selected now.
        OpRecord::Moved { from, to, .. } => (from.parent() != to.parent()).then_some(to),
        OpRecord::Renamed { .. } | OpRecord::Recycled { .. } | OpRecord::DeletedForever { .. } => {
            None
        }
    }
}

/// Bring every pane up to date with what an operation changed, without waiting for the folder watchers.
fn touch(app: &mut App, outcome: &OpOutcome) {
    let mut changes: Vec<(&Path, &Path)> = Vec::new();
    let mut bin = outcome.records.is_empty();
    for r in &outcome.records {
        match r {
            OpRecord::Created { path } | OpRecord::Copied { to: path, .. } => {
                changes.push((path, path))
            }
            OpRecord::DeletedForever { path } => {
                bin = true;
                changes.push((path, path));
            }
            OpRecord::Moved { from, to, .. } | OpRecord::Renamed { from, to } => {
                changes.push((from, to))
            }
            OpRecord::Recycled { original, .. } => {
                bin = true;
                changes.push((original, original));
            }
            OpRecord::Restored { to, .. } => {
                bin = true;
                changes.push((to, to));
            }
        }
    }
    changes.extend(
        outcome
            .errors
            .iter()
            .filter(|e| e.path.parent().is_some())
            .map(|e| (&*e.path, &*e.path)),
    );
    apply(app, &changes, bin);
}

pub fn touch_paths<'a>(app: &mut App, paths: impl Iterator<Item = &'a PathBuf>) {
    let changes: Vec<(&Path, &Path)> = paths.map(|p| (&**p, &**p)).collect();
    apply(app, &changes, false);
}

fn apply(app: &mut App, changes: &[(&Path, &Path)], bin: bool) {
    // Usually everything is in one or two folders: compare folders once per run of equal parents.
    let mut names: Vec<(OsString, Vec<OsString>)> = Vec::new();
    let mut last: Option<(&Path, usize)> = None;
    for path in changes
        .iter()
        .flat_map(|(a, b)| if a == b { vec![*a] } else { vec![*a, *b] })
    {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            continue;
        };
        let slot = match last {
            Some((d, slot)) if d == dir => slot,
            _ => {
                let key = folder_key(dir);
                names
                    .iter()
                    .position(|(k, _)| *k == key)
                    .unwrap_or_else(|| {
                        names.push((key, Vec::new()));
                        names.len() - 1
                    })
            }
        };
        last = Some((dir, slot));
        names[slot].1.push(name.to_owned());
    }
    for pane in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
        let loc = pane.history.current();
        let pending: &mut Pending = &mut pane.inner.pending;
        match loc {
            Location::Folder(dir) => {
                let key = folder_key(dir);
                if let Some((_, touched)) = names.iter().find(|(k, _)| *k == key) {
                    pending.touched.extend(touched.iter().cloned());
                }
            }
            Location::Search { .. } => pending.paths.extend(
                changes
                    .iter()
                    .map(|(a, b)| (a.to_path_buf(), b.to_path_buf())),
            ),
            Location::RecycleBin => pending.relist |= bin,
            _ => {}
        }
    }
}

/// Run something slow on a worker thread; its result is applied on the UI thread.
pub fn background(app: &App, work: impl FnOnce() -> Option<Then> + Send + 'static) {
    let (tx, wake) = (app.panes.tx.clone(), app.wake());
    pool::run(move || {
        if let Some(then) = work() {
            let _ = tx.send(then);
            wake();
        }
    });
}

pub fn toast(text: impl Into<String>) -> Action {
    Action::Toast {
        text: text.into(),
        error: true,
    }
}

/// For calls that only need to report failures.
pub fn try_in_background(app: &App, work: impl FnOnce() -> Result<(), String> + Send + 'static) {
    background(app, move || {
        work()
            .err()
            .map(|e| Box::new(move |_: &egui::Context, app: &mut App| app.push(toast(e))) as Then)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_part_of_an_undo_is_kept() {
        let p = |s: &str| PathBuf::from(s);
        let request = OpRequest::Batch(vec![
            OpRequest::MoveExact {
                pairs: vec![(p(r"C:\b\1"), p(r"C:\a\1")), (p(r"C:\b\2"), p(r"C:\a\2"))],
            },
            OpRequest::Delete {
                paths: vec![p(r"C:\n")],
                permanent: false,
            },
        ]);
        let mut outcome = OpOutcome {
            records: vec![
                OpRecord::Moved {
                    from: p(r"C:\B\1"),
                    to: p(r"C:\a\1"),
                    replaced: false,
                },
                OpRecord::Recycled {
                    original: p(r"C:\n"),
                    physical: p(r"C:\r"),
                },
            ],
            ..Default::default()
        };
        assert_eq!(remaining(request.clone(), &outcome), None, "complete");
        outcome.aborted = true;
        let rest = OpRequest::Batch(vec![OpRequest::MoveExact {
            pairs: vec![(p(r"C:\b\2"), p(r"C:\a\2"))],
        }]);
        assert_eq!(remaining(request.clone(), &outcome), Some(rest));
        outcome.records.clear();
        assert_eq!(
            remaining(request.clone(), &outcome),
            Some(request),
            "nothing happened"
        );
    }
}
