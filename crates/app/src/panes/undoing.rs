//! Ctrl+Z and Ctrl+Y, one after the other. Undo acts on whatever lies at a path *now*, so before anything is recycled or
//! moved back it is compared with what the operation left behind; if it has changed since, the user decides.
use super::ops::{self, Kind, OpInner, Prepared, background, folder_key, toast};
use crate::state::App;
use crate::{Action, chrome};
use fx_core::entry::Entry;
use fx_core::i18n::{tr, trf, trn};
use fx_core::ops::OpRequest;
use fx_core::undo::{Stamp, Stamps, UndoEntry, at_risk};
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

/// Items looked at to recognise changes inside folders, per operation.
const MAX_CONTENTS: usize = 20_000;
/// A held-down Ctrl+Z must not go on for minutes.
const MAX_WAITING: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Step {
    redo: bool,
    /// Only if this is still the newest operation.
    only: Option<u64>,
    /// `UndoStack::changes` when the key was pressed: what it meant was the newest operation at that time.
    asked_at: u64,
}

struct Asked {
    entry: UndoEntry,
    redo: bool,
    changed: Vec<PathBuf>,
    /// The question is on screen (another dialog may have to be closed first).
    shown: bool,
}

#[derive(Default)]
pub struct Undoing {
    waiting: VecDeque<Step>,
    /// Between taking an entry and the end of its operation. Two undos at once could get in each other's way.
    busy: bool,
    /// `UndoStack::changes` when the current entry was taken.
    since: u64,
    asked: Option<Asked>,
    /// Entries whose stamps are being collected, and where.
    pub(super) stamping: Vec<(u64, Vec<PathBuf>)>,
    /// Operations waiting for that.
    held: Vec<Prepared>,
}

pub fn request(app: &mut App, redo: bool, only: Option<u64>) {
    if chrome::native_command_running(app) {
        // Its result is not known yet, so undo would reach for something older.
        app.push(Action::Toast {
            text: tr("Wait until the command from Windows' menu has finished.").into(),
            error: false,
        });
        return;
    }
    let asked_at = app.undo.changes();
    let waiting = &mut app.panes.undoing.waiting;
    if waiting.len() < MAX_WAITING {
        let step = Step {
            redo,
            only,
            asked_at,
        };
        waiting.push_back(step);
    }
    advance(app);
}

/// Record what a new undo or redo entry is about, while nobody has touched it yet.
pub fn stamp(app: &mut App, id: Option<u64>) {
    let Some((id, paths)) = id.and_then(|id| Some((id, app.undo.to_stamp(id)?))) else {
        return;
    };
    let stamping = &mut app.panes.undoing.stamping;
    if stamping.iter().any(|(other, _)| *other == id) {
        return;
    }
    stamping.push((id, paths.clone()));
    background(app, move || {
        // Without stamps, undo asks. Without an answer, the operations held back would wait for ever.
        let stamps = catch_unwind(AssertUnwindSafe(|| collect(paths))).unwrap_or_default();
        Some(Box::new(move |_, app| {
            app.undo.set_stamps(id, stamps);
            stamped(app, id);
        }))
    });
}

pub(super) fn stamped(app: &mut App, id: u64) {
    app.panes.undoing.stamping.retain(|(other, _)| *other != id);
    for op in std::mem::take(&mut app.panes.undoing.held) {
        launch_or_hold(app, op);
    }
    advance(app);
}

/// Start an operation, but not before the items it is about to change have been recorded for the undo of the previous
/// one. That takes a moment only. Otherwise undo would find them different later on, and ask for no reason.
pub fn launch_or_hold(app: &mut App, op: Prepared) {
    let undoing = &app.panes.undoing;
    let mut before = Area::default();
    undoing
        .stamping
        .iter()
        .for_each(|(_, paths)| before.add(paths.iter().map(PathBuf::as_path)));
    // Their order must stay the same, too.
    undoing
        .held
        .iter()
        .for_each(|op| before.add(changed_by(&op.request)));
    if before.touches(&changed_by(&op.request)) {
        app.panes.undoing.held.push(op);
    } else {
        ops::launch(app, op);
    }
}

pub fn held(app: &App) -> usize {
    app.panes.undoing.held.len()
}

/// Operations are held, or undos wait for their turn or are at work.
pub fn is_pending(app: &App) -> bool {
    let undoing = &app.panes.undoing;
    undoing.busy || !undoing.waiting.is_empty() || !undoing.held.is_empty()
}

/// The window is about to close.
pub fn drop_held(app: &mut App) {
    app.panes.undoing.held.clear();
}

/// Paths, and folders whose content changes.
fn changed_by(request: &OpRequest) -> Vec<&Path> {
    fn collect<'a>(request: &'a OpRequest, out: &mut Vec<&'a Path>) {
        match request {
            OpRequest::Copy { dest_dir, .. }
            | OpRequest::CreateShortcuts { dest_dir, .. }
            | OpRequest::Extract { dest_dir, .. } => out.push(dest_dir),
            OpRequest::Move {
                sources, dest_dir, ..
            } => {
                out.push(dest_dir);
                out.extend(sources.iter().map(PathBuf::as_path));
            }
            OpRequest::Delete { paths, .. } => out.extend(paths.iter().map(PathBuf::as_path)),
            OpRequest::Rename { renames } => out.extend(renames.iter().map(|(p, _)| p.as_path())),
            OpRequest::CreateFolder { parent, .. } | OpRequest::CreateFile { parent, .. } => {
                out.push(parent)
            }
            OpRequest::Restore { items: pairs } | OpRequest::MoveExact { pairs } => {
                out.extend(pairs.iter().flat_map(|(a, b)| [a.as_path(), b.as_path()]))
            }
            OpRequest::Compress { zip, .. } => out.push(zip),
            OpRequest::Batch(steps) => steps.iter().for_each(|s| collect(s, out)),
            OpRequest::EmptyTrash { items, .. } => {
                out.extend(items.iter().map(|i| i.path.as_path()));
            }
            OpRequest::Sync(plan) => {
                out.extend(plan.folders.iter().map(PathBuf::as_path));
                out.extend(plan.copies.iter().map(|c| c.0.as_path()));
                out.extend(plan.replace.iter().map(|r| r.target.path.as_path()));
                out.extend(plan.recycle.iter().map(|s| s.path.as_path()));
            }
            OpRequest::RecycleCopies(groups) => {
                let copies = groups.iter().flat_map(|g| &g.remove);
                out.extend(copies.map(|f| f.path.as_path()));
            }
            OpRequest::EmptyRecycleBin => {}
        }
    }
    let mut out = Vec::new();
    collect(request, &mut out);
    out
}

/// Items with everything inside them, and the folders that lead to them.
#[derive(Default)]
struct Area {
    items: HashSet<OsString>,
    above: HashSet<OsString>,
}

impl Area {
    fn add<'a>(&mut self, paths: impl IntoIterator<Item = &'a Path>) {
        for path in paths {
            self.items.insert(folder_key(path));
            for dir in path.ancestors().skip(1) {
                // The rest is there already.
                if !self.above.insert(folder_key(dir)) {
                    break;
                }
            }
        }
    }
    fn touches(&self, paths: &[&Path]) -> bool {
        !self.items.is_empty()
            && paths.iter().any(|path| {
                self.above.contains(&folder_key(path))
                    || path
                        .ancestors()
                        .any(|p| self.items.contains(&folder_key(p)))
            })
    }
}

/// The operation of an undo or redo has ended.
pub fn finished(app: &mut App) {
    app.panes.undoing.busy = false;
    advance(app);
}

fn advance(app: &mut App) {
    while !app.panes.undoing.busy {
        let Some(&step) = app.panes.undoing.waiting.front() else {
            return;
        };
        let other = step.only.is_some() && step.only != app.undo.undo_id();
        if other || step.asked_at != app.undo.changes() {
            app.panes.undoing.waiting.pop_front();
            app.push(toast(tr(
                "Nothing was undone, because another operation has finished in the meantime.",
            )));
            continue;
        }
        let entry = if step.redo {
            app.undo.pop_redo()
        } else {
            app.undo.pop_undo()
        };
        let Some(entry) = entry else {
            app.panes.undoing.waiting.pop_front();
            continue;
        };
        if entry.barrier {
            app.panes.undoing.waiting.pop_front();
            let text = if entry.partly {
                trf(
                    "“{action}” can't be undone completely. Undo once more takes back the part that can.",
                    &[("action", &entry.label)],
                )
            } else {
                trf("“{action}” can't be undone.", &[("action", &entry.label)])
            };
            app.push(Action::Toast { text, error: false });
            continue;
        }
        let Some(stamps) = entry.stamps.clone() else {
            // Finished a moment ago: go on when its state is known.
            if step.redo {
                app.undo.restore_redo(entry)
            } else {
                app.undo.restore_undo(entry)
            }
            return;
        };
        app.panes.undoing.waiting.pop_front();
        app.panes.undoing.busy = true;
        app.panes.undoing.since = app.undo.changes();
        let paths = at_risk(if step.redo { &entry.redo } else { &entry.undo });
        background(app, move || {
            let changed = compare(paths, &stamps);
            Some(Box::new(move |_, app| {
                if changed.is_empty() {
                    run(app, entry, step.redo);
                } else {
                    let asked = Asked {
                        entry,
                        redo: step.redo,
                        changed,
                        shown: false,
                    };
                    app.panes.undoing.asked = Some(asked);
                }
            }))
        });
    }
}

/// Another operation has finished while the current entry was away from its stack.
pub fn overtaken(app: &App) -> bool {
    app.undo.changes() != app.panes.undoing.since
}

/// Return the current entry to its stack, unless it would be out of turn there now.
pub fn put_back(app: &mut App, entry: UndoEntry, redo: bool) {
    if overtaken(app) {
        give_up(app, &entry);
        return;
    }
    if redo {
        app.undo.restore_redo(entry)
    } else {
        app.undo.restore_undo(entry)
    }
}

fn give_up(app: &mut App, entry: &UndoEntry) {
    app.push(toast(trf("“{action}” can't be undone or redone any more, because another operation has finished since.", &[("action", &entry.label)])));
}

fn run(app: &mut App, entry: UndoEntry, redo: bool) {
    if overtaken(app) {
        give_up(app, &entry);
        app.panes.undoing.busy = false;
        advance(app);
        return;
    }
    let (kind, request) = if redo {
        (Kind::Redo, entry.redo.clone())
    } else {
        (Kind::Undo, entry.undo.clone())
    };
    let pane = app.pane().id;
    let label = entry.label.clone();
    let inner = OpInner {
        kind,
        entry: Some(entry),
        ..OpInner::for_pane(pane)
    };
    ops::start(app, label, request, inner);
}

/// Bring the question on screen; no answer, for whatever reason, means no.
pub fn pump(app: &mut App) {
    let open = chrome::dialog_open(app);
    let Some(asked) = &mut app.panes.undoing.asked else {
        return;
    };
    if !asked.shown {
        if !open {
            asked.shown = true;
            let label = asked.entry.label.clone();
            let action = Action::ConfirmUndo {
                label,
                redo: asked.redo,
                changed: asked.changed.clone(),
            };
            app.push(action);
        }
    } else if !open {
        answer(app, false);
    }
}

pub fn answer(app: &mut App, yes: bool) {
    let Some(asked) = app.panes.undoing.asked.take() else {
        return;
    };
    if yes {
        run(app, asked.entry, asked.redo);
    } else {
        put_back(app, asked.entry, asked.redo);
        // Whoever says no doesn't want the older ones undone either.
        app.panes.undoing.waiting.clear();
        app.panes.undoing.busy = false;
    }
}

/// Tell about the part of an operation that undo could not reach.
pub fn report_lost(app: &mut App, label: &str, lost: usize) {
    if lost > 0 {
        app.push(toast(trn(lost as u64, "“{action}” was undone only in part: {n} item had replaced something or had been deleted for good.", "“{action}” was undone only in part: {n} items had replaced something or had been deleted for good.", &[("action", &label)])));
    }
}

fn collect(paths: Vec<PathBuf>) -> Stamps {
    let mut budget = MAX_CONTENTS;
    let with_stamp = |p: PathBuf| {
        let stamp = stamp_of(&p, &mut budget);
        (p, stamp)
    };
    paths.into_iter().map(with_stamp).collect()
}

/// Paths where something else is now than the operation left there. Vanished items are not listed: nothing can happen to
/// them, and the operation reports them.
fn compare(paths: Vec<PathBuf>, before: &Stamps) -> Vec<PathBuf> {
    let mut budget = MAX_CONTENTS;
    // In the same order as when they were collected, so that the budget covers the same items.
    let changed: HashSet<&PathBuf> = before
        .iter()
        .filter(|(path, old)| {
            let now = stamp_of(path, &mut budget);
            now.is_some() && now != *old
        })
        .map(|(path, _)| path)
        .collect();
    let known: HashSet<&PathBuf> = before.iter().map(|(path, _)| path).collect();
    paths
        .into_iter()
        .filter(|p| changed.contains(p) || !known.contains(p))
        .collect()
}

/// USB sticks and some servers note times in whole seconds, or only every second one. A file changed just now could be
/// changed again without looking any different, unless its length tells (which it does if there is nothing in it yet).
fn may_change_unseen(entry: &Entry) -> bool {
    const SECOND: u64 = 10_000_000;
    entry.size > 0
        && entry.modified != 0
        && entry.modified.is_multiple_of(SECOND)
        && fx_core::format::now_filetime().abs_diff(entry.modified) <= 2 * SECOND
}

/// `None`: nothing is there, or nothing can be said about it. Then the user is asked.
fn stamp_of(path: &Path, budget: &mut usize) -> Option<Stamp> {
    let entry = fx_fs::list::stat(path).ok()?;
    if !entry.is_dir() {
        if may_change_unseen(&entry) {
            return None;
        }
        return Some(Stamp {
            is_dir: false,
            size: entry.size,
            modified: entry.modified,
            contents: 0,
        });
    }
    let contents = if entry.is_link() {
        0
    } else {
        digest(path, budget)
    };
    Some(Stamp {
        is_dir: true,
        size: 0,
        modified: 0,
        contents,
    })
}

/// Names, sizes and times of everything inside, as far as the budget goes.
fn digest(root: &Path, budget: &mut usize) -> u64 {
    let mut hash = DefaultHasher::new();
    let mut folders = VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = folders.pop_front() {
        let mut entries: Vec<Entry> = fx_fs::list::read_all(&dir).unwrap_or_default();
        entries.sort_unstable_by(|a, b| a.os_name().cmp(b.os_name()));
        entries.len().hash(&mut hash);
        for e in &entries {
            if *budget == 0 {
                return hash.finish();
            }
            *budget -= 1;
            e.os_name().hash(&mut hash);
            if e.is_dir() {
                // Its own time is noted with delay by the file system; what matters is inside anyway.
                if !e.is_link() {
                    folders.push_back(e.path(&dir));
                }
            } else {
                (e.size, e.modified, may_change_unseen(e)).hash(&mut hash);
            }
        }
    }
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn changes_are_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let at = |s: &str| dir.path().join(s);
        fs::create_dir_all(at("d/deep")).unwrap();
        fs::write(at("d/deep/x.txt"), "x").unwrap();
        for name in ["same.txt", "longer.txt", "gone.txt"] {
            fs::write(at(name), "1").unwrap();
        }
        let paths: Vec<PathBuf> = ["d", "same.txt", "longer.txt", "gone.txt", "later.txt"]
            .map(&at)
            .to_vec();
        let before = collect(paths.clone());
        assert!(compare(paths.clone(), &before).is_empty());
        fs::write(at("longer.txt"), "12").unwrap();
        fs::remove_file(at("gone.txt")).unwrap();
        fs::write(at("later.txt"), "somebody else's").unwrap();
        assert_eq!(
            compare(paths.clone(), &before),
            [at("longer.txt"), at("later.txt")]
        );
        fs::write(at("d/deep/x.txt"), "a day of work").unwrap();
        assert_eq!(compare(paths, &before).len(), 3, "deep inside a folder");
        let folder = collect(vec![at("d")]);
        fs::write(at("d/new"), "").unwrap();
        assert_eq!(compare(vec![at("d")], &folder), [at("d")]);
        fs::remove_dir_all(at("d")).unwrap();
        fs::write(at("d"), "").unwrap();
        assert_eq!(compare(vec![at("d")], &folder), [at("d")], "a file instead");
    }

    /// Like on a USB stick with FAT or exFAT.
    #[test]
    fn coarse_times_are_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let at = |s: &str| dir.path().join(s);
        fs::create_dir(at("d")).unwrap();
        let save = |path: &Path, text: &str, secs: u64| {
            fs::write(path, text).unwrap();
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            let file = fs::File::options().write(true).open(path).unwrap();
            file.set_modified(time).unwrap();
        };
        let (file, inside) = (at("f"), at("d/f"));
        let paths = vec![file.clone(), at("d"), at("empty"), at("old")];
        let (now, before) = loop {
            let begin = std::time::UNIX_EPOCH.elapsed().unwrap();
            let now = begin.as_secs();
            save(&file, "one", now);
            save(&inside, "one", now);
            save(&at("empty"), "", now);
            save(&at("old"), "one", now - 60);
            let before = collect(paths.clone());
            // On a computer that is busy with something else, these times may not be recent any more.
            if std::time::UNIX_EPOCH.elapsed().unwrap() - begin
                < std::time::Duration::from_millis(500)
            {
                break (now, before);
            }
        };
        save(&file, "two", now);
        save(&inside, "two", now);
        // Not asked at once, so the time looks good by then.
        std::thread::sleep(std::time::Duration::from_millis(3100));
        assert_eq!(compare(paths, &before), [file, at("d")]);
    }
}
