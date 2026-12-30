//! What goes wrong in the middle: errors of the disk, and other programs that change the same files at the worst moment.
use super::tests::*;
use super::*;
use fx_core::ops::Resolution;
use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{MetadataExt, symlink};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// `act` runs at every such moment for this item ("" = any) and may make the step fail.
pub fn interfering(
    knobs: Knobs,
    at: Moment,
    name: &'static str,
    act: impl Fn() -> Option<i32> + Send + Sync + 'static,
) -> Knobs {
    let hook = move |moment, item: &OsStr| {
        let meant = moment == at && (name.is_empty() || item == name);
        meant.then(&act).flatten()
    };
    Knobs {
        hook: Some(Arc::new(hook)),
        ..knobs
    }
}

/// Only the first time.
fn once(act: impl Fn() + Send + Sync + 'static) -> impl Fn() -> Option<i32> + Send + Sync {
    let count = AtomicU32::new(0);
    move || {
        if count.fetch_add(1, Ordering::Relaxed) == 0 {
            act();
        }
        None
    }
}

fn messages(outcome: &OpOutcome) -> String {
    let all: Vec<_> = outcome.errors.iter().map(|e| e.message.as_str()).collect();
    all.join("\n")
}

fn src_and_dst() -> (tempfile::TempDir, PathBuf) {
    let (t, d) = temp();
    write(&d.join("src/a.txt"), "new");
    fs::create_dir(d.join("dst")).unwrap();
    (t, d)
}

const ALL_MOMENTS: [Moment; 11] = [
    Moment::Planned,
    Moment::Reading,
    Moment::Checking,
    Moment::Placing,
    Moment::Replacing,
    Moment::Copied,
    Moment::Syncing,
    Moment::Removing,
    Moment::Unlinking,
    Moment::Deleting,
    Moment::Trashing,
];

/// Contents of all files below a folder.
fn contents(path: &Path) -> BTreeSet<String> {
    let files = list(path).into_iter();
    files
        .filter_map(|l| Some(l.split_once(": ")?.1.to_owned()))
        .filter(|c| c != "/" && !c.starts_with("-> "))
        .collect()
}

/// A tree with something to merge, to replace and to add.
fn mixed(d: &Path) -> Vec<PathBuf> {
    for name in [
        "a",
        "b",
        "dir/c",
        "dir/d",
        "dir/sub/e",
        "fresh/f",
        "fresh/deep/g",
    ] {
        write(&d.join("src").join(name), &format!("new {name}"));
    }
    symlink("nowhere", d.join("src/fresh/link")).unwrap();
    for name in ["b", "dir/d", "dir/z", "other"] {
        write(&d.join("dst").join(name), &format!("old {name}"));
    }
    ["a", "b", "dir", "fresh"]
        .map(|n| d.join("src").join(n))
        .into()
}

/// The disk fails, or the user stops, at the nth of each of these moments. Afterwards, whatever has not been given up is
/// there, complete, under a name of its own.
#[test]
fn failures_at_any_moment_cost_nothing() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum End {
        Error(i32),
        Cancel,
    }
    let ends = [End::Error(libc::EIO), End::Error(libc::ENOSPC), End::Cancel];
    for (way, knobs) in all_ways().into_iter().enumerate() {
        for is_move in [false, true] {
            for moment in ALL_MOMENTS {
                for end in ends {
                    for nth in [0, 1, 3, 6] {
                        let (_t, d) = temp();
                        let sources = mixed(&d);
                        let sources: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
                        let had = contents(&d);
                        let control: Arc<OnceLock<Arc<OpControl>>> = Arc::default();
                        let (count, from_hook) = (AtomicU32::new(0), control.clone());
                        let knobs = interfering(knobs.clone(), moment, "", move || {
                            if count.fetch_add(1, Ordering::Relaxed) != nth {
                                return None;
                            }
                            match end {
                                End::Error(code) => Some(code),
                                End::Cancel => {
                                    from_hook.wait().cancel();
                                    None
                                }
                            }
                        });
                        let request = if is_move { moving } else { copy };
                        let what =
                            format!("way {way} move {is_move} {moment:?} {end:?} number {nth}");
                        let handle = start_with(request(&sources, &d.join("dst")), quiet(), knobs);
                        let _ = control.set(handle.control.clone());
                        let start = std::time::Instant::now();
                        let outcome = loop {
                            let wait = std::time::Duration::from_millis(1);
                            if let Ok(outcome) = handle.outcome.recv_timeout(wait) {
                                break outcome;
                            }
                            if let Some(c) = handle.control.question() {
                                let answers = c.iter().map(|_| Resolution::Replace);
                                handle.control.answer(answers.collect());
                            }
                            assert!(start.elapsed() < PATIENCE, "{what}: hangs");
                        };
                        let has = contents(&d);
                        for lost in had.difference(&has) {
                            let given_up = ["old b", "old dir/d"].contains(&lost.as_str());
                            assert!(given_up, "{what}: lost {lost} {outcome:?}");
                        }
                        assert!(has.is_subset(&had), "{what}: {has:?}");
                        let all = list(&d);
                        assert!(!all.iter().any(|l| l.contains('~')), "{what}: {all:?}");
                        if !is_move {
                            let src = contents(&d.join("src"));
                            assert_eq!(src.len(), 7, "{what}: {src:?}");
                        }
                        // What is said to have been moved has been.
                        for record in &outcome.records {
                            if let OpRecord::Moved { from, to, replaced } = record {
                                assert!(to.exists(), "{what}: {outcome:?}");
                                assert!(*replaced || !from.exists(), "{what}: {outcome:?}");
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_target_that_changes_after_the_question_is_asked_about_again() {
    for moment in [Moment::Planned, Moment::Placing, Moment::Replacing] {
        for knobs in all_ways() {
            // Without the means to exchange two names, the last look is a moment before.
            if knobs.simple_renames && moment == Moment::Replacing {
                continue;
            }
            for is_move in [false, true] {
                let (_t, d) = src_and_dst();
                let target = d.join("dst/a.txt");
                write(&target, "shown");
                let (path, request) = (target.clone(), if is_move { moving } else { copy });
                let knobs = interfering(
                    knobs.clone(),
                    moment,
                    "",
                    once(move || fs::write(&path, "precious").unwrap()),
                );
                let mut asked = Vec::new();
                let request = request(&[&d.join("src/a.txt")], &d.join("dst"));
                let outcome = answered(request, knobs, |c| {
                    asked.push(c.target.size);
                    if asked.len() == 1 {
                        Resolution::Replace
                    } else {
                        Resolution::Skip
                    }
                });
                let what = format!("{moment:?} {outcome:?}");
                assert_eq!(asked, [5, 8], "{what}");
                assert_eq!(text(&target), "precious", "{what}");
                assert_eq!(text(&d.join("src/a.txt")), "new", "{what}");
                assert!(outcome.records.is_empty() && outcome.errors.is_empty());
                assert_eq!(names(&d.join("dst")), ["a.txt"], "{what}");
            }
        }
    }
}

#[test]
fn a_name_that_is_taken_in_the_meantime() {
    for knobs in all_ways() {
        let (_t, d) = src_and_dst();
        let source = d.join("src/a.txt");
        let taking = |knobs: &Knobs, target: PathBuf| {
            let act = once(move || write(&target, "precious"));
            interfering(knobs.clone(), Moment::Placing, "a.txt", act)
        };
        let target = d.join("dst/a.txt");
        let request = moving(&[&source], &d.join("dst"));
        let outcome = answered(request, taking(&knobs, target.clone()), |_| {
            Resolution::KeepBoth
        });
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(text(&target), "precious");
        assert_eq!(text(&d.join("dst/a (2).txt")), "new");
        // Undoing never asks and never replaces.
        write(&source, "in the way");
        let undo = fx_core::undo::invert(&outcome).unwrap();
        let outcome = run_with(undo, knobs);
        assert_eq!(messages(&outcome), disk::EXISTS);
        assert_eq!(text(&source), "in the way");
        assert_eq!(text(&d.join("dst/a (2).txt")), "new");
    }
}

#[test]
fn a_file_that_changes_while_it_is_copied() {
    for knobs in [all_ways()[1].clone(), far()] {
        for is_move in [false, true] {
            if is_move && !knobs.other_volume {
                continue;
            }
            let request = if is_move { moving } else { copy };
            let (_t, d) = src_and_dst();
            let source = d.join("src/a.txt");
            let path = source.clone();
            let act = once(move || fs::write(&path, "newer").unwrap());
            let outcome = run_with(
                request(&[&source], &d.join("dst")),
                interfering(knobs.clone(), Moment::Checking, "", act),
            );
            assert!(outcome.errors.is_empty(), "{outcome:?}");
            assert_eq!(text(&d.join("dst/a.txt")), "newer");
            assert_eq!(source.exists(), !is_move);

            // It never stops.
            let (_t, d) = src_and_dst();
            let source = d.join("src/a.txt");
            let path = source.clone();
            let count = AtomicU32::new(0);
            let act = move || {
                let count = count.fetch_add(1, Ordering::Relaxed);
                fs::write(&path, format!("version {count}")).unwrap();
                None
            };
            let outcome = run_with(
                request(&[&source], &d.join("dst")),
                interfering(knobs.clone(), Moment::Checking, "", act),
            );
            assert!(messages(&outcome).contains("kept changing"), "{outcome:?}");
            assert!(names(&d.join("dst")).is_empty() && outcome.records.is_empty());
            assert_eq!(text(&source), "version 2");
        }
    }
}

#[test]
fn an_original_that_changes_after_it_was_copied_stays() {
    for moment in [Moment::Copied, Moment::Removing, Moment::Unlinking] {
        for exchange in [false, true] {
            let (_t, d) = src_and_dst();
            write(&d.join("src/dir/a.txt"), "new");
            let source = d.join("src/dir/a.txt");
            let (path, other) = (source.clone(), d.join("other"));
            let act = once(move || {
                if exchange {
                    fs::write(&other, "precious").unwrap();
                    fs::rename(&other, &path).unwrap();
                } else {
                    fs::write(&path, "precious").unwrap();
                }
            });
            let outcome = run_with(
                moving(&[&d.join("src/dir")], &d.join("dst")),
                interfering(far(), moment, "a.txt", act),
            );
            let what = format!("{moment:?} {exchange} {outcome:?}");
            assert_eq!(text(&source), "precious", "{what}");
            assert_eq!(names(&d.join("src/dir")), ["a.txt"], "{what}");
            assert_eq!(text(&d.join("dst/dir/a.txt")), "new", "{what}");
            assert!(!outcome.errors.is_empty(), "{what}");
        }
    }
}

#[test]
fn the_original_stays_if_the_copy_is_not_certain() {
    let (_t, d) = src_and_dst();
    let source = d.join("src/a.txt");
    let request = moving(&[&source], &d.join("dst"));
    // The disk does not confirm.
    let knobs = interfering(far(), Moment::Syncing, "", || Some(libc::EIO));
    let outcome = run_with(request.clone(), knobs);
    assert!(messages(&outcome).contains("power failure"), "{outcome:?}");
    assert!(matches!(&outcome.records[..], [OpRecord::Copied { .. }]));
    assert_eq!(text(&source), "new");
    fs::remove_file(d.join("dst/a.txt")).unwrap();
    // The copy is gone again, or something else.
    for exchange in [false, true] {
        let copy = d.join("dst/a.txt");
        let act = once(move || {
            fs::remove_file(&copy).unwrap();
            if exchange {
                fs::write(&copy, "bad").unwrap();
            }
        });
        let knobs = interfering(far(), Moment::Syncing, "", act);
        let outcome = run_with(request.clone(), knobs);
        assert!(messages(&outcome).contains("disappeared"), "{outcome:?}");
        assert_eq!(text(&source), "new");
        let _ = fs::remove_file(d.join("dst/a.txt"));
    }
}

/// While the operation runs, a folder makes room for a link to another one.
#[test]
fn folders_exchanged_for_links() {
    let exchange = |d: &Path, folder: &str| {
        let (folder, aside, precious) = (d.join(folder), d.join("aside"), d.join("precious"));
        once(move || {
            fs::rename(&folder, &aside).unwrap();
            symlink(&precious, &folder).unwrap();
        })
    };
    let prepare = || {
        let (t, d) = src_and_dst();
        for name in ["src/dir/sub/x", "src/dir/sub/y", "precious/x", "precious/y"] {
            write(&d.join(name), name);
        }
        (t, d)
    };
    let intact = |d: &Path, what: &str| {
        assert_eq!(names(&d.join("precious")), ["x", "y"], "{what}");
        assert_eq!(text(&d.join("precious/x")), "precious/x", "{what}");
        assert_eq!(text(&d.join("precious/y")), "precious/y", "{what}");
    };
    for folder in ["src/dir", "src/dir/sub"] {
        for name in ["x", "y"] {
            let (_t, d) = prepare();
            let act = exchange(&d, folder);
            let knobs = interfering(Knobs::default(), Moment::Deleting, name, act);
            let outcome = run_with(delete(&[&d.join("src/dir")]), knobs);
            intact(&d, &format!("deleting, {folder}: {outcome:?}"));
            assert!(outcome.records.is_empty() && !outcome.errors.is_empty());
        }
        for moment in [Moment::Planned, Moment::Reading, Moment::Removing] {
            let (_t, d) = prepare();
            let name = if moment == Moment::Planned { "" } else { "x" };
            let knobs = interfering(far(), moment, name, exchange(&d, folder));
            let outcome = run_with(moving(&[&d.join("src/dir")], &d.join("dst")), knobs);
            intact(&d, &format!("moving, {folder}, {moment:?}: {outcome:?}"));
            let everything = contents(&d);
            assert!(everything.contains("src/dir/sub/x") && everything.contains("src/dir/sub/y"));
        }
    }
    // At the destination, nothing goes to where the link leads.
    for knobs in all_ways() {
        let (_t, d) = prepare();
        write(&d.join("dst/dir/sub/z"), "z");
        let knobs = interfering(knobs, Moment::Planned, "", exchange(&d, "dst/dir/sub"));
        let outcome = run_with(moving(&[&d.join("src/dir")], &d.join("dst")), knobs);
        intact(&d, &format!("{outcome:?}"));
        assert_eq!(names(&d.join("src/dir/sub")), ["x", "y"], "{outcome:?}");
    }
}

#[test]
fn an_item_exchanged_before_it_is_deleted_stays() {
    let (_t, d) = src_and_dst();
    let source = d.join("src/a.txt");
    let (path, other) = (source.clone(), d.join("other"));
    let act = once(move || {
        fs::write(&other, "precious").unwrap();
        fs::rename(&other, &path).unwrap();
    });
    let knobs = interfering(Knobs::default(), Moment::Deleting, "", act);
    let outcome = run_with(delete(&[&source]), knobs);
    assert_eq!(messages(&outcome), disk::CHANGED);
    assert_eq!(text(&source), "precious");
    // New things in a folder that is being deleted.
    write(&d.join("dir/a.txt"), "a");
    let new = d.join("dir/new.txt");
    let act = once(move || fs::write(&new, "precious").unwrap());
    let knobs = interfering(Knobs::default(), Moment::Deleting, "a.txt", act);
    let outcome = run_with(delete(&[&d.join("dir")]), knobs);
    assert!(
        outcome.records.is_empty() && outcome.not_undoable,
        "{outcome:?}"
    );
    assert_eq!(names(&d.join("dir")), ["new.txt"]);
}

/// The request never gets to the system here, so nothing can end up in anybody's Trash.
#[test]
fn what_the_trash_refuses_is_not_deleted() {
    let (_t, d) = src_and_dst();
    let source = d.join("src/a.txt");
    let request = OpRequest::Delete {
        paths: vec![source.clone()],
        permanent: false,
    };
    let knobs = interfering(Knobs::default(), Moment::Trashing, "", || Some(libc::EPERM));
    let outcome = run_with(request, knobs);
    assert!(outcome.records.is_empty() && outcome.errors.len() == 1);
    assert_eq!(text(&source), "new");
}

#[test]
fn names_that_differ_only_in_case_or_spelling() {
    for knobs in all_ways() {
        for (new, old) in [("A.txt", "a.txt"), ("\u{e9}", "e\u{301}")] {
            for answer in [Resolution::Replace, Resolution::Skip, Resolution::KeepBoth] {
                let (_t, d) = temp();
                write(&d.join("src").join(new), "new");
                write(&d.join("dst").join(old), "old");
                let mut asked = 0;
                let request = moving(&[&d.join("src").join(new)], &d.join("dst"));
                let outcome = answered(request, knobs.clone(), |_| {
                    asked += 1;
                    answer
                });
                assert!(outcome.errors.is_empty() && asked == 1, "{outcome:?}");
                let (there, everything) = (contents(&d.join("dst")), contents(&d));
                match answer {
                    Resolution::Replace => assert_eq!(everything, ["new".into()].into()),
                    Resolution::Skip => assert_eq!(there, ["old".into()].into()),
                    Resolution::KeepBoth => assert_eq!(there.len(), 2),
                }
                assert!(everything.contains("new"));
            }
        }
    }
}

#[test]
fn hard_links_to_the_same_file() {
    for knobs in all_ways() {
        let (_t, d) = src_and_dst();
        fs::hard_link(d.join("src/a.txt"), d.join("dst/a.txt")).unwrap();
        for request in [moving, copy] {
            let request = request(&[&d.join("src/a.txt")], &d.join("dst"));
            let outcome = run_with(request, knobs.clone());
            assert!(messages(&outcome).contains("same file"), "{outcome:?}");
        }
        // Under other names it is an item like any other.
        fs::rename(d.join("dst/a.txt"), d.join("dst/b.txt")).unwrap();
        let outcome = run_with(moving(&[&d.join("src/a.txt")], &d.join("dst")), knobs);
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(names(&d.join("dst")), ["a.txt", "b.txt"]);
        assert!(names(&d.join("src")).is_empty());
    }
}

/// What a copy cannot be made of in one go still has to leave nothing that looks finished.
#[test]
fn unfinished_copies_are_recognisable() {
    let (_t, d) = src_and_dst();
    write(&d.join("src/dir/b.txt"), "b");
    let seen: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let (dst, from_hook) = (d.join("dst"), seen.clone());
    let knobs = interfering(far(), Moment::Checking, "", move || {
        from_hook.lock().extend(names(&dst));
        None
    });
    let request = copy(&[&d.join("src/a.txt"), &d.join("src/dir")], &d.join("dst"));
    assert!(run_with(request, knobs).errors.is_empty());
    let seen = seen.lock();
    assert!(seen.len() == 3 && seen.contains("a.txt"), "{seen:?}");
    let temporary = |n: &&String| n.starts_with("~copy-") && n.ends_with(".tmp");
    assert_eq!(seen.iter().filter(temporary).count(), 2, "{seen:?}");
}

#[test]
fn an_internal_error_is_reported() {
    let (_t, d) = src_and_dst();
    let knobs = interfering(Knobs::default(), Moment::Placing, "", || {
        std::panic::resume_unwind(Box::new("on purpose"))
    });
    let request = moving(&[&d.join("src/a.txt")], &d.join("dst"));
    let outcome = run_with(request, knobs);
    assert!(messages(&outcome).contains("internal error"));
    assert!(outcome.not_undoable);
    assert_eq!(text(&d.join("src/a.txt")), "new");
}

/// Within a volume, only names change: the file stays the same one.
#[test]
fn moving_within_a_volume_copies_nothing() {
    let (_t, d) = src_and_dst();
    let number = |path: &str| fs::symlink_metadata(d.join(path)).unwrap().ino();
    let before = number("src/a.txt");
    fine(moving(&[&d.join("src/a.txt")], &d.join("dst")));
    assert_eq!(number("dst/a.txt"), before);
}

/// Before macOS 14, a file that is only in iCloud is a small hidden one that says so. Taken elsewhere, that is all there is,
/// and iCloud deletes the file itself.
#[test]
fn what_is_only_in_icloud_stays_there() {
    let (_t, d) = src_and_dst();
    let cloud = d.join("Library/Mobile Documents/com~apple~CloudDocs");
    let hint = "bplist00 the name and the size";
    write(&cloud.join("dir/sub/.film.mov.icloud"), hint);
    write(&cloud.join("dir/a.txt"), "a");
    write(&cloud.join(".film.mov.icloud"), hint);
    let before = list(&cloud);
    let dir = cloud.join("dir");
    let sources = [cloud.join(".film.mov.icloud"), dir.clone()];
    let sources: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
    for knobs in all_ways() {
        let outcome = run_with(moving(&sources, &d.join("dst")), knobs.clone());
        assert!(messages(&outcome).contains("only in iCloud"), "{outcome:?}");
        assert!(outcome.records.is_empty(), "{outcome:?}");
        let exact = OpRequest::MoveExact {
            pairs: vec![(dir.clone(), d.join("dst/dir"))],
        };
        let outcome = run_with(exact, knobs.clone());
        assert!(messages(&outcome).contains("only in iCloud"), "{outcome:?}");
        assert!(names(&d.join("dst")).is_empty());
        assert_eq!(list(&cloud), before);
        // A copy without it is reported.
        let outcome = run_with(copy(&sources, &d.join("dst")), knobs);
        assert!(messages(&outcome).contains("only in iCloud"), "{outcome:?}");
        assert_eq!(names(&d.join("dst")), ["dir"]);
        assert_eq!(names(&d.join("dst/dir")), ["a.txt", "sub"]);
        fs::remove_dir_all(d.join("dst/dir")).unwrap();
    }
    // Within iCloud, only names change.
    fs::create_dir(cloud.join("new")).unwrap();
    fine(moving(&[&dir], &cloud.join("new")));
    assert_eq!(names(&cloud.join("new/dir/sub")), [".film.mov.icloud"]);
}
