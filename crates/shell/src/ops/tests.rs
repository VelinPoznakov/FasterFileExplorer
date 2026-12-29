use super::*;
use crate::places::recycle_bin;
use std::fs;
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// Temp folder with a long, link-free path, as the shell reports paths.
fn temp() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().canonicalize().unwrap();
    let path = PathBuf::from(real.to_str().unwrap().trim_start_matches(r"\\?\"));
    (dir, path)
}

fn run(req: OpRequest) -> OpOutcome {
    let handle = start(req, 0, Arc::new(|| {}));
    let outcome = handle
        .outcome
        .recv_timeout(Duration::from_secs(60))
        .expect("no outcome");
    // Exactly one message, then the engine is gone.
    let next = handle.outcome.recv_timeout(Duration::from_secs(5));
    assert_eq!(next, Err(crossbeam_channel::RecvTimeoutError::Disconnected));
    outcome
}

fn clean(req: OpRequest) -> Vec<OpRecord> {
    let out = run(req);
    assert!(out.errors.is_empty() && !out.aborted, "{out:?}");
    out.records
}

fn write(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_owned()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

fn copy(sources: &[&Path], dest: &Path, keep_both: bool) -> OpRequest {
    OpRequest::Copy {
        sources: sources.iter().map(|p| p.to_path_buf()).collect(),
        dest_dir: dest.into(),
        keep_both,
    }
}

fn mv(sources: &[&Path], dest: &Path, keep_both: bool) -> OpRequest {
    OpRequest::Move {
        sources: sources.iter().map(|p| p.to_path_buf()).collect(),
        dest_dir: dest.into(),
        keep_both,
    }
}

#[test]
fn copies_files_folders_unicode_and_read_only() {
    let (_t, d) = temp();
    let a = write(&d.join("src/плик ü 日本 🎉.txt"), "a");
    let nested = write(&d.join("src/папка/sub/x.txt"), "x");
    let ro = write(&d.join("src/ro.txt"), "ro");
    crate::launch::set_attributes(&ro, 1, 0).unwrap();
    let dest = d.join("dest");
    fs::create_dir(&dest).unwrap();
    let folder = d.join("src/папка");
    // The nested file is selected as well (search results): it must also arrive on its own.
    let records = clean(copy(&[&a, &folder, &ro, &nested], &dest, false));
    let rec = |from: &Path, name: &str| OpRecord::Copied {
        from: from.into(),
        to: dest.join(name),
        replaced: false,
    };
    assert_eq!(records.len(), 4, "{records:?}");
    for r in [
        rec(&a, "плик ü 日本 🎉.txt"),
        rec(&folder, "папка"),
        rec(&ro, "ro.txt"),
        rec(&nested, "x.txt"),
    ] {
        assert!(records.contains(&r), "{r:?} not in {records:?}");
    }
    assert_eq!(read(dest.join("папка/sub/x.txt")), "x");
    assert_eq!(read(dest.join("ro.txt")), "ro");
    assert_eq!(attributes(&dest.join("ro.txt")).unwrap() & 1, 1);
    assert!(a.exists() && nested.exists());
    crate::launch::set_attributes(&ro, 0, 1).unwrap();
    crate::launch::set_attributes(&dest.join("ro.txt"), 0, 1).unwrap();
}

#[test]
fn copy_beside_original_and_keep_both() {
    let (_t, d) = temp();
    let f = write(&d.join("f.txt"), "1");
    let g = write(&d.join("v1.2/g.txt"), "g");
    let folder = g.parent().unwrap().to_owned();
    let records = clean(copy(&[&f, &folder], &d, false));
    assert_eq!(
        records,
        [
            OpRecord::Copied {
                from: f.clone(),
                to: d.join("f - Copy.txt"),
                replaced: false
            },
            OpRecord::Copied {
                from: folder.clone(),
                to: d.join("v1.2 - Copy"),
                replaced: false
            },
        ]
    );
    let other = write(&d.join("o/f.txt"), "2");
    write(&d.join("o/v1.2/g.txt"), "other");
    let records = clean(mv(&[&f, &folder], &d.join("o"), true));
    assert_eq!(read(&other), "2");
    assert_eq!(read(d.join("o/v1.2/g.txt")), "other");
    for r in &records {
        let OpRecord::Moved {
            to,
            replaced: false,
            ..
        } = r
        else {
            panic!("{r:?}")
        };
        assert!(
            to.exists() && !to.ends_with("f.txt") && !to.ends_with("v1.2"),
            "{to:?}"
        );
    }
    assert!(!f.exists() && !folder.exists() && records.len() == 2);
}

#[test]
fn moves_and_merges() {
    let (_t, d) = temp();
    let f = write(&d.join("a/f.txt"), "f");
    write(&d.join("a/dir/one.txt"), "1");
    write(&d.join("b/dir/two.txt"), "2");
    let (dir, b) = (d.join("a/dir"), d.join("b"));
    let records = clean(mv(&[&f], &b, false));
    assert_eq!(
        records,
        [OpRecord::Moved {
            from: f.clone(),
            to: b.join("f.txt"),
            replaced: false
        }]
    );
    assert!(!f.exists());
    // Merging folders without conflicting files needs no question, but is not undoable. The copy engine asks nothing here.
    let records = clean(copy(&[&dir], &b, false));
    assert_eq!(
        records,
        [OpRecord::Copied {
            from: dir.clone(),
            to: b.join("dir"),
            replaced: true
        }]
    );
    assert_eq!(
        (read(b.join("dir/one.txt")), read(b.join("dir/two.txt"))),
        ("1".into(), "2".into())
    );
}

#[test]
fn impossible_transfers_are_errors() {
    let (_t, d) = temp();
    let f = write(&d.join("dir/sub/f.txt"), "f");
    let (dir, sub) = (d.join("dir"), d.join("dir/sub"));
    for req in [
        copy(&[&dir], &sub, false),
        mv(&[&dir], &sub, false),
        mv(&[&dir], &dir, true),
        mv(
            &[&PathBuf::from(dir.to_str().unwrap().to_uppercase())],
            &sub,
            false,
        ),
        mv(&[&f], &sub, false),
        mv(&[&d.join("missing")], &d, false),
        copy(&[&f], &d.join("missing"), false),
        OpRequest::Compress {
            sources: vec![f.clone()],
            zip: d.join("a.zip"),
        },
        OpRequest::CreateFolder {
            parent: d.clone(),
            name: "a/b".into(),
        },
        OpRequest::CreateFile {
            parent: d.clone(),
            name: "..".into(),
        },
    ] {
        let out = run(req.clone());
        assert!(
            out.errors.len() == 1 && out.records.is_empty() && !out.aborted,
            "{req:?}: {out:?}"
        );
        assert!(!out.errors[0].message.is_empty());
    }
    assert_eq!(read(&f), "f");
    assert_eq!(fs::read_dir(&d).unwrap().count(), 1);
}

fn rename(pairs: &[(&Path, &str)]) -> OpRequest {
    OpRequest::Rename {
        renames: pairs
            .iter()
            .map(|(p, n)| (p.to_path_buf(), n.to_string()))
            .collect(),
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn renames() {
    let (_t, d) = temp();
    let a = write(&d.join("a.txt"), "a");
    let b = write(&d.join("b.lnk"), "b");
    let dir = write(&d.join("dir/x"), "x").parent().unwrap().to_owned();
    let records = clean(rename(&[(&a, "A.TXT"), (&b, "новое.url"), (&dir, "Dir")]));
    let rec = |from: &Path, to: &str| OpRecord::Renamed {
        from: from.into(),
        to: d.join(to),
    };
    assert_eq!(
        records,
        [rec(&a, "A.TXT"), rec(&b, "новое.url"), rec(&dir, "Dir")]
    );
    assert_eq!(names(&d), ["A.TXT", "Dir", "новое.url"]);

    // An occupied name is refused; the other items still go through.
    let out = run(rename(&[
        (&d.join("A.TXT"), "dir"),
        (&d.join("новое.url"), "n"),
        (&d.join("gone"), "g"),
    ]));
    assert_eq!(
        (out.records, out.errors.len()),
        (vec![rec(&d.join("новое.url"), "n")], 2)
    );
    assert_eq!(names(&d), ["A.TXT", "Dir", "n"]);
}

#[test]
fn creates_without_overwriting() {
    let (_t, d) = temp();
    let existing = write(&d.join("n.txt"), "keep");
    let make = |name: &str| OpRequest::CreateFile {
        parent: d.clone(),
        name: name.into(),
    };
    assert_eq!(
        clean(make("n.txt")),
        [OpRecord::Created {
            path: d.join("n (2).txt")
        }]
    );
    assert_eq!(read(&existing), "keep");
    let folder = OpRequest::CreateFolder {
        parent: d.clone(),
        name: "New folder".into(),
    };
    let both = clean(OpRequest::Batch(vec![folder.clone(), folder]));
    let paths = ["New folder", "New folder (2)"].map(|n| OpRecord::Created { path: d.join(n) });
    assert_eq!(both, paths);
    assert!(d.join("New folder (2)").is_dir());
}

#[test]
fn shortcuts() {
    let (_t, d) = temp();
    let f = write(&d.join("ф.txt"), "f");
    let req = OpRequest::CreateShortcuts {
        targets: vec![f.clone(), d.clone()],
        dest_dir: d.clone(),
    };
    let records = clean(OpRequest::Batch(vec![req.clone(), req]));
    let links = [
        d.join("ф.txt - Shortcut.lnk"),
        d.join("ф.txt - Shortcut (2).lnk"),
    ];
    assert_eq!(records.len(), 4);
    for link in &links {
        assert!(
            records.contains(&OpRecord::Created { path: link.clone() }),
            "{records:?}"
        );
        assert_eq!(crate::launch::resolve_shortcut(link).unwrap(), f);
    }
}

fn bin_items_of(dir: &Path) -> Vec<PathBuf> {
    let bin = recycle_bin().unwrap();
    bin.into_iter()
        .filter_map(|e| e.recycle)
        .filter(|r| r.original_dir.starts_with(dir))
        .map(|r| r.physical)
        .collect()
}

#[test]
fn recycle_restore_round_trip() {
    let (_t, d) = temp();
    let f = write(&d.join("gone/f ü.txt"), "content");
    let dir = write(&d.join("dir/sub/x.txt"), "x")
        .ancestors()
        .nth(2)
        .unwrap()
        .to_owned();
    let paths = vec![f.clone(), dir.clone(), dir.join("sub/x.txt"), f.clone()];
    let records = clean(OpRequest::Delete {
        paths,
        permanent: false,
    });
    assert!(!f.exists() && !dir.exists());
    assert_eq!(records.len(), 2, "{records:?}");
    let items: Vec<_> = records
        .iter()
        .map(|r| {
            let OpRecord::Recycled { original, physical } = r else {
                panic!("{r:?}")
            };
            assert!(physical.exists() && info_file(physical).unwrap().exists());
            (physical.clone(), original.clone())
        })
        .collect();
    assert_eq!(bin_items_of(&d).len(), 2);
    let again = run(OpRequest::Delete {
        paths: vec![items[0].0.clone()],
        permanent: false,
    });
    assert_eq!(again.errors.len(), 1);

    // The folder is gone and the other name is taken again meanwhile.
    fs::remove_dir(d.join("gone")).unwrap();
    write(&dir.join("new.txt"), "new");
    let records = clean(OpRequest::Restore {
        items: items.clone(),
    });
    let to = [f.clone(), d.join("dir (2)")];
    for ((physical, original), to) in items.iter().zip(&to) {
        let to = if *original == f { &f } else { to };
        assert!(
            records.contains(&OpRecord::Restored {
                physical: physical.clone(),
                to: to.clone()
            }),
            "{records:?}"
        );
        assert!(!physical.exists() && !info_file(physical).unwrap().exists());
    }
    assert_eq!(
        (read(&f), read(d.join("dir (2)/sub/x.txt"))),
        ("content".into(), "x".into())
    );
    assert_eq!(read(dir.join("new.txt")), "new");
    assert!(bin_items_of(&d).is_empty());
    assert_eq!(run(OpRequest::Restore { items }).errors.len(), 2);
}

#[test]
fn permanent_delete() {
    let (_t, d) = temp();
    let ro = write(&d.join("dir/ro.txt"), "ro");
    crate::launch::set_attributes(&ro, 1, 0).unwrap();
    let keep = write(&d.join("keep.txt"), "k");
    let dir = d.join("dir");
    let records = clean(OpRequest::Delete {
        paths: vec![dir.clone(), ro],
        permanent: true,
    });
    assert_eq!(records, [OpRecord::DeletedForever { path: dir.clone() }]);
    assert!(!dir.exists() && keep.exists() && bin_items_of(&d).is_empty());

    // Deleting from the bin also removes the description file.
    let records = clean(OpRequest::Delete {
        paths: vec![keep],
        permanent: false,
    });
    let [OpRecord::Recycled { physical, .. }] = records.as_slice() else {
        panic!("{records:?}")
    };
    clean(OpRequest::Delete {
        paths: vec![physical.clone()],
        permanent: true,
    });
    assert!(!physical.exists() && !info_file(physical).unwrap().exists());
}

#[test]
fn deleting_a_link_keeps_its_target() {
    let (_t, d) = temp();
    let f = write(&d.join("target/f.txt"), "f");
    let link = d.join("link");
    // Junctions need no privilege, unlike symbolic links.
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(d.join("target"))
        .output();
    assert!(made.unwrap().status.success());
    clean(OpRequest::Delete {
        paths: vec![link.clone()],
        permanent: true,
    });
    assert!(attributes(&link).is_none());
    assert_eq!(read(&f), "f");
}

#[test]
fn exact_moves() {
    let (_t, d) = temp();
    let a = write(&d.join("a.txt"), "a");
    let taken = write(&d.join("taken.txt"), "taken");
    let dir = write(&d.join("dir/x.txt"), "x")
        .parent()
        .unwrap()
        .to_owned();
    let pairs = vec![
        (a.clone(), taken.clone()),
        (dir.clone(), d.join("new/place/renamed")),
        (a.clone(), d.join("A.txt")),
        (d.join("missing"), d.join("m")),
        (d.join("new"), d.join("new/place/inside")),
    ];
    let out = run(OpRequest::MoveExact { pairs });
    assert_eq!(
        out.records,
        [
            OpRecord::Moved {
                from: dir,
                to: d.join("new/place/renamed"),
                replaced: false
            },
            OpRecord::Moved {
                from: a,
                to: d.join("A.txt"),
                replaced: false
            },
        ]
    );
    assert_eq!(out.errors.len(), 3);
    assert_eq!(
        (read(&taken), read(d.join("new/place/renamed/x.txt"))),
        ("taken".into(), "x".into())
    );
    assert_eq!(names(&d), ["A.txt", "new", "taken.txt"]);
}

/// The path taken for other volumes and protected folders.
#[test]
fn exact_move_by_shell_never_overwrites() {
    let (_t, d) = temp();
    let a = write(&d.join("a.txt"), "a");
    write(&d.join("o/b.txt"), "b");
    let _com = Apartment::ole();
    let shared = Shared::new(Arc::default(), Arc::default(), Arc::new(|| {}));
    let engine = Engine {
        shared: Arc::new(shared),
        hwnd: 0,
        items: RefCell::default(),
    };
    let to = engine.relocate_by_shell(&a, &d.join("o/b.txt")).unwrap();
    assert_eq!(
        (read(d.join("o/b.txt")), read(&to)),
        ("b".into(), "a".into())
    );
    let to = engine.relocate_by_shell(&to, &d.join("o/B2.txt")).unwrap();
    assert_eq!(to, d.join("o/B2.txt"));
    assert_eq!(
        engine.relocate_by_shell(&to, &d.join("c.txt")).unwrap(),
        d.join("c.txt")
    );
    let out = engine.shared.take_outcome();
    assert!(out.records.is_empty() && out.errors.is_empty(), "{out:?}");
}

#[test]
fn long_paths() {
    let (_t, d) = temp();
    let mut deep = d.join("deep");
    while deep.as_os_str().len() < 320 {
        deep.push("long folder name ".repeat(3).trim_end());
    }
    let f = write(&deep.join("file with a long name.txt"), "deep");
    let short = write(&d.join("s.txt"), "s");
    let records = clean(copy(&[&f], &d, false));
    assert_eq!(
        records,
        [OpRecord::Copied {
            from: f.clone(),
            to: d.join("file with a long name.txt"),
            replaced: false
        }]
    );
    let records = clean(copy(&[&short], &deep, false));
    assert_eq!(
        records,
        [OpRecord::Copied {
            from: short,
            to: deep.join("s.txt"),
            replaced: false
        }]
    );
    clean(rename(&[(&f, "another rather long name.txt")]));
    let renamed = deep.join("another rather long name.txt");
    assert_eq!(read(&renamed), "deep");
    let records = clean(OpRequest::Delete {
        paths: vec![renamed.clone()],
        permanent: false,
    });
    let [OpRecord::Recycled { original, physical }] = records.as_slice() else {
        panic!("{records:?}")
    };
    assert_eq!(*original, renamed);
    clean(OpRequest::Restore {
        items: vec![(physical.clone(), original.clone())],
    });
    assert_eq!(read(&renamed), "deep");
    let records = clean(OpRequest::Delete {
        paths: vec![d.join("deep")],
        permanent: true,
    });
    assert_eq!(
        records,
        [OpRecord::DeletedForever {
            path: d.join("deep")
        }]
    );
}

#[test]
fn many_small_files() {
    let (_t, d) = temp();
    let sources: Vec<_> = (0..1000)
        .map(|i| write(&d.join(format!("src/{i}.txt")), &i.to_string()))
        .collect();
    fs::create_dir(d.join("dest")).unwrap();
    let start = Instant::now();
    let records = clean(OpRequest::Copy {
        sources: sources.clone(),
        dest_dir: d.join("dest"),
        keep_both: false,
    });
    println!("1000 files copied in {:?}", start.elapsed());
    assert_eq!(records.len(), 1000);
    assert!((0..1000).all(|i| read(d.join(format!("dest/{i}.txt"))) == i.to_string()));
}

#[test]
fn pause_and_cancel() {
    let (_t, d) = temp();
    let big = d.join("big.bin");
    fs::write(&big, vec![1u8; 150 << 20]).unwrap();
    fs::create_dir(d.join("dest")).unwrap();
    // Paused at once: whatever the engine has begun by then must not go on.
    let (tx, rx) = crossbeam_channel::unbounded();
    let wake: Wake = Arc::new(move || {
        let _ = tx.send(());
    });
    let handle = start(
        OpRequest::Batch(vec![
            copy(&[&big], &d.join("dest"), false),
            OpRequest::CreateFolder {
                parent: d.clone(),
                name: "never".into(),
            },
        ]),
        0,
        wake,
    );
    handle.control.set_paused(true);
    let _ = rx.recv_timeout(Duration::from_millis(300));
    assert!(
        handle
            .outcome
            .recv_timeout(Duration::from_millis(400))
            .is_err(),
        "pause had no effect"
    );
    handle.control.cancel();
    let out = handle
        .outcome
        .recv_timeout(Duration::from_secs(10))
        .unwrap();
    assert!(
        out.aborted && out.errors.is_empty() && out.records.is_empty(),
        "{out:?}"
    );
    assert!(names(&d.join("dest")).is_empty() && !d.join("never").exists() && big.exists());
}

#[test]
fn panicking_callback_does_no_harm() {
    let (_t, d) = temp();
    let files: Vec<_> = (0..50)
        .map(|i| write(&d.join(format!("s/{i}")), "f"))
        .collect();
    fs::create_dir(d.join("dest")).unwrap();
    let handle = start(
        OpRequest::Copy {
            sources: files,
            dest_dir: d.join("dest"),
            keep_both: false,
        },
        0,
        Arc::new(|| panic!("expected by the test")),
    );
    let out = handle
        .outcome
        .recv_timeout(Duration::from_secs(10))
        .unwrap();
    assert_eq!((out.records.len(), out.errors.len()), (50, 0));
}

#[test]
fn renames_run_in_order() {
    let (_t, d) = temp();
    let p: Vec<_> = (1..=4)
        .map(|i| write(&d.join(format!("{i}")), &i.to_string()))
        .collect();
    clean(rename(&[
        (&p[3], "5"),
        (&p[2], "4"),
        (&p[1], "3"),
        (&p[0], "2"),
    ]));
    assert_eq!(names(&d), ["2", "3", "4", "5"]);
    assert_eq!(read(d.join("5")), "4");

    let park = d.join("~rename-1.tmp");
    let records = clean(rename(&[
        (&d.join("2"), "~rename-1.tmp"),
        (&d.join("3"), "2"),
        (&park, "3"),
    ]));
    assert_eq!(
        (read(d.join("2")), read(d.join("3")), records.len()),
        ("2".into(), "1".into(), 3)
    );

    // Undo runs the records backwards.
    let pairs = records.iter().rev().map(|r| match r {
        OpRecord::Renamed { from, to } => (to.clone(), from.clone()),
        _ => panic!("{r:?}"),
    });
    clean(OpRequest::MoveExact {
        pairs: pairs.collect(),
    });
    assert_eq!(
        (read(d.join("2")), read(d.join("3"))),
        ("1".into(), "2".into())
    );
}

#[test]
fn broken_cycles_leave_no_temporary_names() {
    let (_t, d) = temp();
    for i in 1..=4 {
        write(&d.join(format!("{i}")), &i.to_string());
    }
    let (one, two, park) = (d.join("1"), d.join("2"), d.join("~rename-1.tmp"));
    // The second step fails, so the name wanted by the third is still taken; the fourth is unaffected.
    let out = run(rename(&[
        (&one, "~rename-1.tmp"),
        (&two, "a:b"),
        (&park, "2"),
        (&d.join("4"), "5"),
    ]));
    assert_eq!(
        out.records,
        [OpRecord::Renamed {
            from: d.join("4"),
            to: d.join("5")
        }]
    );
    assert_eq!(
        out.errors.iter().map(|e| &e.path).collect::<Vec<_>>(),
        [&two, &one]
    );
    assert_eq!(names(&d), ["1", "2", "3", "5"]);

    // The first step fails: reported once, not again for the temporary name.
    let out = run(rename(&[
        (&d.join("gone"), "~rename-1.tmp"),
        (&two, "gone"),
        (&park, "2"),
    ]));
    assert_eq!((out.records.len(), out.errors.len()), (1, 1));
    assert_eq!(names(&d), ["1", "3", "5", "gone"]);

    // The original name has been given away in the meantime.
    let out = run(rename(&[
        (&one, "~rename-1.tmp"),
        (&d.join("3"), "1"),
        (&park, "x?"),
    ]));
    assert_eq!(names(&d), ["1", "1 (2)", "5", "gone"]);
    assert_eq!(
        (read(&one), read(d.join("1 (2)"))),
        ("3".into(), "1".into())
    );
    assert_eq!(out.errors.len(), 1);
    assert!(out.records.contains(&OpRecord::Renamed {
        from: one,
        to: d.join("1 (2)")
    }));
}

#[test]
fn names_windows_would_rewrite() {
    let (_t, d) = temp();
    let decoy = write(&d.join("foo"), "decoy");
    let literal = |name: &str| PathBuf::from(format!(r"\\?\{}\{name}", d.display()));
    fs::create_dir(d.join("dest")).unwrap();
    for (prefixed, plain) in [
        (literal("foo."), d.join("foo.")),
        (literal("nul"), d.join("nul")),
    ] {
        for path in [&prefixed, &plain] {
            fs::write(&prefixed, "odd").unwrap();
            for req in [
                copy(&[path], &d.join("dest"), false),
                OpRequest::Delete {
                    paths: vec![path.clone()],
                    permanent: false,
                },
                OpRequest::CreateShortcuts {
                    targets: vec![path.clone()],
                    dest_dir: d.clone(),
                },
            ] {
                let out = run(req);
                assert!(out.errors.len() == 1 && out.records.is_empty(), "{out:?}");
            }
            assert_eq!(clean(mv(&[path], &d.join("dest"), false)).len(), 1);
            let moved = PathBuf::from(format!(r"\\?\{}", d.join("dest").display()))
                .join(path.file_name().unwrap());
            assert_eq!(read(&moved), "odd");
            clean(OpRequest::MoveExact {
                pairs: vec![(moved, path.clone())],
            });
            clean(rename(&[(path, "ok.txt")]));
            assert_eq!(read(d.join("ok.txt")), "odd");
            clean(OpRequest::MoveExact {
                pairs: vec![(d.join("ok.txt"), path.clone())],
            });
            clean(OpRequest::Delete {
                paths: vec![path.clone()],
                permanent: true,
            });
            assert!(!prefixed.exists());
        }
    }
    // The prefix alone is no obstacle.
    clean(copy(&[&literal("foo")], &literal("dest"), false));
    clean(OpRequest::Delete {
        paths: vec![literal("dest")],
        permanent: true,
    });
    assert_eq!(read(&decoy), "decoy");
    assert_eq!(names(&d), ["foo"]);
}

#[test]
fn case_only_exact_move() {
    let (_t, d) = temp();
    let a = write(&d.join("Dir/a.txt"), "a");
    let upper = d.join("dir/A.txt");
    clean(OpRequest::MoveExact {
        pairs: vec![(a, upper), (d.join("Dir"), d.join("DIR"))],
    });
    assert_eq!(
        (names(&d), names(&d.join("DIR"))),
        (vec!["DIR".to_owned()], vec!["A.txt".to_owned()])
    );
}
