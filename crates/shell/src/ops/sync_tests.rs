//! A folder takes the place of the Recycle Bin here, except in the one test that is only run on request.
use super::tests::{PATIENCE, quiet, temp, write};
use super::*;
use fx_core::compare::{Clock, Found, How, Kind, Side, TOP, Tree, pair};
use fx_core::ops::SyncPlan;
use fx_core::undo::invert;
use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// What the engine calls instead of recycling. An item called "refused..." cannot go there; "vanish..." is deleted without
/// a word; "cancel..." waits until the operation is cancelled, and so does a file with this text.
pub(super) fn recycle(shared: &Shared, paths: &[PathBuf], bin: &Path) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for path in paths {
        if !shared.step(path) {
            return;
        }
        // It goes along with the folder.
        if path
            .ancestors()
            .skip(1)
            .any(|a| paths.iter().any(|p| p == a))
        {
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        if name.starts_with("refused") {
            shared.error(path, "The item cannot be moved to the Recycle Bin.");
            // As Windows does it.
            return;
        }
        if name.starts_with("vanish") {
            fs::remove_file(path).unwrap();
            continue;
        }
        // Windows deletes the oldest item for good when there is no more room.
        let text = fs::read_to_string(path).unwrap_or_default();
        if text == "too much" {
            let entries = fs::read_dir(bin).unwrap().map(|e| e.unwrap().path());
            let number = |p: &PathBuf| -> Option<u32> {
                p.file_name()?.to_str()?.split(' ').next()?.parse().ok()
            };
            if let Some(oldest) = entries.min_by_key(number) {
                fs::remove_file(oldest).unwrap();
            }
        }
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let physical = bin.join(format!("{number} {name}"));
        if let Err(e) = fs::rename(path, &physical) {
            shared.error(path, &e.to_string());
            continue;
        }
        shared.record(OpRecord::Recycled {
            original: path.clone(),
            physical,
        });
        let start = Instant::now();
        while (name.starts_with("cancel") || text == "cancel") && shared.checkpoint() {
            assert!(start.elapsed() < PATIENCE, "not cancelled");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(windows)]
fn begin(request: OpRequest, bin: PathBuf) -> OpHandle {
    let progress = Arc::new(Mutex::new(OpProgress::default()));
    let control = Arc::new(OpControl::default());
    let shared = Arc::new(Shared::new(progress.clone(), control.clone(), quiet()));
    let (tx, outcome) = bounded(1);
    std::thread::spawn(move || {
        let _ = tx.send(outcome_of(&shared, || {
            let mut engine = Engine::new(shared.clone(), 0, false);
            engine.bin = Some(bin);
            engine.run(request);
        }));
    });
    OpHandle {
        progress,
        control,
        outcome,
    }
}
#[cfg(not(windows))]
fn begin(request: OpRequest, bin: PathBuf) -> OpHandle {
    let knobs = Knobs {
        bin: Some(bin),
        ..Knobs::default()
    };
    start_with(request, quiet(), knobs)
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

struct Two {
    _dir: tempfile::TempDir,
    left: PathBuf,
    right: PathBuf,
    bin: PathBuf,
}

impl Two {
    fn new() -> Self {
        let (dir, path) = temp();
        let [left, right, bin] = ["left", "right", "bin"].map(|n| path.join(n));
        for folder in [&left, &right, &bin] {
            fs::create_dir(folder).unwrap();
        }
        Self {
            _dir: dir,
            left,
            right,
            bin,
        }
    }

    /// Text of a file on the left and on the right, if it is there. All dates are the same.
    fn file(&self, name: &str, left: Option<&str>, right: Option<&str>) {
        for (root, text) in [(&self.left, left), (&self.right, right)] {
            if let Some(text) = text {
                let path = root.join(name);
                write(&path, text);
                let file = fs::OpenOptions::new().write(true).open(path).unwrap();
                let time = std::time::SystemTime::UNIX_EPOCH;
                file.set_modified(time + Duration::from_secs(1_700_000_000))
                    .unwrap();
            }
        }
    }

    /// Everything, ticked, as the comparison would say. What is different has different lengths here.
    fn plan(&self, how: How) -> SyncPlan {
        fn list(folder: Option<&PathBuf>) -> Vec<(OsString, Found)> {
            let entries = folder.into_iter().flat_map(|f| fs::read_dir(f).unwrap());
            let found = entries.map(|e| {
                let e = e.unwrap();
                let facts = fs::symlink_metadata(e.path()).unwrap();
                let found = Found {
                    kind: if facts.is_dir() {
                        Kind::Folder
                    } else {
                        Kind::File
                    },
                    online: false,
                    size: if facts.is_dir() { 0 } else { facts.len() },
                    modified: sync::modified(&facts),
                };
                (e.file_name(), found)
            });
            found.collect()
        }
        let mut tree = Tree::default();
        let mut open = vec![(TOP, Some(self.left.clone()), Some(self.right.clone()))];
        while let Some((parent, left, right)) = open.pop() {
            let items = pair(list(left.as_ref()), list(right.as_ref()), Clock::default());
            let below = |root: &Option<PathBuf>, item: &fx_core::compare::Item, side| {
                item.on(side)?;
                Some(root.as_ref()?.join(item.name_on(side)))
            };
            let folders: Vec<_> = items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.is_folder())
                .map(|(n, item)| {
                    let left = below(&left, item, Side::Left);
                    (n as u32, left, below(&right, item, Side::Right))
                })
                .collect();
            let first = tree.add(parent, items);
            open.extend(folders.into_iter().map(|(n, l, r)| (first + n, l, r)));
        }
        let (left, right) = (self.left.clone(), self.right.clone());
        let all = fx_core::compare::Comparison::new(left, right, tree);
        all.plan(how, |_| true).sync
    }

    fn run(&self, plan: SyncPlan) -> OpOutcome {
        let handle = begin(OpRequest::Sync(Box::new(plan)), self.bin.clone());
        let start = Instant::now();
        loop {
            if let Ok(outcome) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
                // Nothing of the marks in the folders stays.
                for folder in [&self.left, &self.right] {
                    assert!(!all(folder).iter().any(|n| n.contains(".tmp")));
                }
                return outcome;
            }
            let question = handle.control.question();
            assert!(question.is_none(), "asked about {question:?}");
            if all(&self.bin).iter().any(|n| n.contains("cancel")) {
                handle.control.cancel();
            }
            assert!(start.elapsed() < PATIENCE, "hangs");
        }
    }

    fn undo(&self, outcome: &OpOutcome) {
        let request = invert(outcome).expect("cannot be undone");
        let handle = begin(request, self.bin.clone());
        let undone = handle.outcome.recv_timeout(PATIENCE).unwrap();
        assert!(undone.errors.is_empty(), "{undone:?}");
    }
}

/// Everything in a folder, with the text of files.
fn all(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![folder.to_owned()];
    while let Some(dir) = open.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.strip_prefix(folder).unwrap().to_str().unwrap();
            let name = name.replace('\\', "/");
            if path.is_dir() {
                found.push(format!("{name}/"));
                open.push(path);
            } else {
                let text = fs::read_to_string(&path).unwrap_or_default();
                found.push(format!("{name}={text}"));
            }
        }
    }
    found.sort();
    found
}

const TO_RIGHT: How = How {
    to: Side::Right,
    newer: true,
    mirror: false,
    bin: u64::MAX,
};
const MIRROR: How = How {
    mirror: true,
    ..TO_RIGHT
};

fn example() -> Two {
    let two = Two::new();
    two.file("same", Some("same"), Some("same"));
    two.file("sub/changed", Some("new one"), Some("old"));
    two.file("sub/added", Some("added"), None);
    two.file("folder/deep/file", Some("deep"), None);
    two.file("surplus/file", None, Some("surplus"));
    two.file("sub/surplus", None, Some("surplus too"));
    two
}

#[test]
fn copies_and_replaces_in_both_directions() {
    let two = example();
    let (left, right) = (all(&two.left), all(&two.right));
    let outcome = two.run(two.plan(TO_RIGHT));
    assert!(outcome.errors.is_empty() && !outcome.aborted, "{outcome:?}");
    assert_eq!(all(&two.left), left);
    assert_eq!(
        all(&two.right),
        [
            "folder/",
            "folder/deep/",
            "folder/deep/file=deep",
            "same=same",
            "sub/",
            "sub/added=added",
            "sub/changed=new one",
            "sub/surplus=surplus too",
            "surplus/",
            "surplus/file=surplus",
        ]
    );
    assert!(all(&two.bin).iter().any(|f| f.ends_with("changed=old")));
    two.undo(&outcome);
    assert_eq!((all(&two.left), all(&two.right)), (left, right));

    let two = example();
    let right = all(&two.right);
    let to_left = How {
        to: Side::Left,
        ..TO_RIGHT
    };
    let outcome = two.run(two.plan(to_left));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(all(&two.right), right);
    assert_eq!(read(two.left.join("sub/changed")), "old");
    assert_eq!(read(two.left.join("surplus/file")), "surplus");
    assert_eq!(read(two.left.join("sub/added")), "added");
}

#[test]
fn a_mirror_can_be_undone() {
    let two = example();
    let before = all(&two.right);
    let outcome = two.run(two.plan(MIRROR));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(all(&two.right), all(&two.left));
    two.undo(&outcome);
    assert_eq!(all(&two.right), before);
}

#[test]
fn what_changed_after_the_comparison_is_left_alone() {
    for bin in [u64::MAX, 0] {
        let two = example();
        two.file("other", Some("newer"), Some("old"));
        two.file("source", Some("newer"), Some("old"));
        let plan = two.plan(How { bin, ..TO_RIGHT });
        two.file("sub/changed", None, Some("hours of work"));
        two.file("source", Some("half written"), None);
        // And something that was missing is there now.
        two.file("sub/added", None, Some("added by somebody else"));
        let outcome = two.run(plan);
        let errors = outcome.errors.iter();
        let mut errors: Vec<_> = errors
            .map(|e| (e.path.file_name().unwrap().to_owned(), &*e.message))
            .collect();
        errors.sort();
        assert_eq!(
            errors,
            ["added", "changed", "source"].map(|n| (n.into(), sync::CHANGED))
        );
        assert_eq!(read(two.right.join("sub/changed")), "hours of work");
        assert_eq!(read(two.right.join("sub/added")), "added by somebody else");
        assert_eq!(read(two.right.join("source")), "old");
        assert_eq!(read(two.right.join("other")), "newer");
        assert_eq!(all(&two.bin).len(), usize::from(bin > 0));
    }
}

#[test]
fn without_a_recycle_bin_files_are_replaced_directly() {
    let two = example();
    let outcome = two.run(two.plan(How { bin: 0, ..TO_RIGHT }));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(read(two.right.join("sub/changed")), "new one");
    assert!(all(&two.bin).is_empty());
    let is_replaced = |r: &OpRecord| matches!(r, OpRecord::Copied { replaced: true, .. });
    assert_eq!(outcome.records.iter().filter(|r| is_replaced(r)).count(), 1);
}

#[test]
fn what_the_recycle_bin_refuses_stays() {
    let two = Two::new();
    two.file("refused", Some("new one"), Some("old"));
    two.file("fine", Some("new one"), Some("old"));
    two.file("skipped", Some("new one"), Some("old"));
    two.file("surplus", None, Some("surplus"));
    let outcome = two.run(two.plan(MIRROR));
    assert_eq!(read(two.right.join("refused")), "old");
    assert_eq!(read(two.right.join("skipped")), "old");
    assert_eq!(read(two.right.join("fine")), "new one");
    // Not everything worked, so the mirror is left out.
    assert_eq!(read(two.right.join("surplus")), "surplus");
    let messages: Vec<_> = outcome.errors.iter().map(|e| &*e.message).collect();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert!(messages[2].starts_with("Not everything"), "{messages:?}");
}

/// Nobody can read the file, so its successor does not arrive.
fn block(path: &Path) -> Box<dyn std::any::Any> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = fs::OpenOptions::new();
        Box::new(options.read(true).share_mode(0).open(path).unwrap())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        struct Closed(PathBuf);
        impl Drop for Closed {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o600));
            }
        }
        Box::new(Closed(path.to_owned()))
    }
}

#[test]
fn the_old_file_comes_back_when_the_new_one_does_not_arrive() {
    let two = Two::new();
    two.file("blocked", Some("new one"), Some("old"));
    two.file("fine", Some("new one"), Some("old"));
    let plan = two.plan(TO_RIGHT);
    let blocked = block(&two.left.join("blocked"));
    let outcome = two.run(plan);
    drop(blocked);
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert_eq!(all(&two.right), ["blocked=old", "fine=new one"]);
    assert_eq!(all(&two.bin).len(), 1);
    let recycled = |r: &&OpRecord| matches!(r, OpRecord::Recycled { .. });
    assert_eq!(outcome.records.iter().filter(recycled).count(), 1);
    two.undo(&outcome);
    assert_eq!(all(&two.right), ["blocked=old", "fine=old"]);
}

#[test]
fn cancelling_leaves_no_gap() {
    let two = Two::new();
    two.file("cancel", Some("new one"), Some("old"));
    two.file("other", Some("new one"), Some("old"));
    two.file("surplus", None, Some("surplus"));
    let before = all(&two.right);
    let outcome = two.run(two.plan(MIRROR));
    assert!(outcome.aborted, "{outcome:?}");
    assert_eq!(all(&two.right), before);
    assert!(all(&two.bin).is_empty());
    assert!(outcome.records.is_empty(), "{outcome:?}");
}

#[test]
fn a_mirror_leaves_alone_what_is_not_superfluous_any_more() {
    let two = Two::new();
    for name in ["gone", "back", "changed/file", "grown/file"] {
        two.file(name, None, Some("1"));
    }
    let plan = two.plan(MIRROR);
    assert_eq!(plan.recycle.len(), 4);
    two.file("back", Some("1"), None);
    two.file("changed/file", None, Some("12"));
    two.file("grown/more", None, Some("1"));
    let outcome = two.run(plan);
    assert_eq!(outcome.errors.len(), 3, "{outcome:?}");
    assert_eq!(
        all(&two.right),
        [
            "back=1",
            "changed/",
            "changed/file=12",
            "grown/",
            "grown/file=1",
            "grown/more=1",
        ]
    );

    // The drive with the other folder is gone.
    let two = Two::new();
    two.file("file", None, Some("1"));
    let plan = two.plan(MIRROR);
    fs::remove_dir(&two.left).unwrap();
    let outcome = two.run(plan);
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert_eq!(all(&two.right), ["file=1"]);
}

#[test]
fn many_files_in_several_rounds() {
    let two = Two::new();
    let count = 450;
    for n in 0..count {
        two.file(&format!("f{}/{n}", n % 3), Some("new one"), Some("old"));
    }
    let before = all(&two.right);
    let outcome = two.run(two.plan(TO_RIGHT));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(all(&two.right), all(&two.left));
    assert_eq!(all(&two.bin).len(), count);
    two.undo(&outcome);
    assert_eq!(all(&two.right), before);
}

#[test]
fn nothing_more_is_replaced_when_something_disappears() {
    let two = Two::new();
    two.file("vanish", Some("new one"), Some("old"));
    let many = sync::ROUND_FILES + 50;
    for n in 0..many {
        two.file(&format!("z{n}"), Some("new one"), Some("old"));
    }
    two.file("surplus", None, Some("surplus"));
    let plan = two.plan(MIRROR);
    let outcome = two.run(plan);
    let gone = outcome.errors.iter().find(|e| e.path.ends_with("vanish"));
    assert!(gone.unwrap().message.contains("is gone"), "{outcome:?}");
    // The new one is there at least.
    assert_eq!(read(two.right.join("vanish")), "new one");
    let kept = (0..many).filter(|n| read(two.right.join(format!("z{n}"))) == "old");
    assert_eq!(kept.count(), many - (sync::ROUND_FILES - 1));
    assert_eq!(read(two.right.join("surplus")), "surplus");
}

/// Windows deletes the oldest items without a word when the Recycle Bin is full.
#[test]
fn undoing_keeps_the_new_file_when_the_old_one_is_gone() {
    let two = Two::new();
    two.file("one", Some("new one"), Some("old"));
    two.file("two", Some("new one"), Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    let recycled = outcome.records.iter().find_map(|r| match r {
        OpRecord::Recycled { original, physical } if original.ends_with("one") => Some(physical),
        _ => None,
    });
    fs::remove_file(recycled.unwrap()).unwrap();
    let handle = begin(invert(&outcome).unwrap(), two.bin.clone());
    let undone = handle.outcome.recv_timeout(PATIENCE).unwrap();
    assert_eq!(undone.errors.len(), 1, "{undone:?}");
    assert_eq!(all(&two.right), ["one=new one", "two=old"]);
}

/// The new versions go to the Recycle Bin when they are undone, and that drops old versions that are needed later.
#[test]
fn undoing_stops_when_the_recycle_bin_drops_old_versions() {
    let two = Two::new();
    for n in 0..sync::ROUND_FILES {
        two.file(&format!("a{n}"), Some("new one"), Some("old"));
    }
    two.file("b", Some("too much"), Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    let handle = begin(invert(&outcome).unwrap(), two.bin.clone());
    let undone = handle.outcome.recv_timeout(PATIENCE).unwrap();
    assert_eq!(undone.errors.len(), 1, "{undone:?}");
    assert!(undone.errors[0].message.contains("nothing more"));
    // All of the first round is as it was.
    let new = (0..sync::ROUND_FILES).all(|n| read(two.right.join(format!("a{n}"))) == "new one");
    assert!(new);
    assert_eq!(read(two.right.join("b")), "old");
}

/// The same, but it is the old version of the very file that is dropped.
#[test]
fn a_new_version_comes_back_when_the_old_one_is_dropped() {
    let two = Two::new();
    two.file("a", Some("too much"), Some("old"));
    two.file("b", Some("new one"), Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    let handle = begin(invert(&outcome).unwrap(), two.bin.clone());
    let undone = handle.outcome.recv_timeout(PATIENCE).unwrap();
    assert_eq!(undone.errors.len(), 1, "{undone:?}");
    assert_eq!(all(&two.right), ["a=too much", "b=old"]);
}

/// Carries out `invert` of an outcome, and cancels it as soon as this is true.
fn undo_until(two: &Two, outcome: &OpOutcome, is_enough: impl Fn() -> bool) -> OpOutcome {
    let handle = begin(invert(outcome).unwrap(), two.bin.clone());
    let start = Instant::now();
    loop {
        if let Ok(outcome) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
            return outcome;
        }
        if is_enough() {
            handle.control.cancel();
        }
        assert!(start.elapsed() < PATIENCE, "hangs");
    }
}

#[test]
fn cancelling_an_undo_leaves_no_gap() {
    let two = Two::new();
    two.file("a", Some("new one"), Some("old"));
    two.file("b", Some("cancel"), Some("old"));
    two.file("c", Some("new one"), Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    let b = two.right.join("b");
    // The new versions of c and b are in the Recycle Bin then.
    let undone = undo_until(&two, &outcome, || !b.exists());
    assert!(undone.aborted && undone.errors.is_empty(), "{undone:?}");
    assert_eq!(all(&two.right), ["a=new one", "b=old", "c=old"]);
    // What was undone can be done again.
    let redone = undo_until(&two, &undone, || false);
    assert!(redone.errors.is_empty(), "{redone:?}");
    assert_eq!(all(&two.right), ["a=new one", "b=cancel", "c=new one"]);
}

#[test]
fn cancelling_while_old_versions_come_back_leaves_no_gap() {
    let two = Two::new();
    let names: Vec<String> = (0..sync::ROUND_FILES).map(|n| format!("a{n}")).collect();
    for name in &names {
        two.file(name, Some("new one"), Some("old"));
    }
    let outcome = two.run(two.plan(TO_RIGHT));
    let is_old = |n: &String| fs::read_to_string(two.right.join(n)).is_ok_and(|t| t == "old");
    let undone = undo_until(&two, &outcome, || names.iter().any(is_old));
    assert!(undone.errors.is_empty(), "{undone:?}");
    assert!(names.iter().all(is_old));
}

#[cfg(windows)]
fn in_use(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let mut options = fs::OpenOptions::new();
    options.read(true).share_mode(FILE_SHARE_READ);
    options.open(path).unwrap()
}

#[cfg(windows)]
#[test]
fn the_new_version_comes_back_when_the_old_one_cannot() {
    let two = Two::new();
    two.file("a", Some("new one"), Some("old"));
    two.file("b", Some("new one"), Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    let physical = outcome.records.iter().find_map(|r| match r {
        OpRecord::Recycled { original, physical } if original.ends_with("a") => Some(physical),
        _ => None,
    });
    let file = in_use(physical.unwrap());
    let undone = undo_until(&two, &outcome, || false);
    drop(file);
    assert_eq!(undone.errors.len(), 1, "{undone:?}");
    assert_eq!(all(&two.right), ["a=new one", "b=old"]);
    let recycled = undone.records.iter();
    let recycled = recycled.filter(|r| matches!(r, OpRecord::Recycled { .. }));
    assert_eq!(recycled.count(), 1, "{undone:?}");
}

#[cfg(windows)]
#[test]
fn a_new_version_in_use_stays_alone() {
    let two = Two::new();
    two.file("a", Some("new one"), Some("old"));
    two.file("b", Some("new one"), Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    let file = in_use(&two.right.join("b"));
    let undone = undo_until(&two, &outcome, || false);
    drop(file);
    assert_eq!(undone.errors.len(), 1, "{undone:?}");
    // The old one stays in the Recycle Bin.
    assert_eq!(all(&two.right), ["a=old", "b=new one"]);
    assert_eq!(all(&two.bin).len(), 2);
}

#[test]
fn what_goes_along_with_its_folder_is_not_missing() {
    let two = Two::new();
    two.file("folder/file", None, Some("new one"));
    two.file("a", None, Some("new one"));
    let old = two.bin.join("0 a");
    write(&old, "old");
    let paths = ["a", "folder/file", "folder"].map(|n| two.right.join(n));
    let steps = vec![
        OpRequest::Delete {
            paths: paths.to_vec(),
            permanent: false,
        },
        OpRequest::Restore {
            items: vec![(old, two.right.join("a"))],
        },
    ];
    let handle = begin(OpRequest::Batch(steps), two.bin.clone());
    let outcome = handle.outcome.recv_timeout(PATIENCE).unwrap();
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(all(&two.right), ["a=old"]);
}

#[test]
fn other_spellings_of_a_name_are_the_same_file() {
    let two = Two::new();
    two.file("NAME.TXT", Some("new one"), None);
    two.file("name.txt", None, Some("old"));
    let outcome = two.run(two.plan(TO_RIGHT));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(all(&two.right), ["NAME.TXT=new one"]);
    for entry in fs::read_dir(&two.bin).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
    let handle = begin(invert(&outcome).unwrap(), two.bin.clone());
    let undone = handle.outcome.recv_timeout(PATIENCE).unwrap();
    assert_eq!(undone.errors.len(), 1, "{undone:?}");
    assert_eq!(all(&two.right), ["NAME.TXT=new one"]);
}

#[test]
fn a_mark_is_hidden_and_does_not_stay() {
    let two = Two::new();
    let mark = sync::Mark::in_folder(&two.left).unwrap();
    let entry = fs::read_dir(&two.left).unwrap().next().unwrap().unwrap();
    assert!(fx_core::compare::is_mark(&entry.file_name(), 0));
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        assert_eq!(entry.metadata().unwrap().file_attributes() & 2, 2);
    }
    #[cfg(not(windows))]
    assert!(entry.file_name().to_str().unwrap().starts_with('.'));
    drop(mark);
    assert!(all(&two.left).is_empty());
}

fn link(at: &Path, target: &Path) {
    #[cfg(windows)]
    super::safety_tests::junction(at, target);
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, at).unwrap();
}

/// Paths that do not show it, as with a share of this computer.
#[test]
fn folders_that_overlap_are_noticed() {
    for (source, target) in [
        ("right/inner", "right"),
        ("right", "right"),
        ("right", "right/inner"),
        ("right/inner/same", "right/inner"),
    ] {
        let two = Two::new();
        two.file("inner/same/file", None, Some("1"));
        two.file("surplus", None, Some("1"));
        let place = two.left.join("link");
        link(&place, &two.left.parent().unwrap().join(source));
        let target = two.left.parent().unwrap().join(target);
        let surplus = |path: PathBuf, contents| fx_core::ops::Surplus {
            missing: place.join("not there"),
            is_folder: path.is_dir(),
            path,
            contents,
        };
        let one = fx_core::ops::Contents {
            files: 1,
            folders: 0,
            bytes: 1,
            newest: 133_444_736_000_000_000,
        };
        let folder = fx_core::ops::Contents { folders: 2, ..one };
        let plan = SyncPlan {
            source: place.clone(),
            target,
            keep_old: true,
            recycle: vec![
                surplus(two.right.join("surplus"), one),
                surplus(two.right.join("inner"), folder),
            ],
            ..SyncPlan::default()
        };
        let before = all(&two.right);
        let outcome = two.run(plan);
        assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
        assert!(
            outcome.errors[0].message.contains("is inside"),
            "{outcome:?}"
        );
        assert_eq!(all(&two.right), before, "{source}");
    }
}

/// Further down in something that is superfluous.
#[test]
fn a_folder_that_contains_the_source_is_not_recycled() {
    let two = Two::new();
    two.file("surplus/deep/source/file", None, Some("1"));
    let mut plan = two.plan(MIRROR);
    // On a server, only the mark tells it.
    let surplus = &plan.recycle[0];
    let mark = sync::Mark::in_folder(&two.right.join("surplus/deep/source")).unwrap();
    assert!(!sync::is_as_before(surplus, Some(&mark)));
    drop(mark);
    assert!(sync::is_as_before(surplus, None));

    let place = two.left.join("link");
    link(&place, &two.right.join("surplus/deep/source"));
    plan.source = place;
    let before = all(&two.right);
    let outcome = two.run(plan);
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert!(outcome.errors[0].message.contains("is inside"));
    assert_eq!(all(&two.right), before);
}

/// Nothing can be created in the source, so only what is copied shows it.
#[test]
fn a_folder_that_contains_the_target_is_not_copied() {
    let two = Two::new();
    two.file("whole/deep/target/file", None, Some("1"));
    two.file("other/file", None, Some("1"));
    let target = two.right.join("whole/deep/target");
    let plan = SyncPlan {
        source: two.left.join("not there"),
        copies: vec![(
            target.clone(),
            vec![two.right.join("whole"), two.right.join("other")],
        )],
        target: target.clone(),
        ..SyncPlan::default()
    };
    let outcome = two.run(plan);
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert_eq!(outcome.errors[0].message, sync::CHANGED);
    assert_eq!(all(&target), ["file=1", "other/", "other/file=1"]);
}

#[test]
fn nothing_is_begun_without_enough_space() {
    let two = example();
    let mut plan = two.plan(MIRROR);
    plan.bytes = 1 << 60;
    // On another volume: copies within an APFS volume take no space.
    #[cfg(not(windows))]
    {
        plan.source = "/dev".into();
    }
    let before = all(&two.right);
    let outcome = two.run(plan);
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert!(outcome.errors[0].message.contains("free space"));
    assert_eq!(all(&two.right), before);
}

#[cfg(windows)]
#[test]
#[ignore = "uses the user's Recycle Bin"]
fn with_the_real_recycle_bin() {
    super::tests::allow_windows();
    let two = example();
    let before = all(&two.right);
    let outcome = super::tests::run(OpRequest::Sync(Box::new(two.plan(MIRROR))));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(all(&two.right), all(&two.left));
    let undone = super::tests::run(invert(&outcome).unwrap());
    let after = all(&two.right);
    // Undoing puts the copies in there. Nothing of this may stay.
    let rest = super::tests::bin_items_of(&two.right);
    let rescue = (rest.iter().enumerate()).map(|(i, p)| (p.clone(), two.bin.join(format!("{i}"))));
    super::tests::run(OpRequest::Restore {
        items: rescue.collect(),
    });
    assert!(super::tests::bin_items_of(&two.right).is_empty());
    assert!(undone.errors.is_empty(), "{undone:?}");
    assert_eq!(after, before);
}
