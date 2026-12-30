//! One test for each way in which the engine once lost data, or could have.
use super::fidelity::{sddl, set_attrs, tool};
use super::tests::{
    HARD_LINKS, LINKS, PATIENCE, RIGHTS, STREAMS, copy, elsewhere, missing, mv, names, quiet, read,
    run, temp, write,
};
use super::transfer_tests::answered;
use super::*;
use fx_core::ops::Resolution;
use std::cell::Cell;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// (moving, to another volume)
pub(super) const WAYS: [(bool, bool); 3] = [(false, false), (true, false), (true, true)];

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

pub(super) fn transfer(moving: bool, sources: &[&Path], dest: &Path) -> OpRequest {
    if moving {
        mv(sources, dest, false)
    } else {
        copy(sources, dest, false)
    }
}

#[test]
fn moving_a_link_leaves_the_rights_of_its_target_alone() {
    if missing(LINKS | RIGHTS) {
        return;
    }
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
    if missing(LINKS) {
        return;
    }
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
                seen: None,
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
                    std::thread::sleep(Duration::from_millis(30));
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

/// Like a drive that keeps the time of the last change only in whole steps of so many seconds.
fn save_with_coarse_time(path: &Path, text: &str, step: u64) {
    fs::write(path, text).unwrap();
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let time = std::time::UNIX_EPOCH + Duration::from_secs(now / step * step);
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

/// So that two quick changes get the same time, and one that is not a multiple of two seconds.
pub(super) fn wait_for_an_odd_second() {
    while std::time::UNIX_EPOCH.elapsed().unwrap().as_millis() % 2000 / 100 != 10 {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// FAT and exFAT have steps of two seconds, some servers and older file systems of one.
#[test]
fn a_second_change_is_noticed_in_spite_of_coarse_times() {
    for step in [1, 2] {
        for (moving, far) in WAYS {
            let (_t, d) = temp();
            let source = write(&d.join("s/f.txt"), "new");
            let target = write(&d.join("t/f.txt"), "");
            wait_for_an_odd_second();
            save_with_coarse_time(&target, "old", step);
            let asked = Cell::new(0);
            let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
                asked.set(asked.get() + 1);
                if asked.get() > 1 {
                    return Resolution::Skip;
                }
                save_with_coarse_time(&target, "OLD", step);
                Resolution::Replace
            });
            let what = format!("step {step} moving {moving} far {far}: {out:?}");
            assert_eq!(asked.get(), 2, "{what}");
            assert_eq!((read(&target), read(&source)), ("OLD".into(), "new".into()));
        }
    }
}

/// Some programs save by deleting the file first.
#[test]
fn a_target_that_vanishes_during_the_wait_is_no_error() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let source = write(&d.join("s/f.txt"), "new");
        let target = write(&d.join("t/f.txt"), "");
        // Otherwise the wait could be over before the file is deleted.
        wait_for_an_odd_second();
        save_with_coarse_time(&target, "old", 2);
        // On a busy computer that can still happen. Then it is not to be the new one that is deleted.
        let old = disk::open(&target, windows::Win32::Storage::FileSystem::DELETE.0, 0).unwrap();
        let gone = {
            let target = target.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                let _ = disk::dispose(&target, &old);
            })
        };
        let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
            Resolution::Replace
        });
        gone.join().unwrap();
        let what = format!("moving {moving} far {far}: {out:?}");
        assert!(out.errors.is_empty() && read(&target) == "new", "{what}");
    }
}

/// The facts an original is deleted by must not fit a later version of it.
#[test]
fn facts_to_compare_with_do_not_fit_a_later_change() {
    let (_t, d) = temp();
    let file = write(&d.join("f"), "");
    wait_for_an_odd_second();
    save_with_coarse_time(&file, "one", 1);
    let path = literal(&file).unwrap();
    let before = held::before_copying(&path).unwrap();
    let shown = held::settled(&path).unwrap();
    save_with_coarse_time(&file, "two", 1);
    for before in [&before, &shown] {
        let gone = held::delete_unchanged(&path, before, true, || Ok(read(&file) == "one"));
        assert!(gone.is_err() && read(&file) == "two");
    }
    // Older files and those with exact times cost no time.
    let start = Instant::now();
    for time in [1_600_000_000_000, 1_600_000_000_123] {
        let handle = fs::File::options().write(true).open(&file).unwrap();
        let time = std::time::UNIX_EPOCH + Duration::from_millis(time);
        handle.set_modified(time).unwrap();
        drop(handle);
        held::settled(&path).unwrap();
    }
    assert!(start.elapsed() < Duration::from_secs(1));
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
    if missing(STREAMS) {
        return;
    }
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

/// Waits until a paused operation has come to its stop, however long it takes on a busy computer. False: it was finished
/// before the pause.
fn has_stopped(handle: &fx_core::ops::OpHandle) -> bool {
    let start = Instant::now();
    let control = Arc::as_ptr(&handle.control) as usize;
    loop {
        if sink::WAITING.lock().contains(&control) || handle.control.question().is_some() {
            return true;
        }
        if !handle.outcome.is_empty() {
            return false;
        }
        assert!(start.elapsed() < PATIENCE);
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Holds an operation between reading the folders and working on them.
fn interrupted(req: OpRequest, far: bool, then: impl FnOnce()) -> OpOutcome {
    let handle = start_engine(req, 0, quiet(), far);
    handle.control.set_paused(true);
    if has_stopped(&handle) {
        then();
    }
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
        assert!(start.elapsed() < PATIENCE);
    }
}

#[test]
fn a_folder_exchanged_for_a_link_is_not_followed() {
    if missing(LINKS) {
        return;
    }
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
    if missing(LINKS) {
        return;
    }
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
    if missing(RIGHTS) {
        return;
    }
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
    let data = vec![0xAB; if elsewhere() { 80 << 20 } else { 500 << 20 }];
    fs::write(d.join("s/big.bin"), &data).unwrap();
    // An empty file is only the probe for two folders being the same one; the copy has its full length from the beginning.
    let begun = || {
        names(&d.join("t"))
            .iter()
            .any(|name| fs::metadata(d.join("t").join(name)).is_ok_and(|m| m.len() > 0))
    };
    // Again if it gives up the fast way at that very moment: then there is nothing at all.
    let interrupted = || {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ops::safety_tests::copy_process"])
            .env("FX_COPY_DIR", &d)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !begun() && start.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(30));
        child.kill().unwrap();
        child.wait().unwrap();
        names(&d.join("t"))
    };
    let left = (0..10)
        .map(|_| interrupted())
        .inspect(|left| println!("left: {left:?}"))
        .find(|left| !left.is_empty())
        .unwrap_or_default();
    if left == ["big.bin"] {
        assert!(fs::read(d.join("t/big.bin")).unwrap() == data, "incomplete");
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
    if missing(STREAMS) {
        return;
    }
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
    if missing(RIGHTS) {
        return;
    }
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
            assert!(start.elapsed() < Duration::from_secs(30));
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
    if missing(LINKS) {
        return;
    }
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
    if missing(LINKS) {
        return;
    }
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
            assert!(start.elapsed() < PATIENCE, "hangs");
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
        let out = handle.outcome.recv_timeout(PATIENCE).unwrap();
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

/// What is known about an item from the first look must not be taken for granted later.
#[test]
fn a_folder_that_takes_the_place_of_a_file_is_left_alone() {
    for (moving, far) in WAYS {
        let mut hits = 0;
        for _ in 0..5 {
            let (_t, d) = temp();
            let file = write(&d.join("s/f"), "file");
            write(&d.join("other/f/inside"), "folder");
            fs::create_dir(d.join("t")).unwrap();
            let out = interrupted(transfer(moving, &[&file], &d.join("t")), far, || {
                if fs::rename(&file, d.join("aside")).is_ok() {
                    // A virus scanner may still have the new folder open.
                    let start = Instant::now();
                    while let Err(e) = fs::rename(d.join("other/f"), &file) {
                        assert!(start.elapsed() < Duration::from_secs(10), "{e}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    hits += 1;
                }
            });
            if d.join("aside").exists() {
                assert!(d.join("s/f/inside").exists(), "{moving} {far} {out:?}");
                assert!(
                    names(&d.join("t")).is_empty() && out.errors.len() == 1,
                    "{moving} {far} {out:?}"
                );
                assert!(out.records.is_empty());
            }
        }
        assert!(hits > 0, "{moving} {far} has not been tested");
    }
}

/// Many items of one folder are planned with the help of its listing, which is not always up to date.
const LISTED: usize = 100;

fn many_files(dir: &Path) -> Vec<PathBuf> {
    (0..LISTED)
        .map(|i| write(&dir.join(format!("f{i}.txt")), &format!("new {i}")))
        .collect()
}
fn transfer_all(moving: bool, sources: &[PathBuf], dest: &Path) -> OpRequest {
    transfer(
        moving,
        &sources.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
        dest,
    )
}

#[test]
fn conflicts_show_true_sizes() {
    if missing(HARD_LINKS) {
        return;
    }
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let files = many_files(&d.join("s"));
        // Written to under other names: a folder does not hear of that.
        let (source, target) = (d.join("s/f7.txt"), write(&d.join("t/F7.TXT"), "old"));
        for (file, size) in [(&source, 5000), (&target, 7000)] {
            let other = file.with_extension("other");
            fs::hard_link(file, d.join(other.file_name().unwrap())).unwrap();
            fs::write(d.join(other.file_name().unwrap()), vec![b'x'; size]).unwrap();
            fs::remove_file(d.join(other.file_name().unwrap())).unwrap();
        }
        let (out, asked) = answered(transfer_all(moving, &files, &d.join("t")), far, |_| {
            Resolution::Replace
        });
        let sizes: Vec<_> = asked
            .iter()
            .map(|c| (c.source.size, c.target.size))
            .collect();
        assert_eq!(sizes, [(5000, 7000)], "{moving} {far} {out:?}");
        assert!(
            out.errors.is_empty() && out.records.len() == LISTED,
            "{out:?}"
        );
        assert_eq!(
            (names(&d.join("t")).len(), read(&target).len()),
            (LISTED, 5000)
        );
    }
}

/// Names that a listing does not show, or not yet.
#[test]
fn names_missing_in_the_listing_are_noticed() {
    for (moving, far) in WAYS {
        let mut hits = 0;
        for _ in 0..4 {
            let (_t, d) = temp();
            let files = many_files(&d.join("s"));
            fs::create_dir(d.join("t")).unwrap();
            // The listing does not show the size of a file written to under another name either.
            let linked = !missing(HARD_LINKS);
            if linked {
                fs::hard_link(&files[99], d.join("other")).unwrap();
                fs::write(d.join("other"), vec![b'x'; 5000]).unwrap();
            }
            let handle = start_engine(transfer_all(moving, &files, &d.join("t")), 0, quiet(), far);
            handle.control.set_paused(true);
            if has_stopped(&handle) && names(&d.join("t")).is_empty() {
                hits += 1;
                write(&d.join("t/F99.txt"), "late");
            }
            handle.control.set_paused(false);
            let start = Instant::now();
            let mut asked = 0;
            let out = loop {
                if let Ok(out) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
                    break out;
                }
                if let Some(question) = handle.control.question() {
                    asked += question.len();
                    assert!(!linked || question[0].source.size == 5000);
                    handle
                        .control
                        .answer(vec![Resolution::KeepBoth; question.len()]);
                }
                assert!(start.elapsed() < PATIENCE);
            };
            assert!(out.errors.is_empty(), "{out:?}");
            if d.join("t/f99 (2).txt").exists() {
                assert_eq!(
                    (asked, read(d.join("t/F99.txt")), names(&d.join("t")).len()),
                    (1, "late".into(), LISTED + 1)
                );
            } else {
                assert_eq!((asked, names(&d.join("t")).len()), (0, LISTED));
            }
        }
        assert!(hits > 0, "{moving} {far} has not been tested");
    }
}

/// If it has one.
fn short_name(long: &Path) -> Option<std::ffi::OsString> {
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    let mut buf = [0u16; 1024];
    // SAFETY: valid string; the buffer is passed with its length.
    unsafe { GetShortPathNameW(&windows::core::HSTRING::from(long), Some(&mut buf)) };
    let short = PathBuf::from(crate::util::from_buf(&buf));
    let short = short.file_name()?.to_owned();
    (Some(short.as_os_str()) != long.file_name()).then_some(short)
}

/// The short name (8.3) of one file is the name of another one.
#[test]
fn short_names_are_taken_too() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let long = write(&d.join("t/a rather long name.txt"), "old");
        let Some(short) = short_name(&long) else {
            println!("this drive has no short names: not tested");
            return;
        };
        let mut files = many_files(&d.join("s"));
        files.push(write(&d.join("s").join(short), "new"));
        let (out, _) = answered(transfer_all(moving, &files, &d.join("t")), far, |_| {
            Resolution::KeepBoth
        });
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(
            (names(&d.join("t")).len(), read(&long)),
            (LISTED + 2, "old".into()),
            "{out:?}"
        );
    }
}

#[test]
fn listings_are_only_used_where_they_pay() {
    let (_t, d) = temp();
    many_files(&d);
    let of = |items| held::Listing::of(&d, items).is_some();
    if elsewhere() && !of(LISTED) {
        println!("this drive does not list identities: not tested");
        return;
    }
    assert!(!of(63) && of(64) && of(LISTED));
    for i in 0..1300 {
        fs::File::create(d.join(format!("more {i}"))).unwrap();
    }
    assert!(!of(64) && of(LISTED));
    assert!(held::Listing::of(&d.join("nothing"), LISTED).is_none());
    // The name has to be the one in the folder; otherwise the item itself is looked at.
    let listing = held::Listing::of(&d, LISTED).unwrap();
    assert!(listing.get("f1.txt".as_ref()).is_some() && listing.get("F1.txt".as_ref()).is_none());
    let (files, dest) = (many_files(&d.join("s")), d.join("t"));
    fs::create_dir(&dest).unwrap();
    let shouted = files.iter().map(|f| {
        d.join("s")
            .join(f.file_name().unwrap().to_str().unwrap().to_uppercase())
    });
    let out = run(transfer_all(true, &shouted.collect::<Vec<_>>(), &dest));
    assert!(
        out.errors.is_empty() && names(&dest).len() == LISTED,
        "{out:?}"
    );
}

/// `CASE_STAYS` is there only once.
static CASE_TESTS: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// A virus scanner opens every new name for a moment, also the one that such a file has in between.
#[test]
fn nothing_keeps_its_name_from_in_between() {
    let _alone = CASE_TESTS.lock();
    let (_t, d) = temp();
    let dir = d.join("CaseDir");
    fs::create_dir(&dir).unwrap();
    *disk::CASE_STAYS.lock() = Some(dir.clone());
    let stop = AtomicBool::new(false);
    let mut problems = Vec::new();
    std::thread::scope(|s| {
        s.spawn(|| {
            let mut seen = std::collections::HashSet::new();
            while !stop.load(Ordering::Relaxed) {
                for entry in fs::read_dir(&dir).unwrap().flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().starts_with("~rename") && seen.insert(name) {
                        let mut look = fs::OpenOptions::new();
                        let file = look.read(true).share_mode(3).open(entry.path());
                        std::thread::sleep(Duration::from_millis(20));
                        drop(file);
                    }
                }
            }
        });
        for i in 0..30 {
            let file = write(&dir.join(format!("a{i}.txt")), "a");
            let renames = vec![(file, format!("A{i}.txt"))];
            let out = run(OpRequest::Rename { renames });
            let left = names(&dir);
            if left.len() != i + 1 || left.iter().any(|n| n.starts_with('~')) {
                problems.push(format!("{left:?} {out:?}"));
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    *disk::CASE_STAYS.lock() = None;
    assert!(problems.is_empty(), "{problems:?}");
}

/// Selected search results from many folders: what is in the destination is read once, not once for each of the folders.
#[test]
fn a_destination_is_listed_once_for_all_origins() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let files: Vec<_> = (0..LISTED)
            .map(|i| write(&d.join(format!("s{i}/file {i}.txt")), "x"))
            .collect();
        let dest = d.join("t");
        many_files(&dest);
        let (out, asked) = answered(transfer_all(moving, &files, &dest), far, |_| {
            Resolution::Skip
        });
        assert!(out.errors.is_empty() && asked.is_empty(), "{out:?}");
        assert_eq!(names(&dest).len(), 2 * LISTED);
        let listings = held::LISTINGS.lock();
        let of_dest = listings
            .iter()
            .filter(|f| f.ends_with("t") && is_below(f, &d));
        assert_eq!(of_dest.count(), 1, "moving {moving} far {far}");
    }
}

/// The engine has its own way of writing the same path.
fn is_below(path: &Path, folder: &Path) -> bool {
    let name = folder.file_name().unwrap();
    path.parent().is_some_and(|p| p.file_name() == Some(name))
}

/// A folder whose name is the short one of another folder must not end up in that.
#[test]
fn keeping_both_never_merges_folders() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let long = d.join("t/a rather long folder name");
        write(&long.join("mine.txt"), "mine");
        let Some(short) = short_name(&long) else {
            println!("this drive has no short names: not tested");
            return;
        };
        write(&d.join("s").join(&short).join("theirs.txt"), "theirs");
        let mut sources = many_files(&d.join("s"));
        sources.push(d.join("s").join(&short));
        let sources: Vec<_> = sources.iter().map(PathBuf::as_path).collect();
        let request = if moving {
            mv(&sources, &d.join("t"), true)
        } else {
            copy(&sources, &d.join("t"), true)
        };
        let (out, _) = answered(request, far, |_| Resolution::KeepBoth);
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(names(&long), ["mine.txt"], "moving {moving} far {far}");
        assert_eq!(names(&d.join("t")).len(), LISTED + 2, "{out:?}");
    }
}

/// Two items of the same name: the question about the second one comes later and shows what it is like by then.
#[test]
fn later_questions_show_the_present_state() {
    const LATER: &str = "new b, much longer than before";
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let a = write(&d.join("a/f.txt"), "a");
        let b = write(&d.join("b/f.txt"), "old b");
        write(&d.join("t/f.txt"), "there");
        let asked = Cell::new(0);
        let request = transfer(moving, &[&a, &b], &d.join("t"));
        let (out, conflicts) = answered(request, far, |_| {
            asked.set(asked.get() + 1);
            if asked.get() > 1 {
                return Resolution::Replace;
            }
            // Saved the way editors do it.
            let other = write(&d.join("b/other"), LATER);
            fs::rename(other, &b).unwrap();
            Resolution::Skip
        });
        let what = format!("moving {moving} far {far}: {out:?}");
        assert!(out.errors.is_empty() && conflicts.len() == 2, "{what}");
        assert_eq!(conflicts[1].source.size, LATER.len() as u64, "{what}");
        assert_eq!(read(d.join("t/f.txt")), LATER, "{what}");
    }
}

/// exFAT reports success for a change of nothing but the case of a name, and does nothing (simulated).
#[test]
fn case_changes_arrive_on_every_drive() {
    let _alone = CASE_TESTS.lock();
    let (_t, d) = temp();
    write(&d.join("a.txt"), "a");
    write(&d.join("dir/x"), "x");
    *disk::CASE_STAYS.lock() = Some(d.clone());
    let renames = vec![
        (d.join("a.txt"), "A.TXT".into()),
        (d.join("dir"), "Dir".into()),
    ];
    let out = run(OpRequest::Rename { renames });
    let after = names(&d);
    let undone = run(fx_core::undo::invert(&out).unwrap());
    let back = names(&d);
    // Somebody holds the file: it keeps its name, and nothing else is left.
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(d.join("a.txt"))
        .unwrap();
    let locked = run(OpRequest::Rename {
        renames: vec![(d.join("a.txt"), "A.txt".into())],
    });
    drop(lock);
    *disk::CASE_STAYS.lock() = None;
    assert!(out.errors.is_empty() && out.records.len() == 2, "{out:?}");
    assert_eq!(after, ["A.TXT", "Dir"]);
    assert!(undone.errors.is_empty(), "{undone:?}");
    assert_eq!(
        (back, read(d.join("a.txt")), read(d.join("dir/x"))),
        (vec!["a.txt".into(), "dir".into()], "a".into(), "x".into())
    );
    assert!(
        locked.records.is_empty() && locked.errors.len() == 1,
        "{locked:?}"
    );
    assert_eq!(names(&d), ["a.txt", "dir"]);
}

/// Rights are taken over through the open file, which has to give the same as the way by path (used for folders).
#[test]
fn both_ways_of_adopting_rights_agree() {
    if missing(RIGHTS) {
        return;
    }
    for old_style in [false, true] {
        let (_t, d) = temp();
        if old_style {
            super::fidelity::old_style_rights(&d);
        }
        let dir = |name: &str| literal(&d.join(name)).unwrap();
        fs::create_dir_all(dir("from")).unwrap();
        fs::create_dir_all(dir("to")).unwrap();
        everyone(&d.join("from"));
        assert!(tool(
            "icacls",
            &[
                d.join("to").to_str().unwrap(),
                "/grant",
                "*S-1-5-11:(OI)(CI)(M)"
            ]
        ));
        let mut results = Vec::new();
        for way in ["path", "handle"] {
            for (name, args) in [
                ("plain", &[][..]),
                ("granted", &["/grant", "*S-1-5-32-545:(R)"]),
                ("protected", &["/inheritance:d"]),
            ] {
                let name = format!("{name} {way}");
                let file = write(&d.join("from").join(&name), "x");
                if !args.is_empty() {
                    assert!(tool("icacls", &[&[file.to_str().unwrap()], args].concat()));
                }
                let (from, to) = (dir("from").join(&name), dir("to").join(&name));
                let id = held::facts(&from, false).unwrap().id;
                if way == "path" {
                    let rights = disk::Rights::of(&from).unwrap();
                    held::relocate(&from, &id, &to, None).unwrap();
                    disk::adopt_rights(&to, &rights).unwrap();
                } else {
                    held::relocate_adopting(&from, &id, &to, None).unwrap();
                }
                results.push(sddl(&d.join("to").join(&name)));
            }
        }
        let (path, handle) = results.split_at(3);
        assert_eq!(path, handle);
        // World = the old folder's, authenticated users = the new one's.
        let has = |i: usize| (handle[i].contains(";;;WD)"), handle[i].contains(";;;AU)"));
        assert_eq!(
            [has(0), has(1), has(2)],
            [(false, true), (false, true), (true, false)],
            "{handle:#?}"
        );
    }
}
