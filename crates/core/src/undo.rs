use crate::location::identity;
use crate::ops::{OpOutcome, OpRecord, OpRequest};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 100;

/// Facts that tell whether an item is still what an operation left behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub is_dir: bool,
    pub size: u64,
    /// FILETIME; 0 for folders, whose time also changes for reasons that don't matter here.
    pub modified: u64,
    /// Folders: digest of what they contain (possibly only of the first few thousand items).
    pub contents: u64,
}

/// `None`: there was nothing at this path.
pub type Stamps = Vec<(PathBuf, Option<Stamp>)>;

/// Only the side that matches the stack the entry came from carries work: `undo` after `pop_undo`, `redo` after
/// `pop_redo`. The other one is an empty batch, because its real content is known only once this side has run.
#[derive(Clone, Debug)]
pub struct UndoEntry {
    /// Never used twice. Labels are not unique: two operations are often called the same.
    pub id: u64,
    /// "Rename", "Move 3 items", ...
    pub label: String,
    pub undo: OpRequest,
    pub redo: OpRequest,
    /// The operation can't be undone at all. The entry only keeps Ctrl+Z from reaching for something older unnoticed.
    pub barrier: bool,
    /// A barrier in front of the part of the operation that can be undone after all.
    pub partly: bool,
    /// Items of the operation that can't be brought back (replaced, merged or deleted for good).
    pub lost: usize,
    /// State of the `at_risk` paths when the operation had ended. `None`: still being collected.
    pub stamps: Option<Stamps>,
    /// Has been tried and achieved nothing.
    pub failed: bool,
    /// Once undone, it cannot be done again: that would need checks that only the original operation makes.
    pub no_redo: bool,
}

/// Bounded undo/redo stacks (100 entries).
#[derive(Default)]
pub struct UndoStack {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    last_id: u64,
    changes: u64,
}

/// Items that this request recycles or moves away from where they are. Also those in the Trash of a Mac: once that has been
/// emptied, something else can get the same name there.
pub fn at_risk(request: &OpRequest) -> Vec<PathBuf> {
    let mut out = Vec::new();
    visit(request, &mut |step| match step {
        OpRequest::Delete { paths, .. } => out.extend(paths.iter().cloned()),
        OpRequest::MoveExact { pairs } => out.extend(pairs.iter().map(|(from, _)| from.clone())),
        #[cfg(not(windows))]
        OpRequest::Restore { items } => out.extend(items.iter().map(|(from, _)| from.clone())),
        _ => {}
    });
    out
}

fn visit<'a>(request: &'a OpRequest, f: &mut dyn FnMut(&'a OpRequest)) {
    match request {
        OpRequest::Batch(steps) => steps.iter().for_each(|s| visit(s, f)),
        other => f(other),
    }
}

/// Every path that an undo or redo request reads or writes.
fn paths_of(request: &OpRequest) -> Vec<&Path> {
    let mut out: Vec<&Path> = Vec::new();
    visit(request, &mut |step| match step {
        OpRequest::Delete { paths, .. } => out.extend(paths.iter().map(PathBuf::as_path)),
        OpRequest::MoveExact { pairs } | OpRequest::Restore { items: pairs } => {
            out.extend(pairs.iter().flat_map(|(a, b)| [a.as_path(), b.as_path()]));
        }
        _ => {}
    });
    out
}

/// Places whose former content is gone for good.
struct Destroyed {
    exact: HashSet<Vec<u8>>,
    /// Their ancestors.
    above: HashSet<Vec<u8>>,
}

impl Destroyed {
    fn by(outcome: &OpOutcome) -> Self {
        let mut all = Self {
            exact: HashSet::new(),
            above: HashSet::new(),
        };
        for record in &outcome.records {
            match record {
                OpRecord::Copied {
                    to, replaced: true, ..
                } => all.add(to),
                // The source is gone as well, and there is no way back to it.
                OpRecord::Moved {
                    from,
                    to,
                    replaced: true,
                } => {
                    all.add(from);
                    all.add(to);
                }
                OpRecord::DeletedForever { path } => all.add(path),
                _ => {}
            }
        }
        all
    }
    fn add(&mut self, path: &Path) {
        let key = flat_key(path);
        for end in prefixes(&key) {
            self.above.insert(key[..end].to_vec());
        }
        self.exact.insert(key);
    }
    /// Is this place one of them, inside one of them, or around one of them?
    fn concerns(&self, path: &Path) -> bool {
        let key = flat_key(path);
        self.above.contains(&key)
            || self.exact.contains(&key)
            || prefixes(&key).any(|end| self.exact.contains(&key[..end]))
    }
}

/// Components, each closed by a zero byte (which no name can contain).
pub(crate) fn flat_key(path: &Path) -> Vec<u8> {
    let mut key = Vec::new();
    for component in identity(path) {
        key.extend(component);
        key.push(0);
    }
    key
}

/// Lengths of the keys of all real ancestors.
fn prefixes(key: &[u8]) -> impl Iterator<Item = usize> + '_ {
    key.iter()
        .enumerate()
        .filter(|(_, b)| **b == 0)
        .map(|(i, _)| i + 1)
        .filter(|&end| end < key.len())
}

/// Derive the inverse of what actually happened. Rules:
/// created/copied (not `replaced`) -> recycle the new item; moved/renamed -> MoveExact back, in reverse order;
/// recycled -> Restore; restored -> recycle. Items with `replaced: true` and permanent deletions are not undoable and are left out.
/// `None` when nothing can be undone. Undo must never permanently delete or overwrite anything.
pub fn invert(outcome: &OpOutcome) -> Option<OpRequest> {
    // What lies at such a path now is a mix of old and new content (or a merged folder), so no other record may touch it.
    let replaced: HashSet<_> = outcome
        .records
        .iter()
        .filter_map(|r| match r {
            OpRecord::Copied {
                to, replaced: true, ..
            }
            | OpRecord::Moved {
                to, replaced: true, ..
            } => Some(identity(to)),
            _ => None,
        })
        .collect();
    let is_replaced = |path: &Path| !replaced.is_empty() && replaced.contains(&identity(path));

    let mut steps: Vec<OpRequest> = Vec::new();
    for record in outcome.records.iter().rev() {
        match record {
            OpRecord::Copied { replaced: true, .. }
            | OpRecord::Moved { replaced: true, .. }
            | OpRecord::DeletedForever { .. } => {}
            OpRecord::Created { path: new }
            | OpRecord::Copied { to: new, .. }
            | OpRecord::Restored { to: new, .. } => {
                if is_replaced(new) {
                    continue;
                }
                if let Some(OpRequest::Delete { paths, .. }) = steps.last_mut() {
                    paths.push(new.clone());
                } else {
                    steps.push(OpRequest::Delete {
                        paths: vec![new.clone()],
                        permanent: false,
                    });
                }
            }
            OpRecord::Moved { from, to, .. } | OpRecord::Renamed { from, to } => {
                if is_replaced(from) || is_replaced(to) {
                    continue;
                }
                let pair = (to.clone(), from.clone());
                if let Some(OpRequest::MoveExact { pairs }) = steps.last_mut() {
                    pairs.push(pair);
                } else {
                    steps.push(OpRequest::MoveExact { pairs: vec![pair] });
                }
            }
            OpRecord::Recycled { original, physical } => {
                if is_replaced(original) {
                    continue;
                }
                let item = (physical.clone(), original.clone());
                if let Some(OpRequest::Restore { items }) = steps.last_mut() {
                    items.push(item);
                } else {
                    steps.push(OpRequest::Restore { items: vec![item] });
                }
            }
        }
    }
    match steps.len() {
        0 | 1 => steps.pop(),
        _ => Some(OpRequest::Batch(steps)),
    }
}

impl UndoStack {
    /// Record a finished user operation (clears redo). An operation that changed nothing leaves both stacks alone.
    /// Older entries that reach into places whose content was replaced or destroyed are dropped: they would now act on
    /// something else. Returns the id of the new entry if the operation can be undone.
    pub fn push(&mut self, label: String, outcome: &OpOutcome) -> Option<u64> {
        if outcome.records.is_empty() {
            if outcome.not_undoable {
                self.barrier(label);
            }
            return None;
        }
        self.changes += 1;
        self.redo.clear();
        let destroyed = Destroyed::by(outcome);
        if !destroyed.exact.is_empty() {
            self.undo
                .retain(|e| !paths_of(&e.undo).iter().any(|p| destroyed.concerns(p)));
        }
        let id = self.redone(label.clone(), outcome);
        if id.is_none() || outcome.not_undoable {
            // An id would invite to undo the rest without a word.
            self.barrier(label);
            if let (Some(_), Some(entry)) = (id, self.undo.last_mut()) {
                entry.partly = true;
            }
            return None;
        }
        id
    }
    /// Like `push`, but there is no redo after the undo.
    pub fn push_without_redo(&mut self, label: String, outcome: &OpOutcome) -> Option<u64> {
        let before = self.last_id;
        let id = self.push(label, outcome);
        for entry in self.undo.iter_mut().filter(|e| e.id > before) {
            entry.no_redo = true;
        }
        id
    }
    /// What was undone cannot be redone. Neither can what was undone before that: it was built on it.
    pub fn forget_redo(&mut self) {
        self.redo.clear();
    }
    /// Grows with every new operation, but not with undo and redo. An entry that was taken out must not come back, nor be
    /// carried out, when this has changed in the meantime: it would be out of turn.
    pub fn changes(&self) -> u64 {
        self.changes
    }
    /// Something was done that can't be undone. The next Ctrl+Z says so instead of undoing something older.
    pub fn barrier(&mut self, label: String) {
        self.changes += 1;
        self.redo.clear();
        let entry = UndoEntry {
            barrier: true,
            stamps: Some(Vec::new()),
            ..self.entry(label)
        };
        push_bounded(&mut self.undo, entry);
    }
    /// Nothing can be restored from the Recycle Bin any more.
    pub fn bin_emptied(&mut self, label: String) {
        self.undo.retain(|e| {
            let mut restores = false;
            visit(&e.undo, &mut |step| {
                restores |= matches!(step, OpRequest::Restore { .. })
            });
            !restores
        });
        // The operation itself may have been noted as final already.
        let noted = |e: &UndoEntry| e.barrier && e.label == label;
        if !self.undo.last().is_some_and(noted) {
            self.barrier(label);
        }
    }
    fn entry(&mut self, label: String) -> UndoEntry {
        self.last_id += 1;
        UndoEntry {
            id: self.last_id,
            label,
            undo: nothing(),
            redo: nothing(),
            barrier: false,
            partly: false,
            lost: 0,
            stamps: None,
            failed: false,
            no_redo: false,
        }
    }
    /// Take the request to run for Ctrl+Z. After it finishes call `undone` with its real outcome.
    pub fn pop_undo(&mut self) -> Option<UndoEntry> {
        self.undo.pop()
    }
    /// The undo ran: derive the redo step from its actual outcome (paths, e.g. in the Recycle Bin, differ every time).
    /// Returns the id of the redo entry.
    pub fn undone(&mut self, label: String, outcome: &OpOutcome) -> Option<u64> {
        let redo = invert(outcome)?;
        let entry = UndoEntry {
            redo,
            ..self.entry(label)
        };
        push_bounded(&mut self.redo, entry);
        Some(self.last_id)
    }
    pub fn pop_redo(&mut self) -> Option<UndoEntry> {
        self.redo.pop()
    }
    /// The redo ran: put its inverse back on the undo stack, keeping the remaining redo entries. Returns the id of the entry.
    pub fn redone(&mut self, label: String, outcome: &OpOutcome) -> Option<u64> {
        let undo = invert(outcome)?;
        let entry = UndoEntry {
            undo,
            lost: lost(outcome),
            ..self.entry(label)
        };
        push_bounded(&mut self.undo, entry);
        Some(self.last_id)
    }
    /// Put back an entry from `pop_undo` whose request achieved nothing (cancelled or failed), so it can be retried.
    pub fn restore_undo(&mut self, entry: UndoEntry) {
        push_bounded(&mut self.undo, entry);
    }
    /// Same for an entry from `pop_redo`.
    pub fn restore_redo(&mut self, entry: UndoEntry) {
        push_bounded(&mut self.redo, entry);
    }
    /// Id of the newest entry whose stamps have not been collected.
    pub fn unstamped(&self) -> Option<u64> {
        let waiting = |e: &&UndoEntry| !e.barrier && e.stamps.is_none();
        let mut all = self.undo.iter().rev().chain(self.redo.iter().rev());
        all.find(waiting).map(|e| e.id)
    }
    /// The `at_risk` paths of an entry that still needs its stamps.
    pub fn to_stamp(&self, id: u64) -> Option<Vec<PathBuf>> {
        let undo = self.undo.iter().find(|e| e.id == id).map(|e| &e.undo);
        undo.or_else(|| self.redo.iter().find(|e| e.id == id).map(|e| &e.redo))
            .map(at_risk)
    }
    pub fn set_stamps(&mut self, id: u64, stamps: Stamps) {
        if let Some(e) = self
            .undo
            .iter_mut()
            .chain(&mut self.redo)
            .find(|e| e.id == id)
        {
            e.stamps = Some(stamps);
        }
    }
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|e| e.label.as_str())
    }
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|e| e.label.as_str())
    }
    /// The operation that Ctrl+Z would undo now. `None` also if the newest one can't be undone.
    pub fn undo_id(&self) -> Option<u64> {
        self.undo.last().filter(|e| !e.barrier).map(|e| e.id)
    }
}

/// Number of items an undo can't bring back.
fn lost(outcome: &OpOutcome) -> usize {
    let gone = |r: &&OpRecord| {
        matches!(
            r,
            OpRecord::Copied { replaced: true, .. }
                | OpRecord::Moved { replaced: true, .. }
                | OpRecord::DeletedForever { .. }
        )
    };
    outcome.records.iter().filter(gone).count()
}

fn nothing() -> OpRequest {
    OpRequest::Batch(Vec::new())
}

fn push_bounded(stack: &mut Vec<UndoEntry>, entry: UndoEntry) {
    if stack.len() >= MAX_ENTRIES {
        stack.remove(0);
    }
    stack.push(entry);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{self, Rng};

    fn p(s: &str) -> PathBuf {
        testutil::path(&format!(r"C:\t\{s}"))
    }
    fn outcome(records: Vec<OpRecord>) -> OpOutcome {
        OpOutcome {
            records,
            ..Default::default()
        }
    }
    fn moved(from: &str, to: &str, replaced: bool) -> OpRecord {
        OpRecord::Moved {
            from: p(from),
            to: p(to),
            replaced,
        }
    }
    fn renamed(from: &str, to: &str) -> OpRecord {
        OpRecord::Renamed {
            from: p(from),
            to: p(to),
        }
    }
    fn recycle(paths: &[&str]) -> OpRequest {
        OpRequest::Delete {
            paths: paths.iter().map(|s| p(s)).collect(),
            permanent: false,
        }
    }

    #[test]
    fn single_kinds() {
        let one = |r| invert(&outcome(vec![r]));
        assert_eq!(
            one(OpRecord::Created { path: p("n") }),
            Some(recycle(&["n"]))
        );
        assert_eq!(
            one(OpRecord::Copied {
                from: p("a"),
                to: p("b"),
                replaced: false
            }),
            Some(recycle(&["b"]))
        );
        assert_eq!(
            one(OpRecord::Copied {
                from: p("a"),
                to: p("b"),
                replaced: true
            }),
            None
        );
        assert_eq!(
            one(moved("a", "b", false)),
            Some(OpRequest::MoveExact {
                pairs: vec![(p("b"), p("a"))]
            })
        );
        assert_eq!(one(moved("a", "b", true)), None);
        assert_eq!(one(OpRecord::DeletedForever { path: p("a") }), None);
        assert_eq!(
            one(OpRecord::Recycled {
                original: p("a"),
                physical: p("$R1")
            }),
            Some(OpRequest::Restore {
                items: vec![(p("$R1"), p("a"))]
            })
        );
        assert_eq!(
            one(OpRecord::Restored {
                physical: p("$R1"),
                to: p("a")
            }),
            Some(recycle(&["a"]))
        );
        assert_eq!(invert(&OpOutcome::default()), None);
    }

    #[test]
    fn reverse_order_and_batches() {
        let got = invert(&outcome(vec![
            renamed("a", "t"),
            renamed("b", "a"),
            renamed("t", "b"),
        ]));
        let pairs = vec![(p("b"), p("t")), (p("a"), p("b")), (p("t"), p("a"))];
        assert_eq!(got, Some(OpRequest::MoveExact { pairs }));

        // Folder created, then filled by a move: the contents must leave before the folder is recycled.
        let got = invert(&outcome(vec![
            OpRecord::Created { path: p("d") },
            moved("x", r"d\x", false),
        ]));
        let expected = vec![
            OpRequest::MoveExact {
                pairs: vec![(p(r"d\x"), p("x"))],
            },
            recycle(&["d"]),
        ];
        assert_eq!(got, Some(OpRequest::Batch(expected)));
    }

    #[test]
    fn a_replaced_target_is_not_touched_by_other_records() {
        // a -> x, then c overwrites x: moving x back to a would put c's content there.
        let records = vec![
            moved("a", "x", false),
            moved("c", "X", true),
            moved("k", "l", false),
        ];
        assert_eq!(
            invert(&outcome(records)),
            Some(OpRequest::MoveExact {
                pairs: vec![(p("l"), p("k"))]
            })
        );
        let records = vec![
            OpRecord::Recycled {
                original: p("x"),
                physical: p("$R"),
            },
            OpRecord::Copied {
                from: p("a"),
                to: p("x"),
                replaced: true,
            },
        ];
        assert_eq!(invert(&outcome(records)), None);
    }

    fn flatten(request: &OpRequest, out: &mut Vec<OpRequest>) {
        match request {
            OpRequest::Batch(steps) => steps.iter().for_each(|s| flatten(s, out)),
            other => out.push(other.clone()),
        }
    }

    #[test]
    fn random_outcomes_yield_only_harmless_requests() {
        let mut rng = Rng::new(3);
        let names = ["a", "b", "c", "d", r"d\a", r"d\b", "E", "e"];
        for _ in 0..5000 {
            let records: Vec<OpRecord> = (0..rng.below(7))
                .map(|_| {
                    let (from, to, replaced) =
                        (p(rng.pick(&names)), p(rng.pick(&names)), rng.below(3) == 0);
                    match rng.below(7) {
                        0 => OpRecord::Created { path: to },
                        1 => OpRecord::Copied { from, to, replaced },
                        2 => OpRecord::Moved { from, to, replaced },
                        3 => OpRecord::Renamed { from, to },
                        4 => OpRecord::Recycled {
                            original: from,
                            physical: to.with_extension("R"),
                        },
                        5 => OpRecord::Restored {
                            physical: from.with_extension("R"),
                            to,
                        },
                        _ => OpRecord::DeletedForever { path: from },
                    }
                })
                .collect();
            let replaced: Vec<_> = records
                .iter()
                .filter_map(|r| match r {
                    OpRecord::Copied {
                        to, replaced: true, ..
                    }
                    | OpRecord::Moved {
                        to, replaced: true, ..
                    } => Some(identity(to)),
                    _ => None,
                })
                .collect();
            let Some(request) = invert(&outcome(records)) else {
                continue;
            };
            let mut steps = Vec::new();
            flatten(&request, &mut steps);
            assert!(!steps.is_empty());
            for step in steps {
                let touched: Vec<PathBuf> = match step {
                    OpRequest::Delete {
                        paths,
                        permanent: false,
                    } => paths,
                    OpRequest::MoveExact { pairs } => {
                        pairs.into_iter().flat_map(|(a, b)| [a, b]).collect()
                    }
                    OpRequest::Restore { items } => items.into_iter().map(|(_, to)| to).collect(),
                    other => panic!("{other:?} must never be used for undo"),
                };
                assert!(!touched.is_empty());
                assert!(touched.iter().all(|t| !replaced.contains(&identity(t))));
            }
        }
    }

    #[test]
    fn undo_redo_cycle() {
        let mut stack = UndoStack::default();
        stack.push(
            "New folder".into(),
            &outcome(vec![OpRecord::Created { path: p("n") }]),
        );
        stack.push("Rename".into(), &outcome(vec![renamed("n", "m")]));
        assert_eq!(stack.undo_label(), Some("Rename"));

        let entry = stack.pop_undo().unwrap();
        assert_eq!(
            entry.undo,
            OpRequest::MoveExact {
                pairs: vec![(p("m"), p("n"))]
            }
        );
        stack.undone(entry.label, &outcome(vec![moved("m", "n", false)]));
        let entry = stack.pop_undo().unwrap();
        stack.undone(
            entry.label,
            &outcome(vec![OpRecord::Recycled {
                original: p("n"),
                physical: p("$R1"),
            }]),
        );
        assert_eq!(
            (stack.undo_label(), stack.redo_label()),
            (None, Some("New folder"))
        );

        let entry = stack.pop_redo().unwrap();
        assert_eq!(
            entry.redo,
            OpRequest::Restore {
                items: vec![(p("$R1"), p("n"))]
            }
        );
        stack.redone(
            entry.label,
            &outcome(vec![OpRecord::Restored {
                physical: p("$R1"),
                to: p("n"),
            }]),
        );
        assert_eq!(
            (stack.undo_label(), stack.redo_label()),
            (Some("New folder"), Some("Rename"))
        );

        let entry = stack.pop_redo().unwrap();
        stack.restore_redo(entry);
        assert_eq!(stack.redo_label(), Some("Rename"));
        stack.push(
            "Cancelled".into(),
            &OpOutcome {
                aborted: true,
                ..Default::default()
            },
        );
        assert_eq!(
            stack.redo_label(),
            Some("Rename"),
            "nothing happened, so redo is still valid"
        );
        stack.push(
            "Delete".into(),
            &outcome(vec![OpRecord::DeletedForever { path: p("z") }]),
        );
        assert_eq!(
            (stack.undo_label(), stack.redo_label()),
            (Some("Delete"), None)
        );
        assert_eq!(stack.undo_id(), None);
        assert!(
            stack.pop_undo().unwrap().barrier,
            "says that it can't be undone"
        );
        assert_eq!(
            stack.undo_label(),
            Some("New folder"),
            "unrelated, so still there"
        );
    }

    #[test]
    fn some_operations_cannot_be_redone() {
        let mut stack = UndoStack::default();
        let recycled = |s: &str| OpRecord::Recycled {
            original: p(s),
            physical: p("bin"),
        };
        stack.push("older".into(), &outcome(vec![renamed("n", "m")]));
        // Nothing happened, so the older one is not concerned.
        stack.push_without_redo("nothing".into(), &outcome(vec![]));
        stack.push_without_redo("copies".into(), &outcome(vec![recycled("a")]));
        stack.push("newer".into(), &outcome(vec![renamed("x", "a")]));
        let newer = stack.pop_undo().unwrap();
        assert!(!newer.no_redo);
        stack.undone(newer.label, &outcome(vec![renamed("a", "x")]));
        let copies = stack.pop_undo().unwrap();
        assert!(copies.no_redo && copies.label == "copies");
        assert!(matches!(copies.undo, OpRequest::Restore { .. }));
        stack.forget_redo();
        assert_eq!(stack.redo_label(), None);
        assert!(!stack.pop_undo().unwrap().no_redo);

        // With a part that cannot be undone, too.
        let forever = OpRecord::DeletedForever { path: p("b") };
        let mut partly = outcome(vec![recycled("a"), forever]);
        partly.not_undoable = true;
        stack.push_without_redo("partly".into(), &partly);
        assert!(stack.pop_undo().unwrap().barrier);
        assert!(stack.pop_undo().unwrap().no_redo);
    }

    #[test]
    fn older_entries_never_act_on_other_content() {
        let old = |records| {
            let mut stack = UndoStack::default();
            stack.push("old".into(), &outcome(records));
            stack
        };
        let survives = |old_records: Vec<OpRecord>, new: OpRecord| {
            let mut stack = old(old_records);
            stack.push("new".into(), &outcome(vec![new]));
            stack.undo.iter().any(|e| e.label == "old")
        };
        let gone = |s: &str| OpRecord::DeletedForever { path: p(s) };
        // Merged: the folder now holds files of both.
        assert!(!survives(
            vec![moved(r"a\F", r"dest\F", false)],
            moved(r"b\F", r"DEST\f", true)
        ));
        // Renamed a -> x, then x was replaced.
        assert!(!survives(
            vec![renamed("a", "x")],
            moved(r"in\x", "x", true)
        ));
        // The place an item would go back to counts as well, and so does the way of a replacing item.
        assert!(!survives(vec![renamed("a", "x")], gone("A")));
        assert!(!survives(
            vec![OpRecord::Created { path: p("c") }],
            moved("c", "z", true)
        ));
        // Inside and around.
        assert!(!survives(vec![renamed(r"d\a", r"d\b")], gone("d")));
        assert!(!survives(
            vec![OpRecord::Created { path: p("d") }],
            gone(r"d\e\f")
        ));
        let recycled = |s: &str| OpRecord::Recycled {
            original: p(s),
            physical: p(r"bin\$R1"),
        };
        assert!(!survives(vec![recycled("q")], gone(r"bin\$R1")));
        // Similar names are something else.
        assert!(survives(vec![renamed("ab", "cd")], gone("a")));
        assert!(survives(vec![renamed(r"d\a", r"d\b")], gone(r"d\c")));
        // An operation that can be undone itself does not hurt older ones.
        assert!(survives(vec![renamed("a", "x")], renamed("x", "y")));
    }

    #[test]
    fn partly_undoable() {
        let mut stack = UndoStack::default();
        let records = vec![moved("a", "x", true), moved("b", "y", false)];
        let id = stack
            .push("Move 2 items".into(), &outcome(records))
            .unwrap();
        assert_eq!(stack.undo_id(), Some(id));
        assert_eq!(stack.to_stamp(id), Some(vec![p("y")]));
        stack.set_stamps(id, vec![(p("y"), None)]);
        let entry = stack.pop_undo().unwrap();
        assert_eq!(
            (entry.lost, entry.barrier, entry.stamps.is_some()),
            (1, false, true)
        );
    }

    #[test]
    fn unrecorded_changes_are_announced_first() {
        let mut stack = UndoStack::default();
        let mut out = outcome(vec![renamed("a", "b")]);
        out.not_undoable = true;
        assert_eq!(stack.push("Move".into(), &out), None);
        assert_eq!(stack.undo_id(), None);
        let first = stack.pop_undo().unwrap();
        assert!(first.barrier && first.partly);
        // The state of the rest still has to be noted.
        let rest = stack.unstamped();
        assert!(rest.is_some());
        stack.barrier("another".into());
        assert_eq!(stack.unstamped(), rest);
        stack.pop_undo();
        assert!(!stack.pop_undo().unwrap().barrier);
        out.records.clear();
        stack.push("Broken".into(), &out);
        assert!(stack.pop_undo().unwrap().barrier);
    }

    #[test]
    fn emptying_the_bin_is_announced_once() {
        let mut stack = UndoStack::default();
        let emptied = OpOutcome {
            not_undoable: true,
            ..Default::default()
        };
        stack.push("Empty".into(), &emptied);
        stack.bin_emptied("Empty".into());
        assert!(stack.pop_undo().unwrap().barrier);
        assert!(stack.pop_undo().is_none());
    }

    #[test]
    fn empty_recycle_bin_is_the_end_of_restoring() {
        let mut stack = UndoStack::default();
        stack.push("Rename".into(), &outcome(vec![renamed("a", "b")]));
        let recycled = OpRecord::Recycled {
            original: p("q"),
            physical: p("$R1"),
        };
        stack.push("Delete q".into(), &outcome(vec![recycled]));
        stack.bin_emptied("Empty Recycle Bin".into());
        assert!(stack.pop_undo().unwrap().barrier);
        assert_eq!(stack.undo_label(), Some("Rename"));
    }

    /// Unlike on Windows, names in the Trash are used again.
    #[cfg(not(windows))]
    #[test]
    fn what_is_restored_is_looked_at_first() {
        let restore = OpRequest::Restore {
            items: vec![(p("trash/a"), p("a"))],
        };
        assert_eq!(at_risk(&restore), [p("trash/a")]);
    }

    #[test]
    fn ids_tell_equal_labels_apart() {
        let mut stack = UndoStack::default();
        let made = |s: &str| outcome(vec![OpRecord::Created { path: p(s) }]);
        let first = stack.push("Copy r.docx".into(), &made("a"));
        let second = stack.push("Copy r.docx".into(), &made("b"));
        assert_ne!(first, second);
        assert_eq!(stack.undo_id(), second);
        // The newest can't be undone: a button that belongs to the older one must not work now.
        stack.push(
            "Copy r.docx".into(),
            &outcome(vec![OpRecord::Copied {
                from: p("s"),
                to: p("t"),
                replaced: true,
            }]),
        );
        assert_eq!(stack.undo_id(), None);
    }

    #[test]
    fn bounded() {
        let mut stack = UndoStack::default();
        for i in 0..250 {
            stack.push(i.to_string(), &outcome(vec![renamed("a", "b")]));
        }
        assert_eq!(stack.undo.len(), MAX_ENTRIES);
        assert_eq!(stack.undo[0].label, "150");
    }

    /// Two items of one name, of which the second has replaced the first: what is there now belongs to neither place.
    #[cfg(target_os = "macos")]
    #[test]
    fn letters_with_marks_are_the_same_however_they_are_stored() {
        let (one, two) = ("dst/\u{439}", "dst/\u{438}\u{306}");
        let both = outcome(vec![moved("one", one, false), moved("two", two, true)]);
        assert_eq!(invert(&both), None);
        let mut stack = UndoStack::default();
        stack.push("Move".into(), &outcome(vec![moved("one", one, false)]));
        stack.push("Move".into(), &outcome(vec![moved("two", two, true)]));
        assert!(stack.undo.iter().all(|e| e.barrier));
    }
}
