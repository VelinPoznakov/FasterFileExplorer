use super::*;
use crate::size::dir_size;
use crate::testing::junction;
use std::collections::BTreeMap;
use std::fs;

fn whole(path: &Path) -> Usage {
    scan(path, &Progress::default(), &CancelToken::new()).unwrap()
}

fn write(path: &Path, size: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Without writing anything: only the size counts.
    fs::File::create(path).unwrap().set_len(size).unwrap();
}

/// Names and sizes of what is in a folder; `*` stands for all others.
fn list(usage: &Usage, folder: u32) -> Vec<(String, u64)> {
    let parts = usage.parts(folder);
    let name = |item| match item {
        Item::Others(_) => "*".into(),
        _ => usage.name(item).to_string_lossy().into_owned(),
    };
    parts.iter().map(|p| (name(p.item), p.bytes)).collect()
}

/// Everything in the tree: path, size, and for folders the rest of the totals.
fn contents(usage: &Usage) -> BTreeMap<PathBuf, (u64, Option<DirSize>)> {
    let mut all = BTreeMap::new();
    let mut waiting = vec![ROOT];
    while let Some(folder) = waiting.pop() {
        let total = usage.total(folder);
        all.insert(
            usage.path(Item::Folder(folder)).unwrap(),
            (total.bytes, Some(total)),
        );
        let parts = usage.parts(folder);
        assert!(
            parts
                .iter()
                .filter(|p| !matches!(p.item, Item::Others(_)))
                .is_sorted_by_key(|p| Reverse(p.bytes))
        );
        let sum: u64 = parts.iter().map(|p| p.bytes).sum();
        assert_eq!(sum, total.bytes);
        for part in parts {
            assert_eq!(usage.parent(part.item), Some(folder));
            match part.item {
                Item::Folder(id) => waiting.push(id),
                Item::File { .. } => {
                    all.insert(usage.path(part.item).unwrap(), (part.bytes, None));
                }
                Item::Others(_) => assert_eq!(usage.path(part.item), None),
            }
        }
    }
    all
}

/// A tree with links, hard links and an empty folder.
fn sample() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("root");
    write(&root.join("one"), 10);
    write(&root.join("a/two"), 200);
    write(&root.join("a/b/c/Три.txt"), 3000);
    write(&root.join("d/four"), 40);
    write(&t.path().join("outside/big"), 5000);
    fs::create_dir(root.join("empty")).unwrap();
    fs::hard_link(root.join("one"), root.join("a/hard")).unwrap();
    junction(&root.join("jump"), &t.path().join("outside"));
    junction(&root.join("a/loop"), &root);
    (t, root)
}

#[test]
fn the_tree_adds_up_to_the_size_of_the_folder() {
    let (_t, root) = sample();
    let usage = whole(&root);
    assert_eq!(usage.root(), root);
    assert_eq!(usage.error(), None);
    assert_eq!(
        list(&usage, ROOT),
        [("a", 3210), ("d", 40), ("one", 10), ("empty", 0)].map(|(n, b)| (n.to_string(), b))
    );
    // Every folder in it, not only the whole.
    for (path, (_, total)) in contents(&usage) {
        if let Some(total) = total {
            assert_eq!(
                Some(total),
                dir_size(&path, &CancelToken::new()),
                "{path:?}"
            );
        }
    }
}

#[test]
fn a_link_is_followed_only_where_the_user_is() {
    let (t, root) = sample();
    let usage = whole(&root.join("jump"));
    assert_eq!(list(&usage, ROOT), [("big".to_string(), 5000)]);
    let big = usage.parts(ROOT)[0].item;
    assert_eq!(usage.path(big), Some(root.join("jump/big")));
    assert_eq!(whole(t.path()).total(ROOT).bytes, 8260);
}

#[test]
fn only_the_largest_files_are_kept_one_by_one() {
    let t = tempfile::tempdir().unwrap();
    let few = t.path().join("few");
    let small = t.path().join("small");
    let large = t.path().join("large");
    for i in 0..FEW as u64 {
        write(&few.join(i.to_string()), i);
    }
    // More than fits at once, in an order that is neither rising nor falling.
    let count = 1500;
    let size = |i: u64| (i * 7919) % count;
    for i in 0..count {
        write(&small.join(i.to_string()), size(i));
    }
    for i in 0..300 {
        write(&large.join(i.to_string()), LARGE + size(i));
    }
    for i in 0..20 {
        write(&large.join(format!("small {i}")), 5);
    }
    let usage = whole(t.path());
    contents(&usage);
    let of = |path: &Path| {
        let Some(Item::Folder(id)) = usage.find(path) else {
            panic!("{path:?}");
        };
        assert_eq!(
            Some(usage.total(id)),
            dir_size(path, &CancelToken::new()),
            "{path:?}"
        );
        let kept: Vec<u64> = usage
            .parts(id)
            .iter()
            .filter(|p| matches!(p.item, Item::File { .. }))
            .map(|p| p.bytes)
            .collect();
        (kept, usage.others(id), usage.bytes(Item::Others(id)))
    };
    assert_eq!(of(&few), ((0..FEW as u64).rev().collect(), 0, 0));
    let first = count - FEW as u64;
    assert_eq!(
        of(&small),
        (
            (first..count).rev().collect(),
            first,
            first * (first - 1) / 2
        )
    );
    let mut sizes: Vec<u64> = (0..300).map(|i| LARGE + size(i)).collect();
    sizes.sort_by_key(|&s| Reverse(s));
    let (kept, others, bytes) = of(&large);
    assert_eq!(kept, sizes[..MANY]);
    assert_eq!(others, 300 - MANY as u64 + 20);
    assert_eq!(bytes, sizes[MANY..].iter().sum::<u64>() + 100);
}

#[test]
fn large_files_are_kept_beyond_the_first_few() {
    let mut kept = Kept::default();
    let mut all = Vec::new();
    for i in 0..10_000u64 {
        // Every hundredth is large.
        let size = if i % 100 == 0 { LARGE + i } else { i };
        all.push(size);
        kept.offer(size, || i.to_string().into());
    }
    kept.sort_out();
    let sizes: Vec<u64> = kept.files.iter().map(|f| f.0).collect();
    let expected: Vec<u64> = (0..100).rev().map(|i| LARGE + i * 100).collect();
    assert_eq!(sizes, expected);
    assert_eq!(kept.others, 9900);
    let sum: u64 = all.iter().sum();
    assert_eq!(kept.others_bytes + sizes.iter().sum::<u64>(), sum);
}

#[test]
fn paths_lead_back_to_the_items() {
    let (_t, root) = sample();
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        // Not valid Unicode, and a name that ordinary paths cannot have.
        let odd = OsString::from_wide(&[0x61, 0xd800, 0x62]);
        write(&root.join("d").join(odd), 1);
        write(&list::verbatim(&root.join("d")).join("dot."), 2);
    }
    let usage = whole(&root);
    let all = contents(&usage);
    assert_eq!(all.len(), if cfg!(windows) { 13 } else { 11 });
    for (path, (bytes, total)) in all {
        let item = usage.find(&path).unwrap();
        assert_eq!(usage.path(item), Some(path.clone()));
        assert_eq!(usage.bytes(item), bytes);
        assert_eq!(matches!(item, Item::Folder(_)), total.is_some());
        let real = fs::symlink_metadata(list::verbatim(&path)).unwrap();
        assert_eq!(real.is_dir(), total.is_some(), "{path:?}");
    }
    for wrong in ["nope", "a/nope", "one/two", "a/b/../two"] {
        assert_eq!(usage.find(&root.join(wrong)), None, "{wrong}");
    }
    assert_eq!(usage.find(&root.join("..")), None);
}

#[test]
fn what_is_removed_is_subtracted_everywhere() {
    let (_t, root) = sample();
    write(&root.join("e/five"), 2500);
    let mut usage = whole(&root);
    for gone in ["a/b", "a/two", "one", "empty", "e"] {
        let path = root.join(gone);
        let item = usage.find(&path).unwrap();
        assert!(usage.remove(item));
        assert_eq!(usage.find(&path), None);
        if path.is_dir() {
            assert!(!usage.remove(item), "only once");
            fs::remove_dir_all(&path).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        assert_eq!(contents(&usage), contents(&whole(&root)), "{gone}");
    }
    assert!(!usage.remove(Item::Folder(ROOT)));
    assert!(!usage.remove(Item::Others(ROOT)));
    assert!(!usage.remove(Item::File { folder: 0, at: 999 }));
}

#[test]
fn the_first_level_is_known_while_it_is_being_read() {
    let (_t, root) = sample();
    let progress = Progress::default();
    let empty = progress.preview(&root);
    assert_eq!(empty.total(ROOT), DirSize::default());
    assert!(empty.parts(ROOT).is_empty());

    let usage = scan(&root, &progress, &CancelToken::new()).unwrap();
    assert_eq!(progress.size(), usage.total(ROOT));
    let preview = progress.preview(&root);
    assert_eq!(preview.total(ROOT), usage.total(ROOT));
    assert_eq!(list(&preview, ROOT), list(&usage, ROOT));
    let first = preview.parts(ROOT)[0].item;
    assert_eq!(preview.path(first), Some(root.join("a")));
}

#[test]
fn ends_early_when_cancelled() {
    let (_t, root) = sample();
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(scan(&root, &Progress::default(), &cancel).is_none());
}

#[test]
fn a_missing_folder_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("nope");
    let usage = whole(&path);
    assert!(usage.error().is_some());
    assert_eq!(
        Some(usage.total(ROOT)),
        dir_size(&path, &CancelToken::new())
    );
    assert!(usage.parts(ROOT).is_empty());
}

/// Takes away the right to look into a folder, and gives it back at the end.
struct Locked(PathBuf);

impl Locked {
    fn new(path: PathBuf) -> Self {
        Self::change(&path, true);
        Self(path)
    }

    #[cfg(windows)]
    fn change(path: &Path, lock: bool) {
        let mut command = std::process::Command::new("icacls");
        // Everyone.
        let done = match lock {
            true => command.arg(path).args(["/deny", "*S-1-1-0:(RD)"]),
            false => command.arg(path).args(["/remove:d", "*S-1-1-0"]),
        }
        .output()
        .unwrap();
        assert!(done.status.success());
    }

    #[cfg(unix)]
    fn change(path: &Path, lock: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if lock { 0o000 } else { 0o700 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        Self::change(&self.0, false);
    }
}

#[test]
fn folders_that_cannot_be_read_are_counted() {
    let (_t, root) = sample();
    let _locked = Locked::new(root.join("a/b"));
    if fs::read_dir(root.join("a/b")).is_ok() {
        // Rights do not apply to an administrator with the privilege for backups.
        return;
    }
    let usage = whole(&root);
    assert_eq!(usage.total(ROOT).inaccessible, 1);
    assert_eq!(
        Some(usage.total(ROOT)),
        dir_size(&root, &CancelToken::new())
    );
    let Some(Item::Folder(a)) = usage.find(&root.join("a")) else {
        panic!();
    };
    let Some(Item::Folder(b)) = usage.find(&root.join("a/b")) else {
        panic!();
    };
    assert!(usage.is_unread(b) && !usage.is_unread(a));
    assert_eq!(usage.total(a).inaccessible, 1);
    assert_eq!(usage.error(), None);
}
