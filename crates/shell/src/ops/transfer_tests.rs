use super::fidelity::{
    build, by_windows, describe, differences, old_style_rights, set_attrs, set_times, tool,
};
use super::tests::{
    HARD_LINKS, LINKS, PATIENCE, RIGHTS, SPARSE, STREAMS, allow_windows, bin_items_of, clean, copy,
    elsewhere, missing, mv, names, quiet, read, run, temp, write,
};
use super::*;
use fx_core::ops::{Conflict, Resolution};
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant, SystemTime};

/// Runs a request and answers every question with `decide`. Returns the outcome and all conflicts that were shown.
pub(super) fn answered(
    req: OpRequest,
    other_volume: bool,
    decide: impl Fn(&Conflict) -> Resolution,
) -> (OpOutcome, Vec<Conflict>) {
    let handle = start_engine(req, 0, quiet(), other_volume);
    let mut asked = Vec::new();
    let start = Instant::now();
    loop {
        if let Ok(out) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
            return (out, asked);
        }
        if let Some(question) = handle.control.question() {
            asked.extend(question.iter().cloned());
            handle
                .control
                .answer(question.iter().map(&decide).collect());
        }
        assert!(start.elapsed() < PATIENCE, "hangs");
    }
}

fn copied(from: &Path, to: PathBuf, replaced: bool) -> OpRecord {
    OpRecord::Copied {
        from: from.into(),
        to,
        replaced,
    }
}
fn moved(from: &Path, to: PathBuf, replaced: bool) -> OpRecord {
    OpRecord::Moved {
        from: from.into(),
        to,
        replaced,
    }
}

fn shared() -> Arc<Shared> {
    Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()))
}

fn rmdir_link(path: &Path) {
    let _ = fs::remove_dir(path);
}

#[test]
#[ignore = "uses Windows' copy engine"]
fn copies_are_the_same_as_explorers() {
    allow_windows();
    let (_t, d) = temp();
    let source = d.join("source");
    fs::create_dir(&source).unwrap();
    build(&source);
    let started = SystemTime::now();
    let items: Vec<_> = names(&source).iter().map(|n| source.join(n)).collect();
    let results = [true, false].map(|ours| {
        let dest = d.join(if ours { "ours" } else { "windows" });
        let single = dest.join("single");
        fs::create_dir(&dest).unwrap();
        // Different rights than at the source, so that wrongly copied ones would show.
        assert!(tool(
            "icacls",
            &[dest.to_str().unwrap(), "/grant", "*S-1-5-11:(OI)(CI)(M)"]
        ));
        fs::create_dir(&single).unwrap();
        // The folder, and everything in it as single items.
        for (sources, to) in [(vec![source.clone()], &dest), (items.clone(), &single)] {
            if ours {
                let expected: Vec<_> = sources
                    .iter()
                    .map(|s| copied(s, to.join(s.file_name().unwrap()), false))
                    .collect();
                let records = clean(OpRequest::Copy {
                    sources,
                    dest_dir: to.clone(),
                    keep_both: false,
                });
                assert_eq!(records, expected);
            } else {
                by_windows(&sources, to, false, FILEOPERATION_FLAGS(0));
            }
        }
        describe(&dest, started)
    });
    let differences = differences(&results[0], &results[1]);
    assert!(differences.is_empty(), "{differences}");
    assert!(results[0].len() > 60);
    rmdir_link(&source.join("links/cycle"));
}

#[test]
#[ignore = "uses Windows' copy engine"]
fn moves_and_replacements_are_the_same_as_explorers() {
    allow_windows();
    let started = SystemTime::now();
    std::thread::sleep(Duration::from_millis(20));
    let results = [true, false].map(|ours| {
        let (_t, d) = temp();
        let mut all = std::collections::BTreeMap::new();
        for moving in [false, true] {
            let (src, dst) = (
                d.join(format!("src{moving}")),
                d.join(format!("dst{moving}")),
            );
            fs::create_dir_all(&dst).unwrap();
            assert!(tool(
                "icacls",
                &[dst.to_str().unwrap(), "/grant", "*S-1-5-11:(OI)(CI)(M)"]
            ));
            for n in [
                "plain",
                "read-only",
                "granted",
                "streams",
                "hidden",
                "fresh",
                "dir/inside",
            ] {
                let s = write(&src.join(n), "new content");

                set_times(&s, 900_000);
                if n == "fresh" || n == "dir/inside" {
                    continue;
                }
                let t = write(&dst.join(n), "old");
                set_times(&t, 500_000);
                match n {
                    "granted" => assert!(tool(
                        "icacls",
                        &[t.to_str().unwrap(), "/grant", "*S-1-1-0:(R)"]
                    )),
                    "streams" => {
                        fs::write(format!("{}:old", t.display()), "stream").unwrap();
                        fs::write(format!("{}:new", s.display()), "stream").unwrap();
                        set_times(&s, 900_000);
                    }
                    "read-only" => set_attrs(&t, 0x21),
                    "hidden" => set_attrs(&t, 0x22),
                    _ => {}
                }
            }
            let sources: Vec<_> = names(&src).iter().map(|n| src.join(n)).collect();
            if ours {
                let request = if moving {
                    OpRequest::Move {
                        sources,
                        dest_dir: dst.clone(),
                        keep_both: false,
                    }
                } else {
                    OpRequest::Copy {
                        sources,
                        dest_dir: dst.clone(),
                        keep_both: false,
                    }
                };
                let (out, asked) = answered(request, false, |_| Resolution::Replace);
                assert!(out.errors.is_empty() && asked.len() == 5, "{out:?}");
            } else {
                by_windows(&sources, &dst, moving, FOF_NOCONFIRMATION);
            }
            assert_eq!(names(&src).is_empty(), moving);
            for (name, line) in describe(&dst, started) {
                // Creation and modification times of the two runs differ where they were set relative to now.
                let line = line
                    .split(' ')
                    .filter(|w| w.parse::<u64>().is_err() || w.len() < 15)
                    .collect::<Vec<_>>();
                all.insert(format!("{moving} {name}"), line.join(" "));
            }
        }
        all
    });
    let differences = differences(&results[0], &results[1]);
    assert!(differences.is_empty(), "{differences}");
}

#[test]
#[ignore = "uses Windows' copy engine"]
fn same_names_as_explorer() {
    allow_windows();
    let files = [
        "a.txt",
        "a.tar.gz",
        ".gitignore",
        "noext",
        "a - Copy.txt",
        "b (2).txt",
        "c - Copy (2).txt",
        "trail..txt",
        "sp ace .txt",
        "UP.TXT",
        "x (1) (5).txt",
        "(3) y.txt",
        "z(4).txt",
        "q (07).txt",
        "w (x) (2).txt",
        "Ж.txt",
        "v (1.txt",
    ];
    let folders = ["dir", "dir.v1.2", "dir - Copy", "e (3)"];
    let results = [true, false].map(|ours| {
        let (_t, d) = temp();
        for n in files {
            write(&d.join(n), n);
        }
        for n in folders {
            write(&d.join(n).join("inside"), n);
        }
        let sources: Vec<_> = files.iter().chain(&folders).map(|n| d.join(n)).collect();
        for _ in 0..3 {
            if ours {
                let request = OpRequest::Copy {
                    sources: sources.clone(),
                    dest_dir: d.clone(),
                    keep_both: false,
                };
                assert_eq!(clean(request).len(), sources.len());
            } else {
                by_windows(&sources, &d, false, FOF_RENAMEONCOLLISION);
            }
        }
        names(&d)
    });
    assert_eq!(results[0], results[1]);
}

/// a/{dir/{one,both,sub/both}, f, x} onto b/{dir/{two,both,sub/both}, f, x/}.
fn colliding(d: &Path) -> (Vec<PathBuf>, PathBuf) {
    for n in ["dir/one", "dir/both", "dir/sub/both", "f", "x"] {
        write(&d.join("a").join(n), &format!("new {n}"));
    }
    for n in ["dir/two", "dir/both", "dir/sub/both", "f", "x/inside"] {
        write(&d.join("b").join(n), &format!("old {n}"));
    }
    (
        ["dir", "f", "x"].map(|n| d.join("a").join(n)).to_vec(),
        d.join("b"),
    )
}

/// Text of every file below `dir`, by relative path.
pub(super) fn texts(dir: &Path) -> std::collections::BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut std::collections::BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let name = entry
                .path()
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .replace('\\', "/");
            if entry.file_type().unwrap().is_dir() {
                out.insert(format!("{name}/"), String::new());
                walk(root, &entry.path(), out);
            } else {
                let link = fs::read_link(entry.path()).map(|t| format!("-> {}", t.display()));
                let text =
                    || String::from_utf8_lossy(&fs::read(entry.path()).unwrap()).into_owned();
                out.insert(name, link.unwrap_or_else(|_| text()));
            }
        }
    }
    let mut out = Default::default();
    walk(dir, dir, &mut out);
    out
}

fn all_ways() -> [(bool, bool); 3] {
    // (moving, other volume)
    [(false, false), (true, false), (true, true)]
}

fn request(moving: bool, sources: &[PathBuf], dest: &Path) -> OpRequest {
    let (sources, dest_dir) = (sources.to_vec(), dest.to_owned());
    if moving {
        OpRequest::Move {
            sources,
            dest_dir,
            keep_both: false,
        }
    } else {
        OpRequest::Copy {
            sources,
            dest_dir,
            keep_both: false,
        }
    }
}

#[test]
fn collisions_are_asked_once_and_answers_followed() {
    for (moving, far) in all_ways() {
        for answer in [Resolution::Replace, Resolution::Skip, Resolution::KeepBoth] {
            let (_t, d) = temp();
            let (sources, dest) = colliding(&d);
            let (before_a, before_b) = (texts(&d.join("a")), texts(&dest));
            let (out, asked) = answered(request(moving, &sources, &dest), far, |_| answer);
            let what = format!("moving {moving} far {far} {answer:?}");
            assert!(out.errors.is_empty() && !out.aborted, "{what}: {out:?}");
            let mut paths: Vec<_> = asked
                .iter()
                .map(|c| c.target.path.strip_prefix(&dest).unwrap().to_str().unwrap())
                .collect();
            paths.sort_unstable();
            assert_eq!(paths, ["dir\\both", "dir\\sub\\both", "f", "x"], "{what}");
            let x = asked.iter().find(|c| c.target.path.ends_with("x")).unwrap();
            assert!(!x.can_replace() && x.target.is_dir && !x.source.is_dir && x.source.size == 5);
            assert!(x.source.modified > 0 && x.target.modified > 0);

            let (after_a, after_b) = (texts(&d.join("a")), texts(&dest));
            // What was there before and was not to be replaced is untouched.
            for (name, text) in &before_b {
                let replaced = answer == Resolution::Replace
                    && matches!(&**name, "f" | "dir/both" | "dir/sub/both");
                let expected = if replaced {
                    format!("new {name}")
                } else {
                    text.clone()
                };
                assert_eq!(after_b[name], expected, "{what} {name}");
            }
            assert_eq!(after_b["dir/one"], "new dir/one");
            let extra: Vec<_> = after_b
                .keys()
                .filter(|k| !before_b.contains_key(*k))
                .collect();
            match answer {
                Resolution::KeepBoth => {
                    assert_eq!(
                        extra,
                        [
                            "dir/both (2)",
                            "dir/one",
                            "dir/sub/both (2)",
                            "f (2)",
                            "x (2)"
                        ],
                        "{what}"
                    );
                    assert_eq!((&*after_b["f (2)"], &*after_b["x (2)"]), ("new f", "new x"));
                }
                _ => assert_eq!(extra, ["dir/one"], "{what}"),
            }
            // Sources: all there after a copy; after a move only what was skipped (x could not be replaced either).
            let left: Vec<_> = after_a.keys().map(String::as_str).collect();
            let expected: &[&str] = match (moving, answer) {
                (false, _) => &[
                    "dir/",
                    "dir/both",
                    "dir/one",
                    "dir/sub/",
                    "dir/sub/both",
                    "f",
                    "x",
                ],
                (true, Resolution::Replace) => &["x"],
                (true, Resolution::Skip) => {
                    &["dir/", "dir/both", "dir/sub/", "dir/sub/both", "f", "x"]
                }
                (true, Resolution::KeepBoth) => &[],
            };
            assert_eq!(left, expected, "{what}");
            assert!(after_a.iter().all(|(k, v)| before_a[k] == *v));

            let record = |from: &Path, to: PathBuf, replaced| {
                if moving {
                    moved(from, to, replaced)
                } else {
                    copied(from, to, replaced)
                }
            };
            let expected = match answer {
                Resolution::Replace => {
                    vec![
                        record(&sources[0], dest.join("dir"), true),
                        record(&sources[1], dest.join("f"), true),
                    ]
                }
                Resolution::Skip => vec![record(&sources[0], dest.join("dir"), true)],
                Resolution::KeepBoth => vec![
                    record(&sources[0], dest.join("dir"), true),
                    record(&sources[1], dest.join("f (2)"), false),
                    record(&sources[2], dest.join("x (2)"), false),
                ],
            };
            assert_eq!(out.records, expected, "{what}");
        }
    }
}

#[test]
fn folder_onto_a_file() {
    for (moving, far) in all_ways() {
        let (_t, d) = temp();
        write(&d.join("a/n/deep/file"), "new");
        write(&d.join("b/n"), "old");
        let run = |answer| {
            answered(
                request(moving, &[d.join("a/n")], &d.join("b")),
                far,
                move |_| answer,
            )
            .0
        };
        assert!(run(Resolution::Replace).records.is_empty());
        assert_eq!(
            (read(d.join("b/n")), read(d.join("a/n/deep/file"))),
            ("old".into(), "new".into())
        );
        let out = run(Resolution::KeepBoth);
        assert_eq!(out.records.len(), 1, "{out:?}");
        assert_eq!(
            (read(d.join("b/n")), read(d.join("b/n (2)/deep/file"))),
            ("old".into(), "new".into())
        );
        assert_eq!(d.join("a/n").exists(), !moving);
    }
}

#[test]
fn cancelling_the_question_changes_nothing() {
    for (moving, far) in all_ways() {
        let (_t, d) = temp();
        let (sources, dest) = colliding(&d);
        let before = texts(&d);
        let handle = start_engine(request(moving, &sources, &dest), 0, quiet(), far);
        while handle.control.question().is_none() {
            std::thread::sleep(Duration::from_millis(1));
        }
        handle.control.cancel();
        let out = handle.outcome.recv_timeout(PATIENCE).unwrap();
        assert!(
            out.aborted && out.records.is_empty() && out.errors.is_empty(),
            "{out:?}"
        );
        assert_eq!(texts(&d), before);
    }
}

#[test]
fn same_names_from_different_folders() {
    for (moving, far) in all_ways() {
        let (_t, d) = temp();
        let sources = ["1", "2", "3"].map(|n| write(&d.join(n).join("same.txt"), n));
        fs::create_dir(d.join("dest")).unwrap();
        let (out, asked) = answered(request(moving, &sources, &d.join("dest")), far, |c| {
            if c.source.path.starts_with(d.join("2")) {
                Resolution::KeepBoth
            } else {
                Resolution::Replace
            }
        });
        assert!(out.errors.is_empty() && asked.len() == 2, "{out:?}");
        let expected = [
            ("same (2).txt".to_owned(), "2".to_owned()),
            ("same.txt".into(), "3".into()),
        ];
        assert_eq!(texts(&d.join("dest")), expected.into());
    }
}

/// The name is taken after the trees have been read: the user is asked again, for this item only.
#[test]
fn never_overwrites_what_appears_meanwhile() {
    let (_t, d) = temp();
    let sources = [
        write(&d.join("a.txt"), "new"),
        write(&d.join("c.txt"), "new c"),
    ];
    write(&d.join("dest/c.txt"), "old c");
    let handle = start(
        copy(&[&sources[0], &sources[1]], &d.join("dest"), false),
        0,
        quiet(),
    );
    let mut rounds = Vec::new();
    let out = loop {
        if let Some(question) = handle.control.question() {
            // While the user is thinking, somebody else creates the other file.
            if rounds.is_empty() {
                write(&d.join("dest/a.txt"), "theirs");
            }
            rounds.push(
                question
                    .iter()
                    .map(|c| c.target.path.clone())
                    .collect::<Vec<_>>(),
            );
            handle.control.answer(vec![if rounds.len() == 1 {
                Resolution::Replace
            } else {
                Resolution::KeepBoth
            }]);
        }
        if let Ok(out) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
            break out;
        }
    };
    assert_eq!(
        rounds,
        [vec![d.join("dest/c.txt")], vec![d.join("dest/a.txt")]]
    );
    assert!(out.errors.is_empty(), "{out:?}");
    let expected = [
        ("a (2).txt", "new"),
        ("a.txt", "theirs"),
        ("c.txt", "new c"),
    ];
    assert_eq!(
        texts(&d.join("dest")),
        expected.map(|(a, b)| (a.to_owned(), b.to_owned())).into()
    );
}

#[test]
fn replacing_a_locked_file_leaves_it_intact() {
    for (moving, far) in all_ways() {
        let (_t, d) = temp();
        let source = write(&d.join("a/f"), "new");
        let target = write(&d.join("b/f"), "old");
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&target)
            .unwrap();
        let (out, _) = answered(
            request(moving, std::slice::from_ref(&source), &d.join("b")),
            far,
            |_| Resolution::Replace,
        );
        // Moving away an open target is refused as "access denied", which Windows' engine would then ask about.
        drop(lock);
        assert!(out.records.is_empty(), "{out:?}");
        assert_eq!((read(&source), read(&target)), ("new".into(), "old".into()));
        assert_eq!(names(&d.join("b")), ["f"], "temporary file left behind");
    }
}

/// The copy has its final name already when it is cancelled, at the very end.
#[test]
fn nothing_stays_of_a_copy_cancelled_at_the_end() {
    let (_t, d) = temp();
    if !disk::Volume::of(&d).in_order {
        return;
    }
    let data = "x".repeat(2 << 20);
    let target = d.join("b");
    fs::create_dir(&target).unwrap();
    for name in ["other.jpg", "cancel.jpg"] {
        let source = write(&d.join("a").join(name), &data);
        let (out, _) = answered(
            request(false, std::slice::from_ref(&source), &target),
            false,
            |_| Resolution::Skip,
        );
        let expected = if name == "other.jpg" {
            vec![copied(&source, target.join(name), false)]
        } else {
            Vec::new()
        };
        assert_eq!(out.records, expected, "{out:?}");
        assert_eq!(names(&target), ["other.jpg"], "{name}");
        assert_eq!(read(&source), data);
    }
}

/// The same file under two paths must survive being "replaced by itself".
#[test]
fn a_file_is_never_replaced_by_itself() {
    if missing(LINKS) {
        return;
    }
    for (moving, far) in all_ways() {
        let (_t, d) = temp();
        let file = write(&d.join("real/sub/f.txt"), "precious");
        fs::create_dir(d.join("dest")).unwrap();
        assert!(tool(
            "cmd",
            &[
                "/c",
                "mklink",
                "/J",
                d.join("dest/sub").to_str().unwrap(),
                d.join("real/sub").to_str().unwrap()
            ]
        ));
        let (out, _) = answered(
            request(moving, &[d.join("real/sub")], &d.join("dest")),
            far,
            |_| Resolution::Replace,
        );
        assert_eq!(read(&file), "precious", "{out:?}");
        assert_eq!(names(&d.join("real/sub")), ["f.txt"]);
        rmdir_link(&d.join("dest/sub"));
    }
}

#[test]
fn moves_to_another_volume_are_complete() {
    if missing(RIGHTS | SPARSE | LINKS | STREAMS | HARD_LINKS) {
        return;
    }
    let (_t, d) = temp();
    let source = d.join("source");
    fs::create_dir(&source).unwrap();
    build(&source);
    let link_target = fs::read_link(source.join("links/junction")).unwrap();
    rmdir_link(&source.join("links/cycle"));
    let before: Vec<_> = describe(&source, SystemTime::now()).into_keys().collect();
    let hashes = |root: &Path| {
        texts(root)
            .into_iter()
            .map(|(k, v)| (k, v.len()))
            .collect::<Vec<_>>()
    };
    let contents = hashes(&source);
    fs::create_dir(d.join("dest")).unwrap();
    let out = start_engine(mv(&[&source], &d.join("dest"), false), 0, quiet(), true)
        .outcome
        .recv_timeout(PATIENCE)
        .unwrap();
    assert!(out.errors.is_empty(), "{out:?}");
    let arrived = d.join("dest/source");
    assert_eq!(out.records, [moved(&source, arrived.clone(), false)]);
    assert!(!source.exists());
    assert_eq!(
        describe(&arrived, SystemTime::now())
            .into_keys()
            .collect::<Vec<_>>(),
        before
    );
    assert_eq!(hashes(&arrived), contents);
    assert_eq!(
        attributes(&arrived.join("readonly.txt")).unwrap() & 0x21,
        0x21
    );
    // Data attached to a folder has come along, unlike with a copy.
    assert_eq!(
        read(format!("{}:note", arrived.join("folder stream").display())),
        "on a folder"
    );
    // The link itself has moved, not what it points to.
    assert_eq!(
        fs::read_link(arrived.join("links/junction")).unwrap(),
        link_target
    );
    rmdir_link(&arrived.join("links/junction"));
}

#[test]
fn a_move_keeps_what_could_not_be_copied() {
    let (_t, d) = temp();
    let locked = write(&d.join("dir/sub/locked"), "locked");
    write(&d.join("dir/free"), "free");
    fs::create_dir(d.join("dest")).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();
    let (out, _) = answered(
        request(true, &[d.join("dir")], &d.join("dest")),
        true,
        |_| Resolution::Skip,
    );
    drop(lock);
    assert_eq!(
        (out.errors.len(), &out.errors[0].path),
        (1, &locked),
        "{out:?}"
    );
    assert_eq!(
        out.records,
        [moved(&d.join("dir"), d.join("dest/dir"), true)]
    );
    assert_eq!(read(&locked), "locked");
    assert!(!d.join("dir/free").exists() && !d.join("dest/dir/sub/locked").exists());
    assert_eq!(read(d.join("dest/dir/free")), "free");
}

#[test]
fn no_room_means_no_start() {
    if missing(SPARSE) {
        return;
    }
    let (_t, d) = temp();
    let huge = write(&d.join("dir/huge.bin"), "x");
    write(&d.join("dir/small.bin"), "x");
    let name = huge.to_str().unwrap();
    assert!(tool("fsutil", &["sparse", "setflag", name]));
    assert!(tool("fsutil", &["file", "seteof", name, "15000000000000"]));
    fs::create_dir(d.join("dest")).unwrap();
    let out = run(copy(&[&d.join("dir")], &d.join("dest"), false));
    assert!(
        out.records.is_empty() && out.errors.len() == 1 && out.errors[0].message.contains("space"),
        "{out:?}"
    );
    assert!(names(&d.join("dest")).is_empty());
}

#[test]
fn deep_and_odd_names() {
    for (moving, far) in all_ways() {
        let (_t, d) = temp();
        let mut deep = PathBuf::from(format!(r"\\?\{}", d.join("tree").display()));
        for _ in 0..8 {
            deep.push("a rather long folder name to exceed the limit");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("dot."), "dot").unwrap();
        fs::write(deep.join("nul"), "nul").unwrap();
        fs::create_dir(d.join("dest")).unwrap();
        let (out, _) = answered(
            request(moving, &[d.join("tree")], &d.join("dest")),
            far,
            |_| Resolution::Skip,
        );
        assert!(out.errors.is_empty() && out.records.len() == 1, "{out:?}");
        let there = PathBuf::from(deep.to_str().unwrap().replace(r"\tree\", r"\dest\tree\"));
        assert_eq!(
            (read(there.join("dot.")), read(there.join("nul"))),
            ("dot".into(), "nul".into())
        );
        assert_eq!(d.join("tree").exists(), !moving);
        clean(OpRequest::Delete {
            paths: vec![d.join("dest")],
            permanent: true,
        });
        if !moving {
            clean(OpRequest::Delete {
                paths: vec![d.join("tree")],
                permanent: true,
            });
        }
        assert!(names(&d).is_empty());
    }
}

#[test]
fn cancel_in_the_middle_of_a_folder() {
    // On a very busy computer the copy can be complete before this thread comes to pausing it.
    let mut too_late = 0;
    let mut ways = vec![false, true];
    while let Some(&moving) = ways.last() {
        let (_t, d) = temp();
        for i in 0..100 {
            write(&d.join(format!("dir/small/{i}")), "small");
        }
        let huge = d.join("dir/huge.bin");
        let size: u64 = if elsewhere() { 80 << 20 } else { 400 << 20 };
        fs::write(&huge, vec![1u8; size as usize]).unwrap();
        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        let handle = start_engine(request(moving, &[d.join("dir")], &dest), 0, quiet(), true);
        let start = Instant::now();
        while handle.progress.lock().done < 10 << 20 {
            assert!(start.elapsed() < PATIENCE, "no progress");
            std::thread::yield_now();
        }
        handle.control.set_paused(true);
        // What is being written at that moment is finished, which takes a slow drive a while. Without a pause the copy
        // would come to its end.
        let still = Duration::from_millis(if elsewhere() { 5_000 } else { 400 });
        let (mut paused, mut since) = (handle.progress.lock().clone(), Instant::now());
        while since.elapsed() < still {
            assert!(start.elapsed() < PATIENCE, "no standstill");
            std::thread::sleep(Duration::from_millis(5));
            let now = handle.progress.lock().clone();
            if now.done != paused.done {
                (paused, since) = (now, Instant::now());
            }
        }
        if !handle.outcome.is_empty() {
            too_late += 1;
            assert!(too_late < 10, "pause had no effect");
            continue;
        }
        ways.pop();
        assert!(paused.in_bytes && paused.total > size && paused.done < paused.total);

        let start = Instant::now();
        handle.control.cancel();
        let out = handle.outcome.recv_timeout(PATIENCE).unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(if elsewhere() { 10_000 } else { 2_000 }),
            "{:?}",
            start.elapsed()
        );
        assert!(out.aborted && out.errors.is_empty(), "{out:?}");
        // On a very busy computer it may have been complete before the pause, with some of the small ones left.
        let arrived = dest.join("dir/huge.bin");
        assert!(
            !arrived.exists() || fs::read(&arrived).unwrap() == vec![1u8; size as usize],
            "unfinished file left behind"
        );
        // Recorded as a copy, because all originals are still there: undo can recycle what has arrived.
        assert_eq!(
            out.records,
            [copied(&d.join("dir"), dest.join("dir"), false)]
        );
        assert_eq!(names(&d.join("dir/small")).len(), 100);
        assert_eq!(fs::metadata(&huge).unwrap().len(), size);
    }
}

#[test]
fn many_files() {
    const COUNT: usize = 2000;
    let (_t, d) = temp();
    for i in 0..COUNT {
        write(&d.join(format!("src/{}/{i}.txt", i % 50)), &i.to_string());
    }
    fs::create_dir(d.join("dest")).unwrap();
    let start = Instant::now();
    assert_eq!(
        clean(copy(&[&d.join("src")], &d.join("dest"), false)).len(),
        1
    );
    println!("{COUNT} files copied in {:?}", start.elapsed());
    assert!(
        (0..COUNT).all(|i| read(d.join(format!("dest/src/{}/{i}.txt", i % 50))) == i.to_string())
    );
    let start = Instant::now();
    clean(OpRequest::Delete {
        paths: vec![d.join("dest"), d.join("src")],
        permanent: true,
    });
    println!("2 x {COUNT} files deleted in {:?}", start.elapsed());
    assert!(names(&d).is_empty());
}

/// Links to a folder with something precious in it, everywhere a deletion could stumble over them.
#[test]
fn deleting_never_follows_links() {
    if missing(LINKS) {
        return;
    }
    let (_t, d) = temp();
    let precious = write(&d.join("precious/sub/file.txt"), "precious");
    let target = d.join("precious");
    write(&d.join("dir/a/plain.txt"), "x");
    let junction = |at: &Path| {
        fs::create_dir_all(at.parent().unwrap()).unwrap();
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
    };
    for at in ["top", "dir/inside", "dir/a/b/deep"] {
        junction(&d.join(at));
    }
    set_attrs(&d.join("dir/a/b"), 0x11);
    let mut links = vec![d.join("top"), d.join("dir")];
    // Symbolic links need developer mode or administrator rights.
    if std::os::windows::fs::symlink_dir(&target, d.join("symlink")).is_ok() {
        std::os::windows::fs::symlink_dir(&target, d.join("dir/symlink")).unwrap();
        std::os::windows::fs::symlink_file(&precious, d.join("dir/file link")).unwrap();
        links.push(d.join("symlink"));
    } else {
        println!("symbolic links not tested: no right to create them");
    }
    let count = links.len();
    assert_eq!(
        clean(OpRequest::Delete {
            paths: links,
            permanent: true
        })
        .len(),
        count
    );
    assert_eq!(names(&d), ["precious"]);
    assert_eq!(read(&precious), "precious");

    // Neither does moving, on the same or to another volume, nor recycling.
    for (n, far) in [("m1", false), ("m2", true)] {
        junction(&d.join(n).join("in"));
        junction(&d.join(format!("{n} top")));
        fs::create_dir_all(d.join("dest")).unwrap();
        let sources = [d.join(n), d.join(format!("{n} top"))];
        let (out, _) = answered(request(true, &sources, &d.join("dest")), far, |_| {
            Resolution::Skip
        });
        assert!(out.errors.is_empty() && out.records.len() == 2, "{out:?}");
        assert_eq!(
            fs::read_link(d.join("dest").join(n).join("in")).unwrap(),
            target
        );
        assert_eq!(
            fs::read_link(d.join("dest").join(format!("{n} top"))).unwrap(),
            target
        );
        assert!(!sources[0].exists());
    }
    clean(OpRequest::Delete {
        paths: vec![d.join("dest")],
        permanent: true,
    });
    assert_eq!(names(&d), ["precious"]);
    assert_eq!(read(&precious), "precious");
}

#[test]
fn deletes_what_it_can() {
    let (_t, d) = temp();
    let locked = write(&d.join("dir/a/locked.txt"), "x");
    write(&d.join("dir/a/free.txt"), "x");
    write(&d.join("dir/b/free.txt"), "x");
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&locked)
        .unwrap();
    let out = run(OpRequest::Delete {
        paths: vec![d.join("dir"), d.join("gone")],
        permanent: true,
    });
    drop(lock);
    let paths: Vec<_> = out.errors.iter().map(|e| e.path.clone()).collect();
    assert_eq!(paths, [d.join("gone"), locked.clone()], "{out:?}");
    assert!(out.records.is_empty());
    assert_eq!(
        texts(&d).keys().collect::<Vec<_>>(),
        ["dir/", "dir/a/", "dir/a/locked.txt"]
    );
}

#[test]
fn vital_places_are_refused() {
    let windows = crate::util::windows_dir();
    let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let (_t, d) = temp();
    // Only the refusal itself is tried on real paths.
    let engine = Engine::new(shared(), 0, false);
    for path in [PathBuf::from("C:\\"), windows, profile] {
        assert!(engine.guard().refusal(&path).is_some(), "{path:?}");
    }
    let file = write(&d.join("f"), "f");
    assert_eq!(engine.guard().refusal(&file), None);
}

/// Items that need more rights: Windows' engine is given exactly those, in their place within the tree.
#[test]
#[ignore = "uses Windows' copy engine"]
fn leftovers_are_finished_by_windows() {
    allow_windows();
    let (_t, d) = temp();
    let nested = write(&d.join("dir/sub/nested.txt"), "nested");
    let top = write(&d.join("top.txt"), "top");
    let dest = d.join("dest");
    fs::create_dir_all(dest.join("dir/sub")).unwrap();
    let left = |source: &Path, folder: &Path, name: &str, selected| Leftover {
        source: source.into(),
        folder: literal(folder).unwrap(),
        name: name.into(),
        selected,
    };
    for how in [How::Copy, How::Move] {
        let engine = Engine::new(shared(), 0, false);
        let work = vec![
            left(&nested, &dest.join("dir/sub"), "nested.txt", false),
            left(&top, &dest, "renamed.txt", true),
        ];
        engine.by_shell(how, work, &dest, false);
        let out = engine.shared.take_outcome();
        assert!(out.errors.is_empty(), "{out:?}");
        assert!(out.records.len() == 1 && out.not_undoable, "{out:?}");
        assert_eq!(read(dest.join("dir/sub/nested.txt")), "nested");
        assert_eq!(read(dest.join("renamed.txt")), "top");
        assert_eq!(top.exists(), how == How::Copy);
        fs::remove_dir_all(&dest).unwrap();
        fs::create_dir_all(dest.join("dir/sub")).unwrap();
    }
    let engine = Engine::new(shared(), 0, false);
    engine.by_shell(
        How::Delete,
        vec![left(&dest, &dest, "", false)],
        &dest,
        false,
    );
    assert!(!dest.exists() && bin_items_of(&d).is_empty());
}

/// What the comparison with Explorer (an ignored test) has established, as fixed expectations.
#[test]
fn copies_have_the_right_details() {
    if missing(RIGHTS | SPARSE | LINKS | STREAMS | HARD_LINKS) {
        return;
    }
    let (_t, d) = temp();
    let source = d.join("source");
    fs::create_dir(&source).unwrap();
    build(&source);
    let started = SystemTime::now();
    let dest = d.join("dest");
    fs::create_dir(&dest).unwrap();
    assert!(tool(
        "icacls",
        &[dest.to_str().unwrap(), "/grant", "*S-1-5-11:(OI)(CI)(M)"]
    ));
    clean(copy(&[&source], &dest, false));
    let before = describe(&source, started);
    let after = describe(&dest, started);
    let inherited = |line: &str| {
        let acl = line.split(" acl ").nth(1).unwrap();
        acl.contains(";;;AU)")
            && !acl.contains(";;;WD)")
            && acl.matches('(').count() == acl.matches("ID;").count()
    };
    assert!(
        after.len() == before.len() + 1 && after.values().all(|l| inherited(l)),
        "{after:#?}"
    );
    let field = |line: &str, name: &str| {
        let rest = line.split(&format!("{name} ")).nth(1).unwrap_or_default();
        rest.split(' ').next().unwrap_or_default().to_owned()
    };
    for (name, old) in &before {
        let new = &after[&format!("source\\{name}")];
        assert_eq!(field(new, "created"), "new", "{name}");
        if old.contains(" hash ") {
            // Contents and streams follow the hash, one by one.
            assert_eq!(
                new.split(" hash ").nth(1),
                old.split(" hash ").nth(1),
                "{name}"
            );
            assert_eq!(field(new, "modified"), field(old, "modified"), "{name}");
        }
    }
    let attrs = |name: &str| field(&after[&format!("source\\{name}")], "attrs");
    for (name, expected) in [
        ("readonly.txt", "21"),
        ("hidden.txt", "22"),
        ("system.txt", "24"),
        ("temporary.tmp", "120"),
        ("custom", "11"),
        ("custom\\desktop.ini", "26"),
        ("hidden folder", "12"),
        // Properties of the old place, not of the file.
        ("compressed", "10"),
        ("compressed\\c.txt", "20"),
        ("sparse.bin", "20"),
        ("no archive.txt", "20"),
        ("not indexed.txt", "20"),
        // Like Explorer: an empty folder, nothing followed.
        ("links\\junction", "10"),
        ("links\\cycle", "10"),
    ] {
        assert_eq!(attrs(name), expected, "{name}");
    }
    rmdir_link(&source.join("links/cycle"));
}

#[test]
fn replacements_and_moves_have_the_right_details() {
    if missing(RIGHTS | STREAMS) {
        return;
    }
    let started = SystemTime::now();
    std::thread::sleep(Duration::from_millis(20));
    for (moving, old_style) in [(false, false), (true, false), (false, true), (true, true)] {
        let (_t, d) = temp();
        if old_style {
            old_style_rights(&d);
        }
        let (src, dst) = (d.join("src"), d.join("dst"));
        let old = write(&dst.join("f"), "old");
        assert!(tool(
            "icacls",
            &[dst.to_str().unwrap(), "/grant", "*S-1-5-11:(OI)(CI)(M)"]
        ));
        assert!(tool(
            "icacls",
            &[old.to_str().unwrap(), "/grant", "*S-1-1-0:(R)"]
        ));
        fs::write(format!("{}:old", old.display()), "stream").unwrap();
        set_times(&old, 500_000);
        set_attrs(&old, 0x23);
        let new = write(&src.join("f"), "new");
        fs::write(format!("{}:new", new.display()), "stream").unwrap();
        write(&src.join("dir/inside"), "inside");
        let (out, _) = answered(
            request(moving, &[new, src.join("dir")], &dst),
            false,
            |_| Resolution::Replace,
        );
        assert!(out.errors.is_empty(), "{out:?}");
        let after = describe(&dst, started);
        let line = &after["f"];
        assert!(
            line.starts_with("attrs 20 ") && line.contains(":new:$DATA") && !line.contains(":old"),
            "{line}"
        );
        // A copy takes the place of the old file with its rights and creation time; a moved file is the file it was.
        assert_eq!(line.contains("created new"), moving, "{line}");
        assert_eq!(line.contains(";;;WD)"), !moving, "{line}");
        assert!(after.values().all(|l| l.contains(";;;AU)")), "{after:#?}");
    }
}

#[test]
fn names_of_copies() {
    let (_t, d) = temp();
    let files = [
        "a.txt",
        "a.tar.gz",
        ".gitignore",
        "noext",
        "b (2).txt",
        "x (1) (5).txt",
        "trail..txt",
    ];
    for n in files {
        write(&d.join(n), n);
    }
    fs::create_dir(d.join("v1.2")).unwrap();
    let sources: Vec<_> = files.iter().chain(&["v1.2"]).map(|n| d.join(n)).collect();
    let made = || {
        let records = clean(request(false, &sources, &d));
        let name = |r: &OpRecord| match r {
            OpRecord::Copied {
                to,
                replaced: false,
                ..
            } => to.file_name().unwrap().to_str().unwrap().to_owned(),
            _ => panic!("{r:?}"),
        };
        records.iter().map(name).collect::<Vec<_>>()
    };
    let (first, second) = (made(), made());
    let suffix = first[3].strip_prefix("noext").unwrap().to_owned();
    // In the language of Windows, e.g. " - Copy".
    let expected = |names: [&str; 8]| names.map(|n| n.replace(" - Copy", &suffix)).to_vec();
    assert_eq!(
        first,
        expected([
            "a - Copy.txt",
            "a.tar - Copy.gz",
            " - Copy.gitignore",
            "noext - Copy",
            "b (2) - Copy.txt",
            "x (1) (5) - Copy.txt",
            "trail. - Copy.txt",
            "v1.2 - Copy"
        ])
    );
    assert_eq!(
        second,
        expected([
            "a - Copy (2).txt",
            "a.tar - Copy (2).gz",
            " - Copy (2).gitignore",
            "noext - Copy (2)",
            "b (3) - Copy.txt",
            "x (2) (5) - Copy.txt",
            "trail. - Copy (2).txt",
            "v1.2 - Copy (2)"
        ])
    );
}
