//! One test for each way in which the engine once lost data, or could have.
use super::fidelity::{sddl, set_attrs, tool};
use super::tests::{copy, mv, names, quiet, read, run, temp, write};
use super::transfer_tests::answered;
use super::*;
use fx_core::ops::Resolution;
use std::cell::Cell;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

/// (moving, to another volume)
const WAYS: [(bool, bool); 3] = [(false, false), (true, false), (true, true)];

pub(super) fn junction(at: &Path, target: &Path) {
    assert!(tool(
        "cmd",
        &[
            "/c",
            "mklink",
            "/J",
            at.to_str().unwrap(),
            target.to_str().unwrap()
        ]
    ));
}

fn everyone(dir: &Path) {
    assert!(tool(
        "icacls",
        &[dir.to_str().unwrap(), "/grant", "*S-1-1-0:(OI)(CI)(F)"]
    ));
}

fn transfer(moving: bool, sources: &[&Path], dest: &Path) -> OpRequest {
    if moving {
        mv(sources, dest, false)
    } else {
        copy(sources, dest, false)
    }
}

#[test]
fn moving_a_link_leaves_the_rights_of_its_target_alone() {
    let (_t, d) = temp();
    let secret = write(&d.join("private/secret.txt"), "s");
    fs::create_dir_all(d.join("from/f")).unwrap();
    fs::create_dir_all(d.join("shared")).unwrap();
    everyone(&d.join("shared"));
    junction(&d.join("from/link"), &d.join("private"));
    junction(&d.join("from/f/link"), &d.join("private"));
    let before = (sddl(&d.join("private")), sddl(&secret));
    let out = run(mv(
        &[&d.join("from/link"), &d.join("from/f")],
        &d.join("shared"),
        false,
    ));
    assert!(out.errors.is_empty(), "{out:?}");
    assert!(sddl(&d.join("shared/f")).contains(";;;WD)"));
    assert_eq!(before, (sddl(&d.join("private")), sddl(&secret)));
}

/// The same folder under two names, and nothing but the names to go by: identities differ (simulated).
#[test]
fn an_unrecognisable_alias_does_not_cost_the_only_copy() {
    let (_t, d) = temp();
    let file = write(&d.join("real/f.txt"), "precious");
    junction(&d.join("alias"), &d.join("real"));
    // An empty folder has nothing in it that could be compared.
    fs::create_dir(d.join("real/empty")).unwrap();
    *held::ALIAS.lock() = Some(real(&d));
    let shared = Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()));
    let worker = std::thread::spawn({
        let (shared, source, dest) = (shared.clone(), d.join("real"), d.join("alias"));
        move || {
            let engine = Engine::new(shared, 0, true);
            let items = ["f.txt", "empty"].map(|n| Item {
                source: source.join(n),
                name: n.into(),
            });
            Copying::run(&engine, items.into(), &dest, Taken::Ask, true);
            engine.shared.take_outcome()
        }
    });
    while !worker.is_finished() {
        if shared.control().question().is_some() {
            shared.control().answer(vec![Resolution::Replace]);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    *held::ALIAS.lock() = None;
    let out = worker.join().unwrap();
    assert!(out.records.is_empty() && out.errors.len() == 1, "{out:?}");
    assert_eq!(
        (names(&d.join("real")), read(&file)),
        (vec!["empty".to_owned(), "f.txt".into()], "precious".into())
    );
}

#[test]
fn a_target_saved_during_the_question_is_asked_about_again() {
    // Contents of another length, of the same length, and another file under the same name.
    for change in 0..3 {
        for (moving, far) in WAYS {
            let (_t, d) = temp();
            let source = write(&d.join("s/f.txt"), "new");
            let target = write(&d.join("t/f.txt"), "old");
            let asked = Cell::new(0);
            let (out, conflicts) =
                answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
                    asked.set(asked.get() + 1);
                    if asked.get() > 1 {
                        return Resolution::Skip;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                    match change {
                        0 => fs::write(&target, "three hours of work").unwrap(),
                        1 => fs::write(&target, "OLD").unwrap(),
                        _ => {
                            let other = write(&d.join("t/other"), "old");
                            fs::rename(other, &target).unwrap();
                        }
                    }
                    Resolution::Replace
                });
            let what = format!("change {change} moving {moving} far {far}: {out:?}");
            assert_eq!(asked.get(), 2, "{what}");
            assert_ne!(read(&target), "new", "{what}");
            assert_eq!(read(&source), "new", "{what}");
            assert!(change != 0 || conflicts[1].target.size == 19);
            assert!(out.records.is_empty() && out.errors.is_empty(), "{what}");
            assert_eq!(names(&d.join("t")), ["f.txt"], "{what}");
        }
    }
}

#[test]
fn nothing_is_deleted_after_cancelling() {
    for far in [false, true] {
        let (_t, d) = temp();
        write(&d.join("s/F/a.txt"), "new");
        write(&d.join("t/F/a.txt"), "old");
        for n in ["s/F/empty", "t/F/empty", "s/G", "t/G"] {
            fs::create_dir_all(d.join(n)).unwrap();
        }
        let handle = start_engine(
            mv(&[&d.join("s/F"), &d.join("s/G")], &d.join("t"), false),
            0,
            quiet(),
            far,
        );
        while handle.control.question().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        handle.control.cancel();
        let out = handle.outcome.recv().unwrap();
        assert!(out.aborted && out.records.is_empty(), "{out:?}");
        assert!(d.join("s/F/empty").exists() && d.join("s/G").exists());
    }
}

#[test]
fn merging_keeps_data_attached_to_the_folder() {
    let note = |dir: PathBuf| format!("{}:note", dir.display());
    for far in [true, false] {
        for taken in [None, Some("on the folder"), Some("something else")] {
            let (_t, d) = temp();
            write(&d.join("s/F/a.txt"), "new");
            fs::write(note(d.join("s/F")), "on the folder").unwrap();
            fs::create_dir_all(d.join("t/F")).unwrap();
            if let Some(text) = taken {
                fs::write(note(d.join("t/F")), text).unwrap();
            }
            let (out, _) = answered(mv(&[&d.join("s/F")], &d.join("t"), false), far, |_| {
                Resolution::Skip
            });
            assert_eq!(
                read(note(d.join("t/F"))),
                taken.unwrap_or("on the folder"),
                "{far} {out:?}"
            );
            // Where it could not be carried over, the folder stays with it.
            let lost = taken == Some("something else");
            assert_eq!(
                (d.join("s/F").exists(), out.errors.len()),
                (lost, usize::from(lost)),
                "{far} {out:?}"
            );
        }
    }
}

#[test]
fn no_temporary_name_survives_a_broken_undo() {
    let (_t, d) = temp();
    write(&d.join("a"), "A");
    write(&d.join("b"), "B");
    let park = d.join("~rename-1.tmp");
    let out = run(OpRequest::Rename {
        renames: vec![
            (d.join("a"), "~rename-1.tmp".into()),
            (d.join("b"), "a".into()),
            (park, "b".into()),
        ],
    });
    let undo = fx_core::undo::invert(&out).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(d.join("a"))
        .unwrap();
    let out = run(undo);
    drop(lock);
    assert_eq!(
        (names(&d), read(d.join("a")), read(d.join("b"))),
        (vec!["a".into(), "b".into()], "B".into(), "A".into())
    );
    assert!(out.records.is_empty() && !out.errors.is_empty(), "{out:?}");
}

/// Holds an operation between reading the folders and working on them, which `wait` recognises.
fn interrupted(req: OpRequest, far: bool, then: impl FnOnce()) -> OpOutcome {
    let handle = start_engine(req, 0, quiet(), far);
    handle.control.set_paused(true);
    std::thread::sleep(Duration::from_millis(300));
    then();
    handle.control.set_paused(false);
    let start = Instant::now();
    loop {
        if let Ok(out) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
            return out;
        }
        if let Some(question) = handle.control.question() {
            handle
                .control
                .answer(vec![Resolution::Replace; question.len()]);
        }
        assert!(start.elapsed() < Duration::from_secs(20));
    }
}

#[test]
fn a_folder_exchanged_for_a_link_is_not_followed() {
    for case in 0..4 {
        // Pausing may come too early or too late, but some attempts have to hit.
        let mut hits = 0;
        for _ in 0..5 {
            let (_t, d) = temp();
            write(&d.join("work/cache/data.bin"), "cache");
            let precious = write(&d.join("precious/data.bin"), "precious");
            write(&d.join("t/work/cache/other.bin"), "other");
            let (request, far) = match case {
                0 => (
                    OpRequest::Delete {
                        paths: vec![d.join("work")],
                        permanent: true,
                    },
                    false,
                ),
                1 => (mv(&[&d.join("work")], &d.join("t"), false), false),
                2 => (mv(&[&d.join("work")], &d.join("t"), false), true),
                _ => (copy(&[&d.join("work")], &d.join("t"), false), false),
            };
            let out = interrupted(request, far, || {
                if fs::rename(d.join("work/cache"), d.join("elsewhere")).is_ok() {
                    junction(&d.join("work/cache"), &d.join("precious"));
                    hits += 1;
                }
            });
            assert_eq!(read(&precious), "precious", "case {case}: {out:?}");
            assert_eq!(names(&d.join("precious")), ["data.bin"]);
        }
        assert!(hits > 0, "case {case} has not been tested");
    }
}

/// The destination folder is exchanged: nothing may be replaced in the folder the path then leads to.
#[test]
fn a_destination_exchanged_for_a_link_is_not_written_to() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        write(&d.join("s/sub/data.bin"), "new");
        write(&d.join("t/sub/data.bin"), "old");
        let precious = write(&d.join("precious/data.bin"), "precious");
        let (out, _) = answered(
            transfer(moving, &[&d.join("s/sub")], &d.join("t")),
            far,
            |c| {
                if d.join("t/elsewhere").exists() {
                    panic!("asked about {c:?}");
                }
                fs::rename(d.join("t/sub"), d.join("t/elsewhere")).unwrap();
                junction(&d.join("t/sub"), &d.join("precious"));
                Resolution::Replace
            },
        );
        assert_eq!(read(&precious), "precious", "{out:?}");
        assert_eq!(
            (
                read(d.join("t/elsewhere/data.bin")),
                read(d.join("s/sub/data.bin"))
            ),
            ("old".into(), "new".into())
        );
        assert_eq!(
            (names(&d.join("precious")).len(), out.errors.len()),
            (1, 1),
            "{out:?}"
        );
    }
}

/// Names that differ only in case, in a case-sensitive folder, have the same place at the destination.
#[test]
fn only_one_of_two_files_replaces_the_same_target() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        fs::create_dir_all(d.join("s/F")).unwrap();
        if !tool(
            "fsutil",
            &[
                "file",
                "setCaseSensitiveInfo",
                d.join("s/F").to_str().unwrap(),
                "enable",
            ],
        ) {
            println!("case-sensitive folders are not available: not tested");
            return;
        }
        write(&d.join("s/F/a.txt"), "1111");
        write(&d.join("s/F/A.txt"), "2222");
        write(&d.join("t/F/a.txt"), "old");
        let asked = Cell::new(0);
        let (out, _) = answered(
            transfer(moving, &[&d.join("s/F")], &d.join("t")),
            far,
            |_| {
                asked.set(asked.get() + 1);
                if asked.get() > 2 {
                    Resolution::KeepBoth
                } else {
                    Resolution::Replace
                }
            },
        );
        assert_eq!(asked.get(), 3, "{out:?}");
        let mut both: Vec<_> = names(&d.join("t/F"))
            .iter()
            .map(|n| read(d.join("t/F").join(n)))
            .collect();
        both.sort();
        assert_eq!(both, ["1111", "2222"], "{out:?}");
    }
}

/// Neither the old file's rights nor those of the folder may leave us with a temporary file we cannot delete.
#[test]
fn no_temporary_file_is_left_when_rights_are_missing() {
    let deny = |path: &Path, what: &str| {
        assert!(tool(
            "icacls",
            &[path.to_str().unwrap(), "/deny", &format!("*S-1-1-0:{what}")]
        ));
    };
    for case in 0..3 {
        let (_t, d) = temp();
        let source = write(&d.join("s/f.txt"), "new");
        fs::write(&source, vec![b'n'; 3 << 20]).unwrap();
        let target = write(&d.join("t/f.txt"), "old");
        match case {
            0 => {
                deny(&d.join("t"), "(DC)");
                deny(&target, "(DE)");
            }
            // Files can be created here, but not deleted.
            1 => deny(&d.join("t"), "(OI)(CI)(DE,DC)"),
            _ => {
                fs::remove_file(&target).unwrap();
                deny(&d.join("t"), "(OI)(CI)(DE,DC)");
            }
        }
        let (out, _) = answered(copy(&[&source], &d.join("t"), false), false, |_| {
            Resolution::Replace
        });
        let left = names(&d.join("t"));
        tool("icacls", &[d.join("t").to_str().unwrap(), "/reset", "/T"]);
        assert_eq!(left, ["f.txt"], "case {case}: {out:?}");
        let size = fs::metadata(&target).unwrap().len();
        assert_eq!(
            (size, out.errors.len()),
            if case == 2 { (3 << 20, 0) } else { (3, 1) },
            "case {case}: {out:?}"
        );
    }
}

#[test]
fn copy_process() {
    if let Some(dir) = std::env::var_os("FX_COPY_DIR").map(PathBuf::from) {
        run(copy(&[&dir.join("s/big.bin")], &dir.join("t"), false));
    }
}

/// A process that ends in the middle of a large file leaves nothing that looks like the file, and the next copy removes
/// what it left.
#[test]
fn an_unfinished_copy_has_no_final_name() {
    let (_t, d) = temp();
    fs::create_dir_all(d.join("s")).unwrap();
    fs::create_dir_all(d.join("t")).unwrap();
    fs::write(d.join("s/big.bin"), vec![0xAB; 500 << 20]).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ops::safety_tests::copy_process"])
        .env("FX_COPY_DIR", &d)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while names(&d.join("t")).is_empty() && start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(30));
    child.kill().unwrap();
    child.wait().unwrap();
    let left = names(&d.join("t"));
    if left == ["big.bin"] {
        assert!(
            fs::read(d.join("t/big.bin")).unwrap() == vec![0xAB; 500 << 20],
            "incomplete"
        );
        println!("the copy was faster than the kill");
        return;
    }
    assert!(left.len() == 1 && left[0].starts_with("~copy-"), "{left:?}");
    fs::write(d.join("s/two.bin"), vec![1; 2 << 20]).unwrap();
    let out = run(copy(&[&d.join("s/two.bin")], &d.join("t"), false));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(names(&d.join("t")), ["two.bin"]);
}

#[test]
fn lost_streams_are_mentioned() {
    for moving in [false, true] {
        let (_t, d) = temp();
        for n in ["one", "two", "three", "plain", "downloaded"] {
            write(&d.join("s").join(n), n);
        }
        for n in ["one", "two", "three"] {
            fs::write(format!("{}:extra", d.join("s").join(n).display()), "x").unwrap();
        }
        fs::write(
            format!("{}:Zone.Identifier", d.join("s/downloaded").display()),
            "x",
        )
        .unwrap();
        fs::create_dir(d.join("t")).unwrap();
        let shared = Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()));
        let mut engine = Engine::new(shared, 0, true);
        engine.no_streams = true;
        engine.run(transfer(moving, &[&d.join("s")], &d.join("t")));
        let out = engine.shared.take_outcome();
        if moving {
            assert_eq!(
                (out.errors.len(), names(&d.join("s")).len()),
                (3, 3),
                "{out:?}"
            );
        } else {
            assert!(
                out.errors.len() == 1 && out.errors[0].message.contains("3 of the files"),
                "{out:?}"
            );
        }
        assert_eq!(names(&d.join("t/s")).len(), 5);
    }
}

/// Large files that are read-only or already there go through the same steps as others.
#[test]
fn large_files() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        fs::create_dir_all(d.join("s")).unwrap();
        fs::create_dir_all(d.join("t")).unwrap();
        for (n, byte) in [("new", 1), ("over", 2)] {
            fs::write(d.join("s").join(n), vec![byte; 3 << 20]).unwrap();
            set_attrs(&d.join("s").join(n), 0x21);
        }
        write(&d.join("t/over"), "old");
        set_attrs(&d.join("t/over"), 0x21);
        let sources = [d.join("s/new"), d.join("s/over")];
        let (out, _) = answered(
            transfer(moving, &[&sources[0], &sources[1]], &d.join("t")),
            far,
            |_| Resolution::Replace,
        );
        assert!(out.errors.is_empty() && out.records.len() == 2, "{out:?}");
        assert_eq!(names(&d.join("t")), ["new", "over"]);
        for (n, byte) in [("new", 1), ("over", 2)] {
            assert!(fs::read(d.join("t").join(n)).unwrap() == vec![byte; 3 << 20]);
            assert_eq!(attributes(&d.join("t").join(n)).unwrap() & 1, 1);
            set_attrs(&d.join("t").join(n), 0x20);
            assert_eq!(d.join("s").join(n).exists(), !moving);
            if !moving {
                set_attrs(&d.join("s").join(n), 0x20);
            }
        }
    }
}

fn deny(path: &Path, what: &str) {
    assert!(tool(
        "icacls",
        &[path.to_str().unwrap(), "/deny", &format!("*S-1-1-0:{what}")]
    ));
}
fn reset(path: &Path) {
    tool("icacls", &[path.to_str().unwrap(), "/reset"]);
}
fn case_matters_in(folder: &Path) -> bool {
    let done = tool(
        "fsutil",
        &[
            "file",
            "setCaseSensitiveInfo",
            folder.to_str().unwrap(),
            "enable",
        ],
    );
    if !done {
        println!("case-sensitive folders are not available: not tested");
    }
    done
}

/// The name is taken, but by whom may not be seen.
#[test]
fn unreadable_targets_are_reported() {
    for (moving, far) in WAYS {
        for folder in [false, true] {
            let (_t, d) = temp();
            let source = if folder {
                write(&d.join("s/f/inside"), "new");
                d.join("s/f")
            } else {
                write(&d.join("s/f"), "new")
            };
            let target = write(&d.join("t/f"), "old");
            deny(&target, "(RA)");
            deny(&d.join("t"), "(RD)");
            let start = Instant::now();
            let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
                Resolution::KeepBoth
            });
            reset(&d.join("t"));
            reset(&target);
            assert!(start.elapsed() < Duration::from_secs(5));
            assert!(
                out.records.is_empty() && out.errors.len() == 1 && !out.not_undoable,
                "{moving} {far}: {out:?}"
            );
            assert!(source.exists() && read(&target) == "old");
        }
    }
}

/// Different items whose names could be taken for the same, both selected.
#[test]
fn no_selected_item_is_forgotten() {
    for (what, a, b) in [
        ("case", "a.txt", "A.txt"),
        ("kelvin", "k.txt", "\u{212A}.txt"),
        ("sharp s", "\u{df}.txt", "\u{1E9E}.txt"),
        ("ohm", "\u{3c9}.txt", "\u{2126}.txt"),
    ] {
        for op in 0..6 {
            let (_t, d) = temp();
            fs::create_dir(d.join("s")).unwrap();
            fs::create_dir(d.join("t")).unwrap();
            // In odd rounds case matters at the destination as well.
            if what == "case"
                && !(case_matters_in(&d.join("s"))
                    && (op % 2 == 0 || case_matters_in(&d.join("t"))))
            {
                break;
            }
            let (a, b) = (
                write(&d.join("s").join(a), "first"),
                write(&d.join("s").join(b), "second"),
            );
            assert_eq!(names(&d.join("s")).len(), 2, "{what}");
            let (request, far, expected) = match op {
                0 | 1 => (copy(&[&a, &b], &d.join("t"), false), false, (2, 2)),
                2 | 3 => (mv(&[&a, &b], &d.join("t"), false), true, (0, 2)),
                4 => (mv(&[&a, &b], &d.join("t"), false), false, (0, 2)),
                _ => (
                    OpRequest::Delete {
                        paths: vec![a, b],
                        permanent: true,
                    },
                    false,
                    (0, 0),
                ),
            };
            let (out, asked) = answered(request, far, |_| Resolution::KeepBoth);
            assert_eq!(
                (names(&d.join("s")).len(), names(&d.join("t")).len()),
                expected,
                "{what} {op} {out:?}"
            );
            assert_eq!(
                asked.len(),
                usize::from(what == "case" && op % 2 == 0),
                "{what} {op}"
            );
            assert!(
                out.errors.is_empty() && out.records.len() == 2,
                "{what} {op} {out:?}"
            );
        }
    }
}

#[test]
fn folders_that_differ_in_case_are_different() {
    let (_t, d) = temp();
    fs::create_dir(d.join("s")).unwrap();
    fs::create_dir(d.join("t")).unwrap();
    if !case_matters_in(&d.join("s")) {
        return;
    }
    let inside = write(&d.join("s/f/x"), "x");
    fs::create_dir(d.join("s/F")).unwrap();
    // "x" is not inside the other selected folder.
    let out = run(mv(&[&d.join("s/F"), &inside], &d.join("t"), false));
    assert!(
        out.errors.is_empty() && names(&d.join("t")) == ["F", "x"],
        "{out:?}"
    );
    // Nor is "f" the folder "F" itself.
    fs::rename(d.join("t/F"), d.join("s/F")).unwrap();
    let out = run(mv(&[&d.join("s/f")], &d.join("s/F"), false));
    assert!(out.errors.is_empty() && d.join("s/F/f").is_dir(), "{out:?}");
    // But the same path written differently is, and a folder never goes into itself.
    write(&d.join("plain/y"), "y");
    let out = run(mv(&[&d.join("plain")], &d.join("PLAIN"), false));
    assert!(
        out.errors.len() == 1 && d.join("plain/y").exists(),
        "{out:?}"
    );
    let twice = [d.join("plain/y"), d.join("PLAIN/Y")];
    let out = run(copy(&[&twice[0], &twice[1]], &d.join("t"), false));
    assert!(out.errors.is_empty() && out.records.len() == 1, "{out:?}");
    // Renaming one leaves the other alone.
    write(&d.join("s/n"), "small");
    write(&d.join("s/N"), "capital");
    let out = run(OpRequest::Rename {
        renames: vec![(d.join("s/n"), "N".into()), (d.join("s/N"), "m".into())],
    });
    assert!(out.errors.len() == 1 && out.records.len() == 1, "{out:?}");
    assert_eq!(
        (read(d.join("s/n")), read(d.join("s/m"))),
        ("small".into(), "capital".into())
    );
}

/// A selected link does not take along what is reached through it.
#[test]
fn items_behind_a_selected_link_are_not_forgotten() {
    let (_t, d) = temp();
    write(&d.join("real/f"), "f");
    fs::create_dir(d.join("t")).unwrap();
    junction(&d.join("link"), &d.join("real"));
    let out = run(mv(
        &[&d.join("link/f"), &d.join("link")],
        &d.join("t"),
        false,
    ));
    assert!(
        out.errors.is_empty() && names(&d.join("t")) == ["f", "link"],
        "{out:?}"
    );
}

/// Two copies of one drive, on which everything has the same identity (simulated).
#[test]
fn cloned_drives_are_different_drives() {
    let facts = |path: &Path| held::facts(path, false).unwrap();
    for moving in [false, true] {
        let (_t, d) = temp();
        let source = write(&d.join("one/f"), "new");
        let target = write(&d.join("two/f"), "old");
        let fresh = write(&d.join("one/g"), "g");
        junction(&d.join("alias"), &d.join("two"));
        *held::CLONES.lock() = Some(real(&d));
        // The same folder under two names is still recognised.
        let hidden = held::is_same_item(
            &real(&d).join("two/f"),
            &facts(&target),
            &d.join("alias/f"),
            &facts(&target),
        );
        let (out, _) = answered(
            transfer(moving, &[&source, &fresh], &d.join("two")),
            true,
            |_| Resolution::Replace,
        );
        *held::CLONES.lock() = None;
        assert!(hidden);
        assert!(out.errors.is_empty() && out.records.len() == 2, "{out:?}");
        assert_eq!(
            (read(d.join("two/f")), read(d.join("two/g"))),
            ("new".into(), "g".into())
        );
        assert_eq!(source.exists(), !moving);
    }
}

#[test]
fn what_records_do_not_cover_is_admitted() {
    // Deleted in part.
    let (_t, d) = temp();
    write(&d.join("F/a"), "a");
    let locked = write(&d.join("F/b"), "b");
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&locked)
        .unwrap();
    let out = run(OpRequest::Delete {
        paths: vec![d.join("F")],
        permanent: true,
    });
    drop(lock);
    assert!(
        out.not_undoable && out.records.is_empty() && !d.join("F/a").exists(),
        "{out:?}"
    );

    // Only an empty folder has gone.
    for far in [false, true] {
        let (_t, d) = temp();
        for n in ["s/F/a", "t/F/a"] {
            write(&d.join(n), n);
        }
        fs::create_dir(d.join("s/F/empty")).unwrap();
        fs::create_dir(d.join("t/F/empty")).unwrap();
        let (out, _) = answered(mv(&[&d.join("s/F")], &d.join("t"), false), far, |_| {
            Resolution::Skip
        });
        assert!(!d.join("s/F/empty").exists());
        assert!(
            matches!(out.records[..], [OpRecord::Moved { replaced: true, .. }]),
            "{far} {out:?}"
        );
    }

    // Ordinary operations are not affected.
    let (_t, d) = temp();
    let file = write(&d.join("s/f"), "f");
    fs::create_dir(d.join("t")).unwrap();
    assert!(!run(mv(&[&file], &d.join("t"), false)).not_undoable);
}

/// Work done before an internal error is reported, and that it may not be all.
#[test]
fn internal_errors_do_not_hide_what_was_done() {
    let shared = Shared::new(Arc::default(), Arc::default(), quiet());
    let made = OpRecord::Created {
        path: "made".into(),
    };
    let out = outcome_of(&shared, || {
        shared.record(made.clone());
        panic!("simulated");
    });
    assert_eq!(out.records, [made]);
    assert!(out.not_undoable && out.errors.len() == 1, "{out:?}");
}

fn all_texts(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_owned()];
    while let Some(dir) = open.pop() {
        for name in names(&dir) {
            assert!(!name.starts_with('~'), "{name} left");
            let path = dir.join(name);
            if path.is_dir() {
                open.push(path)
            } else {
                found.push(read(path))
            }
        }
    }
    found
}

/// Two moves of the same items at the same time, some of them cancelled, and new files appearing meanwhile.
#[test]
fn competing_moves_lose_nothing() {
    let mut seed = 12345u64;
    let mut random = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for round in 0..30 {
        let (_t, d) = temp();
        let mut all = Vec::new();
        for i in 0..12 {
            let text = format!(
                "content {i} {}",
                "x".repeat(if i % 4 == 0 { 1_200_000 } else { 10 })
            );
            write(&d.join(format!("s/F/{}/f{i}", i % 3)), &text);
            all.push(text);
        }
        fs::create_dir(d.join("t1")).unwrap();
        fs::create_dir(d.join("t2")).unwrap();
        let second = if random(3) == 0 { "t1" } else { "t2" };
        let source = d.join("s/F");
        let mut running = Vec::new();
        for dest in ["t1", second] {
            running.push(start_engine(
                mv(&[&source], &d.join(dest), false),
                0,
                quiet(),
                random(2) == 0,
            ));
            std::thread::sleep(Duration::from_micros(random(4000)));
        }
        for i in 0..3 {
            let late = format!("late {i}");
            if fs::write(source.join(format!("{i}/late{i}")), &late).is_ok() {
                all.push(late);
            }
        }
        if random(2) == 0 {
            std::thread::sleep(Duration::from_millis(random(15)));
            running[0].control.cancel();
        }
        let start = Instant::now();
        while !running.is_empty() {
            running.retain(|handle| {
                if let Some(question) = handle.control.question() {
                    handle
                        .control
                        .answer(vec![Resolution::KeepBoth; question.len()]);
                }
                handle
                    .outcome
                    .recv_timeout(Duration::from_millis(1))
                    .is_err()
            });
            assert!(start.elapsed() < Duration::from_secs(60), "hangs");
        }
        let found = all_texts(&d);
        assert!(all.iter().all(|t| found.contains(t)), "round {round}: lost");
        assert!(
            found.iter().all(|t| all.contains(t)),
            "round {round}: damaged"
        );
    }
}

/// Cancelled at any moment while replacing: each file is the old one or the new one.
#[test]
fn cancelled_replacements_are_whole() {
    for round in 0..36u64 {
        let (moving, far) = WAYS[round as usize % 3];
        let (_t, d) = temp();
        let sizes = [10usize, 5_000, 900_000, 1_100_000, 9_000_000];
        let old = "o".repeat(77);
        for (i, size) in sizes.iter().enumerate() {
            write(&d.join(format!("s/F/{i}")), &i.to_string().repeat(*size));
            write(&d.join(format!("t/F/{i}")), &old);
        }
        let handle = start_engine(
            transfer(moving, &[&d.join("s/F")], &d.join("t")),
            0,
            quiet(),
            far,
        );
        while handle.control.question().is_none() {
            std::thread::sleep(Duration::from_micros(100));
        }
        handle
            .control
            .answer(vec![Resolution::Replace; sizes.len()]);
        std::thread::sleep(Duration::from_micros(round * 600));
        handle.control.cancel();
        let out = handle
            .outcome
            .recv_timeout(Duration::from_secs(60))
            .unwrap();
        for (i, size) in sizes.iter().enumerate() {
            let new = i.to_string().repeat(*size);
            let source = fs::read_to_string(d.join(format!("s/F/{i}"))).ok();
            let target = read(d.join(format!("t/F/{i}")));
            assert!(target == new || target == old, "{i} damaged {out:?}");
            assert!(
                source.as_ref() == Some(&new) || (moving && source.is_none() && target == new),
                "{i} lost {out:?}"
            );
        }
        assert!(names(&d.join("t/F")).iter().all(|n| !n.starts_with('~')));
    }
}

/// Leaves nothing behind: whatever has gone to the bin is moved back before anything is judged.
#[test]
#[ignore = "uses the user's Recycle Bin"]
fn recycled_items_that_differ_in_case_are_told_apart() {
    super::tests::allow_windows();
    let (_t, d) = temp();
    fs::create_dir(d.join("s")).unwrap();
    if !case_matters_in(&d.join("s")) {
        return;
    }
    let (a, b) = (
        write(&d.join("s/a.txt"), "small"),
        write(&d.join("s/A.txt"), "capital"),
    );
    let out = run(OpRequest::Delete {
        paths: vec![a.clone(), b.clone()],
        permanent: false,
    });
    let gone = names(&d.join("s"));
    let items = out.records.iter().filter_map(|r| match r {
        OpRecord::Recycled { original, physical } => Some((physical.clone(), original.clone())),
        _ => None,
    });
    let back = run(OpRequest::Restore {
        items: items.collect(),
    });
    let rest = super::tests::bin_items_of(&d);
    let rescue = rest
        .iter()
        .enumerate()
        .map(|(i, p)| (p.clone(), d.join(format!("rest{i}"))));
    run(OpRequest::Restore {
        items: rescue.collect(),
    });
    assert!(super::tests::bin_items_of(&d).is_empty());
    assert!(rest.is_empty() && gone.is_empty(), "{out:?} {back:?}");
    assert_eq!(
        (read(a), read(b)),
        ("small".into(), "capital".into()),
        "{out:?} {back:?}"
    );
}
