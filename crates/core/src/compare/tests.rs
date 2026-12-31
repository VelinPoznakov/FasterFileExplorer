use super::*;
use crate::testutil::path;

const DAY: u64 = 86_400 * SECOND;

fn file(size: u64, modified: u64) -> Found {
    Found {
        kind: Kind::File,
        online: false,
        size,
        modified,
    }
}
fn of(kind: Kind) -> Found {
    Found {
        kind,
        ..file(0, DAY)
    }
}
fn list(items: &[(&str, Found)]) -> Vec<(OsString, Found)> {
    items.iter().map(|(n, f)| (n.into(), *f)).collect()
}
fn paired(left: &[(&str, Found)], right: &[(&str, Found)]) -> Vec<Item> {
    pair(list(left), list(right), Clock::default())
}
fn find(tree: &Tree, name: &str) -> u32 {
    let is = |i: &Item| *i.name_on(Side::Left) == *name;
    tree.items().iter().position(is).unwrap() as u32
}

/// Something of everything. `docs` is on both sides, `new` only on the left, `old` only on the right, and `mixed` and
/// `extra` contain something that cannot be compared.
fn example() -> Comparison {
    let folder = of(Kind::Folder);
    let mut tree = Tree::default();
    tree.add(
        TOP,
        paired(
            &[
                ("docs", folder),
                ("new", folder),
                ("mixed", folder),
                ("same.txt", file(3, DAY)),
                ("thing", folder),
            ],
            &[
                ("Docs", folder),
                ("old", folder),
                ("extra", folder),
                ("same.txt", file(3, DAY)),
                ("thing", file(1, DAY)),
            ],
        ),
    );
    let docs = find(&tree, "docs");
    tree.add(
        docs,
        paired(
            &[
                ("a.txt", file(10, 2 * DAY)),
                ("b.txt", file(20, DAY)),
                ("c.txt", file(5, DAY)),
            ],
            &[
                ("A.txt", file(11, DAY)),
                ("b.txt", file(21, 2 * DAY)),
                ("c.txt", file(6, DAY)),
            ],
        ),
    );
    let new = find(&tree, "new");
    tree.add(
        new,
        paired(&[("sub", folder), ("one", file(100, 3 * DAY))], &[]),
    );
    let sub = find(&tree, "sub");
    tree.add(sub, paired(&[("two", file(200, DAY))], &[]));
    let mixed = find(&tree, "mixed");
    tree.add(
        mixed,
        paired(
            &[
                ("link", of(Kind::Link)),
                ("ok", file(7, DAY)),
                ("whole", folder),
            ],
            &[],
        ),
    );
    let old = find(&tree, "old");
    tree.add(old, paired(&[], &[("gone", file(40, DAY))]));
    let extra = find(&tree, "extra");
    tree.add(extra, paired(&[], &[("locked", folder)]));
    let locked = find(&tree, "locked");
    tree.set(locked, State::Unknown(Why::Unreadable));
    Comparison::new(path(r"C:\l"), path(r"C:\r"), tree)
}

fn how(to: Side) -> How {
    How {
        to,
        newer: false,
        mirror: false,
        keep_old: true,
    }
}

#[test]
fn dates_as_exact_as_the_drives_store_them() {
    const HOUR: u64 = 3600 * SECOND;
    let base = 1000 * DAY;
    for (left, right, apart, is_same) in [
        ("NTFS", "NTFS", 0, true),
        ("NTFS", "NTFS", 1, false),
        ("NTFS", "NTFS", HOUR, false),
        ("NTFS", "FAT32", 2 * SECOND, true),
        ("NTFS", "FAT32", 2 * SECOND + 1, false),
        ("FAT32", "NTFS", HOUR, true),
        ("FAT", "NTFS", HOUR - 2 * SECOND, true),
        ("msdos", "apfs", HOUR + 2 * SECOND, true),
        ("FAT32", "NTFS", HOUR + 2 * SECOND + 1, false),
        ("FAT32", "NTFS", 2 * HOUR, false),
        ("exFAT", "NTFS", 2 * SECOND, true),
        ("exFAT", "NTFS", HOUR, false),
        ("hfs", "apfs", SECOND - 1, true),
        ("hfs", "apfs", SECOND, false),
    ] {
        let clock = Clock::of(left, right);
        let expected = |newer| if is_same { Newer::Neither } else { newer };
        let what = format!("{left} {right} {apart}");
        assert_eq!(
            clock.newer(base + apart, base),
            expected(Newer::Left),
            "{what}"
        );
        assert_eq!(
            clock.newer(base, base + apart),
            expected(Newer::Right),
            "{what}"
        );
    }
    assert_eq!(Clock::default().newer(0, base), Newer::Neither);
}

#[test]
fn every_state() {
    let state = |a: Option<Found>, b: Option<Found>| Clock::default().state(a.as_ref(), b.as_ref());
    let (folder, link) = (of(Kind::Folder), of(Kind::Link));
    let one = file(1, DAY);
    for (left, right, expected) in [
        (Some(one), None, State::OnlyLeft),
        (None, Some(folder), State::OnlyRight),
        (Some(one), Some(one), State::Same),
        (
            Some(one),
            Some(file(1, DAY + 1)),
            State::Different(Newer::Right),
        ),
        (
            Some(file(2, DAY + 1)),
            Some(one),
            State::Different(Newer::Left),
        ),
        (
            Some(one),
            Some(file(2, DAY)),
            State::Different(Newer::Neither),
        ),
        // Not known to be the same.
        (
            Some(one),
            Some(file(1, 0)),
            State::Different(Newer::Neither),
        ),
        (Some(folder), Some(folder), State::Both),
        (Some(one), Some(folder), State::Clash),
        (Some(link), None, State::Unknown(Why::Link)),
        (Some(folder), Some(link), State::Unknown(Why::Link)),
    ] {
        assert_eq!(state(left, right), expected, "{left:?} {right:?}");
    }
}

#[test]
fn names_that_differ_only_in_case_belong_together() {
    let one = file(1, DAY);
    let items = paired(&[("File 10", one), ("file 9", one)], &[("FILE 9", one)]);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].name_on(Side::Left), "file 9");
    assert_eq!(items[0].name_on(Side::Right), "FILE 9");
    assert_eq!(items[0].state, State::Same);
    assert_eq!(items[1].state, State::OnlyLeft);

    // From a drive that tells them apart.
    let items = paired(&[("a", one), ("A", one)], &[("A", one)]);
    let states: Vec<_> = items
        .iter()
        .map(|i| (i.name_on(Side::Left), i.state))
        .collect();
    assert!(states.contains(&(OsStr::new("A"), State::Same)));
    assert!(states.contains(&(OsStr::new("a"), State::Unknown(Why::Alike))));
    let items = paired(&[("a", one), ("A", one)], &[]);
    assert!(items.iter().all(|i| i.state == State::Unknown(Why::Alike)));
}

#[test]
fn a_folder_on_one_side_is_one_row() {
    let all = example();
    let rows: Vec<_> = all
        .rows()
        .iter()
        .map(|&n| all.relative(n, Side::Left))
        .collect();
    let expected = [
        r"docs\a.txt",
        r"docs\b.txt",
        r"docs\c.txt",
        "extra",
        r"extra\locked",
        "mixed",
        r"mixed\link",
        "new",
        "old",
        "same.txt",
        "thing",
    ];
    assert_eq!(rows, expected.map(path));
    let row = |name: &str| {
        let mut rows = all.rows().iter();
        *rows
            .find(|&&n| all.relative(n, Side::Left) == path(name))
            .unwrap()
    };
    assert_eq!(
        all.contents(row("new")),
        Contents {
            files: 2,
            folders: 2,
            bytes: 300,
            newest: 3 * DAY
        }
    );
    assert!(!all.is_partial(row("new")) && all.is_partial(row("mixed")));
    assert!(all.is_partial(row("extra")));
    assert_eq!(
        all.path(row(r"docs\a.txt"), Side::Right),
        path(r"C:\r\Docs\A.txt")
    );
    let only_left = all.amount(Group::OnlyLeft);
    assert_eq!((only_left.rows, only_left.files), (2, 3));
    assert_eq!(all.amount(Group::OnlyRight).rows, 2);
    // The file that is a folder on the other side as well.
    assert_eq!(all.amount(Group::Different).rows, 4);
    assert_eq!(all.amount(Group::Same).rows, 1);
    assert_eq!(all.amount(Group::NotCompared).rows, 2);
    assert!(!all.can_sync(row("thing")) && !all.can_sync(row(r"mixed\link")));
}

#[test]
fn copying_leaves_out_what_was_not_compared() {
    let plan = example().plan(how(Side::Right), |_| true);
    assert_eq!(plan.sync.folders, [path(r"C:\r\mixed")]);
    assert_eq!(
        plan.sync.copies,
        [
            (
                path(r"C:\r\mixed"),
                vec![path(r"C:\l\mixed\ok"), path(r"C:\l\mixed\whole")]
            ),
            (path(r"C:\r"), vec![path(r"C:\l\new")]),
        ]
    );
    assert_eq!(plan.copied.files, 3);
    // The one on the right is newer.
    assert_eq!((plan.replaced.rows, plan.newer), (2, 1));
    let first = &plan.sync.replace[0];
    assert_eq!(first.source.path, path(r"C:\l\docs\a.txt"));
    assert_eq!(first.target.path, path(r"C:\r\Docs\A.txt"));
    assert_eq!(first.dest_dir, path(r"C:\r\Docs"));
    assert_eq!((first.source.size, first.target.size), (10, 11));
    assert!(plan.sync.recycle.is_empty() && plan.sync.keep_old);
    assert_eq!(plan.sync.bytes, 307 + 15);
    assert_eq!(plan.not_compared, 3);
}

#[test]
fn a_mirror_keeps_folders_with_something_unknown() {
    let all = example();
    let mirror = How {
        newer: true,
        mirror: true,
        ..how(Side::Right)
    };
    let plan = all.plan(mirror, |_| true);
    assert_eq!(plan.replaced.rows, 3);
    assert_eq!((plan.recycled.rows, plan.kept), (1, 1));
    let old = &plan.sync.recycle[0];
    assert_eq!(
        (&old.path, &old.missing),
        (&path(r"C:\r\old"), &path(r"C:\l\old"))
    );
    assert_eq!((old.contents.files, old.contents.folders), (1, 1));
    assert!(old.is_folder);

    // The other way round, the same things are copied and superfluous.
    let plan = all.plan(how(Side::Left), |_| true);
    assert_eq!(plan.sync.folders, [path(r"C:\l\extra")]);
    assert_eq!(plan.sync.copies, [(path(r"C:\l"), vec![path(r"C:\r\old")])]);
    assert_eq!((plan.replaced.rows, plan.newer), (2, 1));

    let nothing = all.plan(mirror, |_| false);
    assert!(
        nothing.is_empty()
            && nothing.sync
                == SyncPlan {
                    keep_old: true,
                    ..SyncPlan::default()
                }
    );
}
