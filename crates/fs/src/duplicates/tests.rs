use super::*;
use std::fs;
use std::time::{Duration, SystemTime};

const ALL: Options = Options {
    min_size: 0,
    hidden: false,
    skip: Vec::new(),
    one_by_one: false,
};

fn find_with(root: &Path, options: &Options) -> Found {
    let progress = Progress::default();
    let found = find(root, options, &CancelToken::new(), &progress).unwrap();
    assert_eq!(progress.done.load(Relaxed), progress.total.load(Relaxed));
    assert_eq!(progress.groups.load(Relaxed), found.groups.len() as u64);
    let spare: u64 = found.groups.iter().map(Group::spare).sum();
    assert_eq!(progress.spare.load(Relaxed), spare);
    for group in &found.groups {
        let content = fs::read(&group.files[0].path).unwrap();
        assert_eq!(content.len() as u64, group.size);
        assert!(group.files.len() > 1);
        for file in &group.files[1..] {
            assert!(fs::read(&file.path).unwrap() == content, "{file:?}");
        }
    }
    found
}

/// Names below `root`, with `/`.
fn names(root: &Path, found: &Found) -> Vec<Vec<String>> {
    let name = |p: &Path| {
        let below = p.strip_prefix(root).unwrap().to_str().unwrap();
        below.replace('\\', "/")
    };
    let group = |g: &Group| g.files.iter().map(|f| name(&f.path)).collect();
    found.groups.iter().map(group).collect()
}

fn put(root: &Path, name: &str, content: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, content).unwrap();
    path
}

/// Different for every seed.
fn noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend(state.to_le_bytes());
    }
    out.truncate(len);
    out
}

/// As if it had been there for a long time.
fn age(path: &Path) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(86_400))
        .unwrap();
}

/// The first file of the first group stays, all others go.
fn choice(found: &Found) -> Vec<Choice> {
    let choose = |g: &Group| Choice {
        keep: g.files[..1].to_vec(),
        remove: g.files[1..].to_vec(),
    };
    found.groups.iter().map(choose).collect()
}

fn check(choices: &[Choice]) -> Checked {
    recheck(choices, &CancelToken::new()).unwrap()
}

#[test]
fn finds_equal_files_of_all_sizes() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let sizes = [
        1, 2, 100, 4096, 65_536, 131_071, 131_072, 131_073, 300_000, 1_000_000,
    ];
    for (n, size) in sizes.into_iter().enumerate() {
        let content = noise(n as u64, size);
        put(root, &format!("a/{size}.bin"), &content);
        put(root, &format!("b/c/other {size}"), &content);
        put(root, &format!("a/{size} not"), &noise(100 + n as u64, size));
    }
    for one_by_one in [false, true] {
        let options = Options { one_by_one, ..ALL };
        let found = find_with(root, &options);
        let expected: Vec<Vec<String>> = (sizes.iter().rev())
            .map(|s| vec![format!("a/{s}.bin"), format!("b/c/other {s}")])
            .collect();
        assert_eq!(names(root, &found), expected);
        assert_eq!((found.files, found.unreadable, found.changed), (30, 0, 0));
    }
    let large = Options {
        min_size: 131_071,
        ..ALL
    };
    assert_eq!(find_with(root, &large).groups.len(), 5);
    assert!(find_with(&root.join("b"), &ALL).groups.is_empty());
    let missing = find_with(&root.join("missing"), &ALL);
    assert_eq!((missing.groups.len(), missing.unread_folders), (0, 1));
}

#[test]
fn one_byte_makes_a_difference_wherever_it_is() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    for size in [10usize, 131_072, 140_000, 3 * CHUNK_AND_MORE] {
        let content = noise(size as u64, size);
        let same = [
            put(root, &format!("{size}/0"), &content),
            put(root, &format!("{size}/1"), &content),
        ];
        for at in [0, size / 3, size / 2, size - 1] {
            let mut other = content.clone();
            other[at] ^= 1;
            put(root, &format!("{size}/not {at}"), &other);
        }
        let found = find_with(&root.join(size.to_string()), &ALL);
        assert_eq!(found.groups.len(), 1, "{size}");
        let paths: Vec<_> = found.groups[0].files.iter().map(|f| &f.path).collect();
        assert_eq!(paths, [&same[0], &same[1]], "{size}");
    }
}
const CHUNK_AND_MORE: usize = 256 * 1024 + 7;

/// Several parts, so that several threads work on the same files.
#[test]
fn large_files_with_differences_in_the_middle() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let size = 70 << 20;
    let content = noise(1, size);
    put(root, "a", &content);
    put(root, "b", &content);
    let mut other = content.clone();
    other[40 << 20] ^= 1;
    put(root, "c", &other);
    put(root, "d", &other);
    other[size - 40_000] ^= 1;
    put(root, "e", &other);
    let found = find_with(root, &ALL);
    assert_eq!(names(root, &found), [["a", "b"], ["c", "d"]]);
}

/// More than are read side by side.
#[test]
fn many_copies() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let large = noise(1, 200_000);
    let mut other = large.clone();
    other[50_000] ^= 1;
    for n in 0..60 {
        put(root, &format!("{n:02}"), &large);
        put(root, &format!("other {n:02}"), &other[..]);
        put(root, &format!("small {n:02}"), &large[..500]);
        let mut unique = large.clone();
        unique[40_000 + n] ^= 1;
        put(root, &format!("unique {n:02}"), &unique);
    }
    let found = find_with(root, &ALL);
    let kinds = names(root, &found);
    assert_eq!(kinds.len(), 3);
    for (kind, start) in kinds.iter().zip(["", "other ", "small "]) {
        let expected: Vec<String> = (0..60).map(|n| format!("{start}{n:02}")).collect();
        assert_eq!(*kind, expected);
    }
    assert_eq!(found.groups[0].spare(), 59 * 200_000);
}

#[test]
fn names_of_the_same_file_are_no_duplicates() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    for (dir, size) in [("small", 500), ("large", 200_000)] {
        let content = noise(1, size);
        let one = put(root, &format!("{dir}/one"), &content);
        fs::hard_link(&one, root.join(dir).join("two")).unwrap();
    }
    assert!(find_with(root, &ALL).groups.is_empty());

    for (dir, size) in [("small", 500), ("large", 200_000)] {
        put(root, &format!("{dir}/x"), &noise(1, size));
    }
    let found = find_with(root, &ALL);
    assert_eq!(
        names(root, &found),
        [["large/one", "large/x"], ["small/one", "small/x"]]
    );
    let shared: Vec<bool> = found.groups[0].files.iter().map(|f| f.shared).collect();
    assert_eq!(shared, [true, false]);
    assert_eq!(found.groups[0].spare(), 200_000);

    // Nothing can be freed if all of them have further names, wherever these are.
    let elsewhere = tempfile::tempdir_in(root.parent().unwrap()).unwrap();
    fs::hard_link(root.join("large/x"), elsewhere.path().join("y")).unwrap();
    assert_eq!(find_with(&root.join("large"), &ALL).groups.len(), 0);

    // Even if somebody asks for it, a file with several names is not deleted.
    let mut wrong = choice(&found);
    let Choice { keep, remove } = &mut wrong[0];
    std::mem::swap(keep, remove);
    assert!(check(&wrong[..1]).remove.is_empty());
}

#[test]
fn what_is_left_out() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 2000);
    put(root, "a", &content);
    put(root, "empty 1", b"");
    put(root, "empty 2", b"");
    put(root, ".git/b", &content);
    put(root, "System/b", &content);
    put(root, "System/deeper/c", &content);
    let outside = tempfile::tempdir().unwrap();
    put(outside.path(), "b", &content);
    crate::testing::junction(&root.join("jump"), outside.path());
    crate::testing::junction(&root.join("loop"), root);
    let skip = Options {
        skip: vec![root.join(if cfg!(windows) { "SYSTEM" } else { "System" })],
        ..ALL
    };
    assert!(find_with(root, &skip).groups.is_empty());
    let hidden = Options {
        hidden: true,
        ..skip
    };
    assert_eq!(names(root, &find_with(root, &hidden)), [[".git/b", "a"]]);
    assert_eq!(
        names(root, &find_with(root, &ALL)),
        [["System/b", "System/deeper/c", "a"]]
    );
}

#[cfg(windows)]
#[test]
fn system_and_cloud_files_are_left_out() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 2000);
    put(root, "a", &content);
    let mark = |name: &str, flags: &[&str]| {
        let path = put(root, name, &content);
        let mut attrib = std::process::Command::new("attrib");
        assert!(attrib.args(flags).arg(path).status().unwrap().success());
    };
    mark("system", &["+s"]);
    mark("both", &["+s", "+h"]);
    mark("offline", &["+o"]);
    mark("hidden", &["+h"]);
    assert!(find_with(root, &ALL).groups.is_empty());
    let hidden = Options {
        hidden: true,
        ..ALL
    };
    assert_eq!(names(root, &find_with(root, &hidden)), [["a", "hidden"]]);
    let folder = root.join("custom");
    put(&folder, "b", &content);
    let run = |flags: &[&str]| {
        let mut attrib = std::process::Command::new("attrib");
        assert!(attrib.args(flags).arg(&folder).status().unwrap().success());
    };
    run(&["+s"]);
    assert_eq!(names(root, &find_with(root, &ALL)), [["a", "custom/b"]]);
    run(&["+s", "+h"]);
    assert_eq!(names(root, &find_with(root, &hidden)), [["a", "hidden"]]);
}

#[test]
fn any_name() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 2000);
    let long = "дълго име ".repeat(8);
    for name in ["Снимка (1).jpg", "日本/語 😀.txt", "é", "e\u{301}x", &long] {
        put(root, name.trim_end(), &content);
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        // Not valid Unicode, and a dot at the end, which Windows would cut off.
        let broken = std::ffi::OsString::from_wide(&[0x61, 0xD800, 0x62]);
        fs::write(root.join(broken), &content).unwrap();
        fs::write(list::verbatim(root).join("dot."), &content).unwrap();
    }
    let found = find(root, &ALL, &CancelToken::new(), &Progress::default()).unwrap();
    let count = if cfg!(windows) { 7 } else { 5 };
    assert_eq!(found.groups[0].files.len(), count, "{found:?}");
    assert_eq!(found.unreadable, 0);
    // The names lead to the files.
    assert_eq!(check(&choice(&found)).remove.len(), count - 1);
}

#[cfg(windows)]
#[test]
fn files_in_use_are_counted() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 200_000);
    for name in ["a", "b", "c"] {
        put(root, name, &content);
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("b"))
        .unwrap();
    let found = find_with_errors(root);
    assert_eq!(names(root, &found), [["a", "c"]]);
    assert_eq!((found.unreadable, found.changed), (1, 0));
    drop(lock);
    let found = find_with(root, &ALL);
    let _lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("a"))
        .unwrap();
    // The one that stays cannot be looked at.
    let checked = check(&choice(&found));
    assert!(checked.remove.is_empty());
    assert_eq!(checked.refused.len(), 2);
}

#[cfg(windows)]
fn find_with_errors(root: &Path) -> Found {
    find(root, &ALL, &CancelToken::new(), &Progress::default()).unwrap()
}

#[test]
fn changes_after_the_search_are_noticed() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 200_000);
    let prepare = |old: bool| {
        for name in ["a", "b", "c"] {
            let path = put(root, name, &content);
            if old {
                age(&path);
            }
        }
        let found = find_with(root, &ALL);
        assert_eq!(names(root, &found), [["a", "b", "c"]]);
        choice(&found)
    };
    let refused = |checked: &Checked| -> Vec<(String, Refusal)> {
        let name = |p: &PathBuf| p.file_name().unwrap().to_str().unwrap().to_owned();
        (checked.refused.iter())
            .map(|(p, why)| (name(p), *why))
            .collect()
    };
    for old in [false, true] {
        // Nothing has happened.
        let choices = prepare(old);
        let checked = check(&choices);
        assert_eq!(checked.remove, [root.join("b"), root.join("c")]);
        assert!(checked.refused.is_empty());

        // One of them has got another content of the same size, and even its old date.
        let choices = prepare(old);
        let date = fs::metadata(root.join("b")).unwrap().modified().unwrap();
        let mut other = content.clone();
        other[77_777] ^= 1;
        put(root, "b", &other);
        let file = fs::OpenOptions::new().write(true).open(root.join("b"));
        file.unwrap().set_modified(date).unwrap();
        let checked = check(&choices);
        assert_eq!(checked.remove, [root.join("c")], "{old}");
        assert_eq!(refused(&checked), [("b".into(), Refusal::Changed)]);

        // One is gone, or something else has its name.
        let choices = prepare(old);
        fs::remove_file(root.join("b")).unwrap();
        assert_eq!(check(&choices).remove, [root.join("c")]);
        fs::create_dir(root.join("b")).unwrap();
        assert_eq!(check(&choices).remove, [root.join("c")]);
        fs::remove_dir(root.join("b")).unwrap();
        // Even with the same content it is another file.
        put(root, "new", &content);
        fs::rename(root.join("new"), root.join("b")).unwrap();
        assert_eq!(check(&choices).remove, [root.join("c")]);

        // The one that was to stay is gone, or has changed: nothing may be deleted.
        let choices = prepare(old);
        fs::remove_file(root.join("a")).unwrap();
        let nothing = [
            ("b".into(), Refusal::NothingStays),
            ("c".into(), Refusal::NothingStays),
        ];
        let checked = check(&choices);
        assert!(checked.remove.is_empty());
        assert_eq!(refused(&checked), nothing);
        let choices = prepare(old);
        put(root, "a", &content[1..]);
        let checked = check(&choices);
        assert!(checked.remove.is_empty());
        assert_eq!(refused(&checked), nothing);
    }
    // Without anything that stays, nothing is deleted either.
    let mut choices = prepare(true);
    let kept = std::mem::take(&mut choices[0].keep);
    assert!(check(&choices).remove.is_empty());
    choices[0].keep = kept.clone();
    choices[0].remove.extend(kept);
    assert!(check(&choices).remove.is_empty());
}

/// Somebody writes to files all the time while they are compared.
#[test]
fn changes_during_the_search_do_no_harm() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 3 << 20);
    for n in 0..6 {
        put(root, &n.to_string(), &content);
    }
    let stop = CancelToken::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            use std::io::{Seek, SeekFrom, Write};
            let mut n = 0u64;
            while !stop.is_cancelled() {
                let path = root.join((3 + n % 3).to_string());
                let file = fs::OpenOptions::new().write(true).open(path);
                let mut file = file.unwrap();
                file.seek(SeekFrom::Start(1 << 20)).unwrap();
                file.write_all(&n.to_le_bytes()).unwrap();
                n += 1;
            }
        });
        for _ in 0..30 {
            let found = find(root, &ALL, &CancelToken::new(), &Progress::default()).unwrap();
            let calm = |g: &Group| g.files.iter().filter(|f| f.stamp.size > 0).count();
            assert!(found.groups.iter().any(|g| calm(g) >= 3), "{found:?}");
        }
        stop.cancel();
    });
    // Whatever was found last, only equal files may go.
    let found = find_with(root, &ALL);
    for path in check(&choice(&found)).remove {
        assert!(fs::read(path).unwrap() == content);
    }
}

#[test]
fn can_be_cancelled_at_any_time() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path();
    let content = noise(1, 4 << 20);
    for n in 0..20 {
        put(root, &n.to_string(), &content);
        put(root, &format!("small {n}"), &content[..n * 1000]);
    }
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert!(find(root, &ALL, &cancelled, &Progress::default()).is_none());
    let found = find_with(root, &ALL);
    assert!(recheck(&choice(&found), &cancelled).is_none());
    for step in 0..40 {
        let cancel = CancelToken::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_micros(step * 300));
                cancel.cancel();
            });
            // Whether it was in time or not: no panic, and no half results.
            if let Some(found) = find(root, &ALL, &cancel, &Progress::default()) {
                assert_eq!(found.groups[0].files.len(), 20);
            }
        });
    }
}
