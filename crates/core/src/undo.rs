use crate::location::identity;
use crate::ops::{OpOutcome, OpRecord, OpRequest};
use std::collections::HashSet;
use std::path::Path;

const MAX_ENTRIES: usize = 100;

/// Only the side that matches the stack the entry came from carries work: `undo` after `pop_undo`, `redo` after
/// `pop_redo`. The other one is an empty batch, because its real content is known only once this side has run.
#[derive(Clone, Debug)]
pub struct UndoEntry {
    /// "Rename", "Move 3 items", ...
    pub label: String,
    pub undo: OpRequest,
    pub redo: OpRequest,
}

/// Bounded undo/redo stacks (100 entries).
#[derive(Default)]
pub struct UndoStack {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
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
    pub fn push(&mut self, label: String, outcome: &OpOutcome) {
        if outcome.records.is_empty() {
            return;
        }
        self.redo.clear();
        self.redone(label, outcome);
    }
    /// Take the request to run for Ctrl+Z. After it finishes call `undone` with its real outcome.
    pub fn pop_undo(&mut self) -> Option<UndoEntry> {
        self.undo.pop()
    }
    /// The undo ran: derive the redo step from its actual outcome (paths, e.g. in the Recycle Bin, differ every time).
    pub fn undone(&mut self, label: String, outcome: &OpOutcome) {
        if let Some(redo) = invert(outcome) {
            push_bounded(
                &mut self.redo,
                UndoEntry {
                    label,
                    undo: nothing(),
                    redo,
                },
            );
        }
    }
    pub fn pop_redo(&mut self) -> Option<UndoEntry> {
        self.redo.pop()
    }
    /// The redo ran: put its inverse back on the undo stack, keeping the remaining redo entries.
    pub fn redone(&mut self, label: String, outcome: &OpOutcome) {
        if let Some(undo) = invert(outcome) {
            push_bounded(
                &mut self.undo,
                UndoEntry {
                    label,
                    undo,
                    redo: nothing(),
                },
            );
        }
    }
    /// Put back an entry from `pop_undo` whose request achieved nothing (cancelled or failed), so it can be retried.
    pub fn restore_undo(&mut self, entry: UndoEntry) {
        push_bounded(&mut self.undo, entry);
    }
    /// Same for an entry from `pop_redo`.
    pub fn restore_redo(&mut self, entry: UndoEntry) {
        push_bounded(&mut self.redo, entry);
    }
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|e| e.label.as_str())
    }
    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|e| e.label.as_str())
    }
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
    use crate::testutil::Rng;
    use std::path::PathBuf;

    fn p(s: &str) -> PathBuf {
        Path::new(r"C:\t").join(s)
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
            (Some("New folder"), None)
        );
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
}
