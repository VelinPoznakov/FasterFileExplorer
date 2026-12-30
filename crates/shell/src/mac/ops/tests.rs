//! What everyday requests do. Everything happens in temporary folders. Nothing here asks for a real place of the system or
//! of the user to be changed, and nothing goes to the Trash of the person whose Mac this is: see `volume_tests`.
use super::*;
use fx_core::ops::{Conflict, Resolution};
use std::fs;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt, symlink};
use std::time::{Duration, Instant};

pub const PATIENCE: Duration = Duration::from_secs(120);

/// A folder by its path without links, as `/var` is one.
pub fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap();
    (dir, path)
}

pub fn quiet() -> Wake {
    Arc::new(|| {})
}

/// Runs a request to its end.
pub fn answered(
    request: OpRequest,
    knobs: Knobs,
    mut answer: impl FnMut(&Conflict) -> Resolution,
) -> OpOutcome {
    let what = format!("{request:?}");
    let handle = start_with(request, quiet(), knobs);
    let start = Instant::now();
    loop {
        if let Ok(outcome) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
            return outcome;
        }
        if let Some(conflicts) = handle.control.question() {
            handle
                .control
                .answer(conflicts.iter().map(&mut answer).collect());
        }
        assert!(start.elapsed() < PATIENCE, "hangs: {what}");
    }
}

pub fn run_with(request: OpRequest, knobs: Knobs) -> OpOutcome {
    answered(request, knobs, |c| panic!("asked about {c:?}"))
}

pub fn run(request: OpRequest) -> OpOutcome {
    run_with(request, Knobs::default())
}

/// Must succeed without a question.
pub fn fine(request: OpRequest) -> Vec<OpRecord> {
    let outcome = run(request);
    assert!(
        outcome.errors.is_empty() && !outcome.aborted && !outcome.not_undoable,
        "{outcome:?}"
    );
    outcome.records
}

pub fn copy(sources: &[&Path], dest: &Path) -> OpRequest {
    OpRequest::Copy {
        sources: sources.iter().map(|p| p.to_path_buf()).collect(),
        dest_dir: dest.into(),
        keep_both: false,
    }
}

pub fn moving(sources: &[&Path], dest: &Path) -> OpRequest {
    OpRequest::Move {
        sources: sources.iter().map(|p| p.to_path_buf()).collect(),
        dest_dir: dest.into(),
        keep_both: false,
    }
}

pub fn delete(paths: &[&Path]) -> OpRequest {
    OpRequest::Delete {
        paths: paths.iter().map(|p| p.to_path_buf()).collect(),
        permanent: true,
    }
}

pub fn renaming(from: &Path, name: &str) -> OpRequest {
    OpRequest::Rename {
        renames: vec![(from.into(), name.into())],
    }
}

/// Every way in which an item can get to its destination.
pub fn all_ways() -> [Knobs; 4] {
    let way = |other_volume, no_clones, simple_renames| Knobs {
        other_volume,
        no_clones,
        simple_renames,
        ..Knobs::default()
    };
    [
        way(false, false, false),
        way(false, true, false),
        way(true, true, false),
        way(true, true, true),
    ]
}

/// To another volume, as far as the engine knows.
pub fn far() -> Knobs {
    let [_, _, far, _] = all_ways();
    far
}

pub fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

pub fn text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

pub fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn item(path: &Path) -> fs::File {
    let dir = Dir::open(path.parent().unwrap()).unwrap();
    dir.item(path.file_name().unwrap()).unwrap()
}

pub fn set_attribute(path: &Path, name: &str, value: &[u8]) {
    let name = std::ffi::CString::new(name).unwrap();
    disk::set_attribute(&item(path), &name, value).unwrap();
}

pub fn attribute(path: &Path, name: &str) -> Option<Vec<u8>> {
    let name = std::ffi::CString::new(name).unwrap();
    disk::attribute(&item(path), &name).unwrap()
}

pub fn facts(path: &Path) -> Facts {
    let dir = Dir::open(path.parent().unwrap()).unwrap();
    dir.stat(path.file_name().unwrap()).unwrap()
}

pub fn lock(path: &Path, on: bool) {
    let flags = facts(path).flags;
    let flags = if on {
        flags | libc::UF_IMMUTABLE
    } else {
        flags & !libc::UF_IMMUTABLE
    };
    disk::set_flags(&item(path), flags).unwrap();
}

/// Sets the times back, so that a copy with the time of its making is noticed.
pub fn age(path: &Path) {
    let mut facts = facts(path);
    facts.modified.seconds -= 86_400;
    facts.modified.nanoseconds = 123_456_789;
    facts.created.seconds -= 200_000;
    disk::set_times(&item(path), &facts).unwrap();
}

pub fn pipe(path: &Path) {
    let status = std::process::Command::new("/usr/bin/mkfifo")
        .arg(path)
        .status();
    assert!(status.unwrap().success());
}

/// Everything that a copy has to have in common with its original.
fn assert_alike(a: &Path, b: &Path, what: &str) {
    let of = |f: &Facts| {
        let hidden = f.flags & libc::UF_HIDDEN;
        (f.kind, f.size, f.mode, f.modified, f.created, hidden)
    };
    assert_eq!(of(&facts(a)), of(&facts(b)), "{what}: {b:?}");
    let (a, b) = (item(a), item(b));
    for name in disk::attribute_names(&a).unwrap() {
        let value = |f| disk::attribute(f, &name).unwrap();
        // Given by the system to what a program has made.
        if name.as_c_str() != c"com.apple.provenance" {
            assert!(value(&a) == value(&b), "{what}: {name:?}");
        }
    }
}

#[test]
fn a_file_with_everything_that_belongs_to_it() {
    for knobs in all_ways() {
        for is_move in [false, true] {
            let (_t, d) = temp();
            let what = format!("move {is_move} {} {}", knobs.other_volume, knobs.no_clones);
            let (file, twin, dest) = (d.join("a.bin"), d.join("twin"), d.join("dest"));
            fs::create_dir(&dest).unwrap();
            let data: Vec<u8> = (0..3_000_001u32).map(|n| (n % 251) as u8).collect();
            for path in [&file, &twin] {
                fs::write(path, &data).unwrap();
                set_attribute(path, "org.example.note", b"note");
                set_attribute(path, "org.example.empty", b"");
                set_attribute(path, "com.apple.quarantine", b"0081;5f000000;Test;");
                set_attribute(path, "com.apple.ResourceFork", &data[..2_500_000]);
                fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
                disk::set_flags(&item(path), libc::UF_HIDDEN).unwrap();
            }
            age(&file);
            disk::set_times(&item(&twin), &facts(&file)).unwrap();
            let request = if is_move { moving } else { copy };
            let outcome = run_with(request(&[&file], &dest), knobs.clone());
            let new = dest.join("a.bin");
            assert!(outcome.errors.is_empty(), "{what}: {outcome:?}");
            assert_eq!(file.exists(), !is_move, "{what}");
            assert!(fs::read(&new).unwrap() == data, "{what}");
            assert_alike(&twin, &new, &what);
            assert_eq!(names(&dest), ["a.bin"], "{what}");
            let (from, to, replaced) = (file.clone(), new.clone(), false);
            let expected = if is_move {
                OpRecord::Moved { from, to, replaced }
            } else {
                OpRecord::Copied { from, to, replaced }
            };
            assert_eq!(outcome.records, [expected], "{what}");
            // A copy is independent of its original.
            if !is_move {
                fs::write(&new, "changed").unwrap();
                assert!(fs::read(&file).unwrap() == data, "{what}");
            }
        }
    }
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

const AGED: [&str; 5] = ["a.txt", "sub/deep/b.txt", "sub/deep", "sub", "nothing"];

/// Links, empty folders, a program, one folder that nobody may write to.
fn tree(d: &Path) -> PathBuf {
    let root = d.join("tree");
    write(&root.join("a.txt"), "a");
    write(&root.join("empty.txt"), "");
    write(&root.join("sub/deep/b.txt"), "b");
    write(&root.join("Some.app/Contents/MacOS/some"), "program");
    write(&root.join("closed/c.txt"), "c");
    write(&d.join("outside/precious.txt"), "precious");
    fs::create_dir(root.join("nothing")).unwrap();
    symlink("a.txt", root.join("to file")).unwrap();
    symlink("../outside", root.join("to folder")).unwrap();
    symlink("nowhere", root.join("to nothing")).unwrap();
    fs::hard_link(root.join("a.txt"), root.join("sub/also a.txt")).unwrap();
    set_mode(&root.join("Some.app/Contents/MacOS/some"), 0o755);
    set_attribute(&root.join("sub"), "org.example.folder", b"yes");
    AGED.iter().for_each(|name| age(&root.join(name)));
    set_mode(&root.join("closed"), 0o555);
    root
}

/// Names, kinds and contents of everything below a folder.
pub fn list(root: &Path) -> Vec<String> {
    let mut all = Vec::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for name in names(&folder) {
            let path = folder.join(&name);
            let kind = fs::symlink_metadata(&path).unwrap().file_type();
            let content = if kind.is_symlink() {
                format!("-> {:?}", fs::read_link(&path).unwrap())
            } else if kind.is_dir() {
                folders.push(path.clone());
                "/".into()
            } else if kind.is_file() {
                String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned()
            } else {
                "special".into()
            };
            let name = path.strip_prefix(root).unwrap().display().to_string();
            all.push(format!("{name}: {content}"));
        }
    }
    all.sort();
    all
}

#[test]
fn a_tree() {
    for knobs in all_ways() {
        let (_t, d) = temp();
        let root = tree(&d);
        let dest = d.join("dest");
        fs::create_dir(&dest).unwrap();
        let before = list(&root);
        let outcome = run_with(copy(&[&root], &dest), knobs.clone());
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        let new = dest.join("tree");
        assert_eq!(list(&root), before);
        assert_eq!(list(&new), before);
        assert_eq!(names(&dest), ["tree"]);
        for name in AGED {
            let (old, new) = (facts(&root.join(name)), facts(&new.join(name)));
            assert_eq!(old.modified, new.modified, "{name}");
        }
        assert_eq!(facts(&new.join("closed")).mode, 0o555);
        assert_eq!(facts(&new.join("Some.app/Contents/MacOS/some")).mode, 0o755);
        let kept = attribute(&new.join("sub"), "org.example.folder");
        assert_eq!(kept.unwrap(), b"yes");

        // Moving it. What may not be written to can be copied, but not be emptied, so it is opened up first.
        set_mode(&new.join("closed"), 0o755);
        let elsewhere = d.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let outcome = run_with(moving(&[&new], &elsewhere), knobs.clone());
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(list(&elsewhere.join("tree")), before);
        assert!(names(&dest).is_empty());
        let whole = |r: &OpRecord| {
            matches!(
                r,
                OpRecord::Moved {
                    replaced: false,
                    ..
                }
            )
        };
        assert!(outcome.records.iter().all(whole) && outcome.records.len() == 1);
        // And back.
        let undo = fx_core::undo::invert(&outcome).unwrap();
        let outcome = run_with(undo, knobs);
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(list(&new), before);

        // Deleting it, without what the links lead to. Items inside of it that are selected as well change nothing.
        set_mode(&root.join("closed"), 0o755);
        let outcome = run(delete(&[&root, &root.join("sub"), &root]));
        let expected = OpRecord::DeletedForever { path: root.clone() };
        assert_eq!(outcome.records, [expected], "{outcome:?}");
        assert!(outcome.errors.is_empty() && !root.exists());
        assert_eq!(text(&d.join("outside/precious.txt")), "precious");
    }
}

#[test]
fn a_folder_that_cannot_be_emptied_stays() {
    let (_t, d) = temp();
    let root = d.join("tree");
    write(&root.join("closed/c.txt"), "c");
    write(&root.join("a.txt"), "a");
    fs::create_dir(d.join("dest")).unwrap();
    set_mode(&root.join("closed"), 0o555);
    let outcome = run_with(moving(&[&root], &d.join("dest")), far());
    assert_eq!(list(&d.join("dest/tree")).len(), 3);
    assert_eq!(list(&root), ["closed/c.txt: c", "closed: /"]);
    assert!(!outcome.errors.is_empty());
    // It cannot be moved back as a whole.
    let partly = matches!(
        &outcome.records[..],
        [OpRecord::Moved { replaced: true, .. }]
    );
    assert!(partly, "{outcome:?}");
    let outcome = run(delete(&[&root]));
    assert_eq!(list(&root).len(), 2);
    assert!(outcome.records.is_empty() && !outcome.errors.is_empty());
    // So that the temporary folder can be removed.
    set_mode(&root.join("closed"), 0o755);
    set_mode(&d.join("dest/tree/closed"), 0o755);
}

#[test]
fn questions_and_answers() {
    for knobs in all_ways() {
        for is_move in [false, true] {
            let (_t, d) = temp();
            let (src, dst) = (d.join("src"), d.join("dst"));
            for name in ["replace.txt", "skip.txt", "both.txt", "new.txt"] {
                write(&src.join(name), "new");
                write(&src.join("folder").join(name), "new inside");
            }
            for name in ["replace.txt", "skip.txt", "both.txt", "both (2).txt"] {
                write(&dst.join(name), "old");
                write(&dst.join("folder").join(name), "old inside");
            }
            write(&dst.join("folder/other.txt"), "other");
            // A folder where a file is, and the other way round.
            write(&src.join("x/a.txt"), "new");
            write(&dst.join("x"), "old");
            write(&src.join("y"), "new");
            write(&dst.join("y/a.txt"), "old");

            let sources: Vec<PathBuf> = names(&src).iter().map(|n| src.join(n)).collect();
            let sources: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
            let request = if is_move { moving } else { copy };
            let mut asked = 0;
            let outcome = answered(request(&sources, &dst), knobs.clone(), |c| {
                asked += 1;
                assert_eq!(c.can_replace(), !c.source.is_dir && !c.target.is_dir);
                assert!(c.target.path.starts_with(&dst) && c.source.path.starts_with(&src));
                match c.target.path.file_name().unwrap().to_str().unwrap() {
                    "replace.txt" => Resolution::Replace,
                    "both.txt" | "x" | "y" => Resolution::KeepBoth,
                    _ => Resolution::Skip,
                }
            });
            assert!(outcome.errors.is_empty(), "{outcome:?}");
            assert_eq!(asked, 8);
            for (folder, inside) in [("", ""), ("folder", " inside")] {
                let at = |name: &str| text(&dst.join(folder).join(name));
                assert_eq!(at("replace.txt"), format!("new{inside}"));
                assert_eq!(at("skip.txt"), format!("old{inside}"));
                assert_eq!(at("both.txt"), format!("old{inside}"));
                assert_eq!(at("both (2).txt"), format!("old{inside}"));
                assert_eq!(at("both (3).txt"), format!("new{inside}"));
                assert_eq!(at("new.txt"), format!("new{inside}"));
                if is_move {
                    let mut left = names(&src.join(folder));
                    left.retain(|n| n != "folder");
                    assert_eq!(left, ["skip.txt"]);
                }
            }
            assert_eq!(text(&dst.join("folder/other.txt")), "other");
            assert_eq!(text(&dst.join("x (2)/a.txt")), "new");
            assert_eq!(text(&dst.join("y (2)")), "new");
            assert_eq!(text(&dst.join("x")), "old");
            let replaced = |name: &str| {
                outcome.records.iter().any(|r| match r {
                    OpRecord::Copied { to, replaced, .. }
                    | OpRecord::Moved { to, replaced, .. } => *to == dst.join(name) && *replaced,
                    _ => false,
                })
            };
            assert!(replaced("replace.txt") && replaced("folder"));
            assert!(!replaced("both (3).txt") && !replaced("new.txt"));
            assert_eq!(outcome.records.len(), 6, "{outcome:?}");
            assert!(!list(&dst).iter().any(|l| l.contains('~')));
        }
    }
}

#[test]
fn programs_are_never_mixed() {
    for knobs in all_ways() {
        let (_t, d) = temp();
        write(&d.join("src/Some.app/Contents/new"), "new");
        write(&d.join("dst/Some.app/Contents/old"), "old");
        let request = moving(&[&d.join("src/Some.app")], &d.join("dst"));
        let outcome = answered(request.clone(), knobs.clone(), |c| {
            assert!(!c.can_replace());
            Resolution::Skip
        });
        assert_eq!(outcome, OpOutcome::default());
        let outcome = answered(request, knobs, |_| Resolution::KeepBoth);
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(names(&d.join("dst")), ["Some (2).app", "Some.app"]);
        assert_eq!(names(&d.join("dst/Some.app/Contents")), ["old"]);
    }
}

#[test]
fn copies_next_to_the_original() {
    let (_t, d) = temp();
    write(&d.join("a.txt"), "a");
    write(&d.join("dir/b"), "b");
    for _ in 0..2 {
        fine(copy(&[&d.join("a.txt"), &d.join("dir")], &d));
    }
    let expected = [
        "a copy 2.txt",
        "a copy.txt",
        "a.txt",
        "dir",
        "dir copy",
        "dir copy 2",
    ];
    assert_eq!(names(&d), expected);
    assert_eq!(text(&d.join("dir copy 2/b")), "b");
    // The same item twice, and elsewhere with new names wanted.
    let dest = d.join("dest");
    write(&dest.join("a.txt"), "other");
    let sources = vec![d.join("a.txt"), d.join("a.txt")];
    let copied = fine(OpRequest::Copy {
        sources: sources.clone(),
        dest_dir: dest.clone(),
        keep_both: true,
    });
    let moved = fine(OpRequest::Move {
        sources,
        dest_dir: dest.clone(),
        keep_both: true,
    });
    assert_eq!((copied.len(), moved.len()), (1, 1));
    assert_eq!(names(&dest), ["a (2).txt", "a copy.txt", "a.txt"]);
    assert_eq!(text(&dest.join("a.txt")), "other");
}

#[test]
fn items_of_the_same_name_from_different_folders() {
    for knobs in all_ways() {
        let (_t, d) = temp();
        write(&d.join("one/A.txt"), "one");
        write(&d.join("two/a.txt"), "two");
        write(&d.join("one/dir/1"), "1");
        write(&d.join("two/dir/2"), "2");
        fs::create_dir(d.join("dst")).unwrap();
        let sources = ["one/A.txt", "one/dir", "two/a.txt", "two/dir"].map(|n| d.join(n));
        let sources: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
        let request = moving(&sources, &d.join("dst"));
        let outcome = answered(request, knobs, |_| Resolution::KeepBoth);
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert_eq!(names(&d.join("dst")), ["A.txt", "a (2).txt", "dir"]);
        assert_eq!(names(&d.join("dst/dir")), ["1", "2"]);
    }
}

/// The only error of a request that has done nothing.
fn error_with(request: OpRequest, knobs: Knobs) -> String {
    let outcome = run_with(request, knobs);
    assert!(
        outcome.records.is_empty() && outcome.errors.len() == 1,
        "{outcome:?}"
    );
    outcome.errors[0].message.clone()
}

fn error(request: OpRequest) -> String {
    error_with(request, Knobs::default())
}

#[test]
fn new_names() {
    let (_t, d) = temp();
    write(&d.join("a.txt"), "a");
    write(&d.join("b.txt"), "b");
    assert_eq!(error(renaming(&d.join("a.txt"), "b.txt")), disk::EXISTS);
    assert_eq!(error(renaming(&d.join("a.txt"), "B.TXT")), disk::EXISTS);
    assert_eq!(error(renaming(&d.join("none"), "c")), NOT_FOUND);
    assert!(!error(renaming(&d.join("a.txt"), "x/y")).is_empty());
    assert_eq!(text(&d.join("a.txt")), "a");
    assert_eq!(text(&d.join("b.txt")), "b");

    // Nothing but the case, or the way a letter is stored.
    let records = fine(renaming(&d.join("a.txt"), "A.txt"));
    let (from, to) = (d.join("a.txt"), d.join("A.txt"));
    assert_eq!(records, [OpRecord::Renamed { from, to }]);
    assert_eq!(names(&d), ["A.txt", "b.txt"]);
    write(&d.join("\u{e9}"), "e");
    fine(renaming(&d.join("\u{e9}"), "e\u{301}"));
    assert_eq!(text(&d.join("e\u{301}")), "e");
    // Two names of one file are two items.
    fs::hard_link(d.join("b.txt"), d.join("c.txt")).unwrap();
    assert_eq!(error(renaming(&d.join("b.txt"), "c.txt")), disk::EXISTS);
    fine(renaming(&d.join("b.txt"), "B.txt"));
    assert_eq!(names(&d)[..3], ["A.txt", "B.txt", "c.txt"]);
}

#[test]
fn names_going_round() {
    let (_t, d) = temp();
    write(&d.join("a"), "a");
    write(&d.join("b"), "b");
    let steps = |last: &str| OpRequest::Rename {
        renames: vec![
            (d.join("a"), "~1".into()),
            (d.join("b"), "a".into()),
            (d.join("~1"), last.into()),
        ],
    };
    let both = || (text(&d.join("a")), text(&d.join("b")));
    let outcome = run(steps("b"));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(both(), ("b".into(), "a".into()));
    let undo = fx_core::undo::invert(&outcome).unwrap();
    assert!(run(undo).errors.is_empty());
    assert_eq!(both(), ("a".into(), "b".into()));
    // The last step fails: nothing keeps its intermediate name.
    write(&d.join("c"), "c");
    let outcome = run(steps("c"));
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert_eq!(names(&d), ["a", "a (2)", "c"]);
    assert_eq!(text(&d.join("a (2)")), "a");
}

#[test]
fn new_items() {
    let (_t, d) = temp();
    for (is_dir, name) in [
        (true, "New"),
        (true, "New"),
        (false, "a.txt"),
        (false, "a.txt"),
    ] {
        let (parent, name) = (d.clone(), name.to_owned());
        let records = fine(if is_dir {
            OpRequest::CreateFolder { parent, name }
        } else {
            OpRequest::CreateFile { parent, name }
        });
        assert!(matches!(&records[..], [OpRecord::Created { path }] if path.exists()));
    }
    assert_eq!(names(&d), ["New", "New (2)", "a (2).txt", "a.txt"]);
    let missing = OpRequest::CreateFile {
        parent: d.join("none"),
        name: "x".into(),
    };
    assert_eq!(error(missing), "The folder could not be found.");

    let at = d.join("New (2)");
    let shortcuts = OpRequest::CreateShortcuts {
        targets: vec![d.join("a.txt"), d.join("New"), d.join("a.txt")],
        dest_dir: at.clone(),
    };
    assert_eq!(fine(shortcuts).len(), 3);
    let expected = ["New - Shortcut", "a - Shortcut (2).txt", "a - Shortcut.txt"];
    assert_eq!(names(&at), expected);
    let leads_to = fs::read_link(at.join("a - Shortcut.txt")).unwrap();
    assert_eq!(leads_to, d.join("a.txt"));
}

#[test]
fn what_cannot_be_done() {
    let (_t, d) = temp();
    write(&d.join("dir/sub/a.txt"), "a");
    symlink(d.join("dir/sub"), d.join("link")).unwrap();
    let before = list(&d);
    let dir = d.join("dir");
    for into in [dir.clone(), dir.join("sub"), d.join("link")] {
        assert_eq!(error(copy(&[&dir], &into)), INTO_ITSELF);
        assert_eq!(error(moving(&[&dir], &into)), INTO_ITSELF);
    }
    let exact = OpRequest::MoveExact {
        pairs: vec![(dir.clone(), dir.join("new/dir"))],
    };
    assert_eq!(error(exact), INTO_ITSELF);
    assert!(error(moving(&[&dir], &d)).contains("already in this folder"));
    assert!(error(copy(&[&dir], &d.join("none"))).contains("destination folder"));
    assert_eq!(error(copy(&[&d.join("none")], &dir)), NOT_FOUND);
    assert!(error(OpRequest::EmptyRecycleBin).contains("Finder"));
    let zip = OpRequest::Compress {
        sources: vec![dir.clone()],
        zip: d.join("a.zip"),
    };
    assert!(error(zip).contains("Archives"));
    assert_eq!(list(&d), before);
    // A link may go into the folder that it leads to.
    fine(moving(&[&d.join("link")], &dir.join("sub")));
}

/// With a folder of our own in the role of one that the system needs.
#[test]
fn needed_folders_stay() {
    let (_t, d) = temp();
    let vital = d.join("around/vital");
    write(&vital.join("a.txt"), "a");
    fs::create_dir(d.join("dest")).unwrap();
    symlink(&vital, d.join("link")).unwrap();
    let before = list(&d);
    let knobs = Knobs {
        vital: Some(vital.clone()),
        ..Knobs::default()
    };
    for path in [vital.clone(), d.join("around"), d.join("link/../../around")] {
        for request in [
            delete(&[&path]),
            OpRequest::Delete {
                paths: vec![path.clone()],
                permanent: false,
            },
            moving(&[&path], &d.join("dest")),
            renaming(&path, "x"),
        ] {
            let error = error_with(request, knobs.clone());
            assert!(error.contains("macOS needs"), "{path:?}: {error}");
        }
    }
    assert_eq!(list(&d), before);
    // What is in there, and links to it, are nobody's but the user's.
    let outcome = run_with(delete(&[&d.join("link"), &vital.join("a.txt")]), knobs);
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert!(names(&vital).is_empty() && !names(&d).contains(&"link".to_owned()));
}

#[test]
fn pipes_and_sockets() {
    let (_t, d) = temp();
    write(&d.join("dir/a.txt"), "a");
    pipe(&d.join("dir/pipe"));
    let _socket = std::os::unix::net::UnixListener::bind(d.join("dir/s")).unwrap();
    fs::create_dir(d.join("dest")).unwrap();
    let outcome = run(copy(&[&d.join("dir")], &d.join("dest")));
    assert_eq!(outcome.errors.len(), 2, "{outcome:?}");
    assert_eq!(names(&d.join("dest/dir")), ["a.txt"]);
    error(copy(&[&d.join("dir/pipe")], &d.join("dest")));
    // To another volume, a folder goes completely or not at all.
    fs::create_dir(d.join("far")).unwrap();
    let outcome = run_with(moving(&[&d.join("dir")], &d.join("far")), far());
    assert!(outcome.records.is_empty() && outcome.errors.len() == 3);
    assert!(names(&d.join("far")).is_empty());
    assert_eq!(names(&d.join("dir")), ["a.txt", "pipe", "s"]);
    fine(moving(&[&d.join("dir")], &d.join("far")));
    assert_eq!(names(&d.join("far/dir")).len(), 3);
    fine(delete(&[&d.join("far/dir")]));
}

#[test]
fn locked_items() {
    let (_t, d) = temp();
    let (file, old) = (d.join("dir/a.txt"), d.join("dest/b.txt"));
    write(&file, "a");
    write(&old, "old");
    write(&d.join("b.txt"), "new");
    lock(&file, true);
    lock(&old, true);
    let refused = |outcome: &OpOutcome| {
        let told = outcome.errors.iter().any(|e| e.message == LOCKED);
        assert!(told && outcome.records.is_empty(), "{outcome:?}");
    };
    for knobs in all_ways() {
        refused(&run_with(moving(&[&file], &d.join("dest")), knobs.clone()));
        let request = copy(&[&d.join("b.txt")], &d.join("dest"));
        refused(&answered(request, knobs, |_| Resolution::Replace));
    }
    refused(&run_with(moving(&[&d.join("dir")], &d.join("dest")), far()));
    refused(&run(delete(&[&d.join("dir")])));
    assert_eq!((text(&file), text(&old)), ("a".into(), "old".into()));
    assert_eq!(names(&d.join("dest")), ["b.txt"]);
    // The copy of a locked file is not locked.
    fine(copy(&[&file], &d.join("dest")));
    fs::write(d.join("dest/a.txt"), "free").unwrap();
    // So that the temporary folder can be removed.
    lock(&file, false);
    lock(&old, false);
}

#[test]
fn empty_parts_take_no_space() {
    let (_t, d) = temp();
    let file = d.join("sparse");
    let f = fs::File::create(&file).unwrap();
    f.set_len(200 << 20).unwrap();
    f.write_all_at(b"middle", 100 << 20).unwrap();
    f.sync_all().unwrap();
    drop(f);
    fs::create_dir(d.join("dest")).unwrap();
    let [_, by_byte, ..] = all_ways();
    for (knobs, request) in [
        (by_byte, copy(&[&file], &d.join("dest"))),
        (far(), moving(&[&d.join("dest/sparse")], &d)),
    ] {
        let outcome = answered(request, knobs, |_| Resolution::Replace);
        assert!(outcome.errors.is_empty(), "{outcome:?}");
    }
    let info = fs::metadata(&file).unwrap();
    assert_eq!(info.len(), 200 << 20);
    assert!(info.blocks() * 512 < 20 << 20, "{}", info.blocks());
    let data = fs::read(&file).unwrap();
    assert_eq!(&data[100 << 20..][..6], b"middle");
    assert_eq!(data.iter().filter(|&&b| b != 0).count(), 6);
}

#[test]
fn notes_of_the_finder_are_nobodys_question() {
    for knobs in all_ways() {
        let (_t, d) = temp();
        for side in ["src", "dst"] {
            write(&d.join(side).join("dir").join(side), "x");
            let notes = format!("\0\0\0\u{1}Bud1{side}");
            write(&d.join(side).join("dir/.DS_Store"), &notes);
        }
        let outcome = run_with(moving(&[&d.join("src/dir")], &d.join("dst")), knobs);
        assert!(outcome.errors.is_empty(), "{outcome:?}");
        assert!(names(&d.join("src")).is_empty());
        assert!(text(&d.join("dst/dir/.DS_Store")).ends_with("dst"));
        assert_eq!(names(&d.join("dst/dir")), [".DS_Store", "dst", "src"]);
    }
}

#[test]
fn a_restored_item_gets_its_folder_back() {
    let (_t, d) = temp();
    write(&d.join("bin/x.txt"), "x");
    write(&d.join("bin/y.txt"), "y");
    write(&d.join("y.txt"), "other");
    let items = vec![
        (d.join("bin/x.txt"), d.join("gone/deep/x.txt")),
        (d.join("bin/y.txt"), d.join("y.txt")),
    ];
    assert_eq!(fine(OpRequest::Restore { items }).len(), 2);
    assert_eq!(text(&d.join("gone/deep/x.txt")), "x");
    assert_eq!(text(&d.join("y (2).txt")), "y");
    assert_eq!(text(&d.join("y.txt")), "other");
}

#[test]
fn a_batch_ends_when_it_is_cancelled() {
    let (_t, d) = temp();
    let create = |name: &str| OpRequest::CreateFolder {
        parent: d.clone(),
        name: name.into(),
    };
    assert_eq!(
        fine(OpRequest::Batch(vec![create("a"), create("b")])).len(),
        2
    );
    write(&d.join("a/x"), "x");
    let slow = Knobs {
        hook: Some(Arc::new(|_, _| {
            std::thread::sleep(Duration::from_millis(200));
            None
        })),
        ..Knobs::default()
    };
    let steps = vec![copy(&[&d.join("a/x")], &d.join("b")), create("c")];
    let handle = start_with(OpRequest::Batch(steps), quiet(), slow);
    handle.control.cancel();
    let outcome = handle.outcome.recv_timeout(PATIENCE).unwrap();
    assert!(outcome.aborted && outcome.records.is_empty(), "{outcome:?}");
    assert_eq!(names(&d), ["a", "b"]);
}

#[test]
fn progress_pause_and_cancel() {
    const SIZE: usize = 64 << 20;
    let (_t, d) = temp();
    fs::write(d.join("big"), vec![7u8; SIZE]).unwrap();
    write(&d.join("dir/small"), "x");
    fs::hard_link(d.join("big"), d.join("dir/big")).unwrap();
    fs::create_dir(d.join("dest")).unwrap();
    for request in [
        copy(&[&d.join("big")], &d.join("dest")),
        moving(&[&d.join("dir")], &d.join("dest")),
    ] {
        let slow = Knobs {
            hook: Some(Arc::new(|moment, _| {
                if moment == Moment::Reading {
                    std::thread::sleep(Duration::from_millis(3));
                }
                None
            })),
            ..far()
        };
        let handle = start_with(request, quiet(), slow);
        let done = || handle.progress.lock().done;
        let start = Instant::now();
        while done() < 5 << 20 {
            assert!(start.elapsed() < PATIENCE);
            std::thread::sleep(Duration::from_millis(1));
        }
        let progress = handle.progress.lock().clone();
        assert!(progress.in_bytes && progress.total >= SIZE as u64);
        assert_eq!(progress.current, "big");
        handle.control.set_paused(true);
        std::thread::sleep(Duration::from_millis(300));
        let paused_at = done();
        let there = names(&d.join("dest"));
        assert!(there.iter().all(|n| n.starts_with('~')), "{there:?}");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(done(), paused_at);
        handle.control.cancel();
        let outcome = handle.outcome.recv_timeout(PATIENCE).unwrap();
        assert!(outcome.aborted && outcome.errors.is_empty(), "{outcome:?}");
        assert!(outcome.records.is_empty() && !outcome.not_undoable);
        assert!(names(&d.join("dest")).is_empty());
        assert_eq!(fs::metadata(d.join("big")).unwrap().len(), SIZE as u64);
        assert_eq!(names(&d.join("dir")), ["big", "small"]);
    }
}
