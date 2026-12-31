//! With index files for a temporary folder instead of a whole drive.
use super::*;
use crate::testing::junction;
use fx_core::CancelToken;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: Arc<Store>,
}

/// Path below the root, attributes, size, last change, creation.
type Seen = BTreeMap<String, (u32, u64, u64, u64)>;

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        let store = Arc::new(Store::new(temp.path().join("index")));
        fs::create_dir(&store.dir).unwrap();
        Self {
            _temp: temp,
            root,
            store,
        }
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn snapshot(&self) -> Option<Snapshot> {
        let place = locate(&self.root).unwrap();
        self.store.snapshot(place.volume, &self.root)
    }

    /// Like the keeper.
    fn build(&self, anew: bool) -> Origin {
        let known = self.snapshot().filter(|_| !anew);
        let turn = self.store.turn().unwrap();
        let origin = self
            .store
            .build(
                &self.root,
                known.as_ref(),
                false,
                &CancelToken::new(),
                &turn,
            )
            .unwrap();
        drop(known);
        self.store.tidy(&origin);
        origin
    }

    /// Everything below `root`, and how many folders were not read from the drive.
    fn walk(&self, known: &Known, at: Option<At>) -> (Seen, usize) {
        let mut seen = Seen::new();
        let mut from_index = 0;
        let mut waiting = vec![(self.root.clone(), at)];
        let mut buffers = Buffers::new();
        while let Some((dir, at)) = waiting.pop() {
            known
                .enumerate(&dir, at, &mut buffers, &|| false, &mut |chunk| {
                    from_index += usize::from(matches!(chunk, Chunk::Known(_)));
                    for item in chunk {
                        let path = list::child(&dir, &item.os_name());
                        let name = path.strip_prefix(&self.root).unwrap().display().to_string();
                        // Folders change with everything in them, but nobody writes that into their listing at once.
                        let (attrs, modified) = (item.attrs, item.modified);
                        let modified = if item.is_dir() { 0 } else { modified };
                        seen.insert(name, (attrs, item.size, modified, item.created));
                        if item.is_dir() && !item.is_link() {
                            waiting.push((path, known.child(at, &item)));
                        }
                    }
                })
                .unwrap();
        }
        (seen, from_index)
    }

    /// Compare with the drive. Returns how many folders came from the index.
    fn check(&self) -> usize {
        let roots = [self.root.clone()];
        let (known, places) = Known::below_with(Some(&self.store), &roots, true);
        let (seen, from_index) = self.walk(&known, places[0]);
        let (truth, none) = self.walk(&Known::default(), None);
        assert_eq!(seen, truth);
        assert_eq!(none, 0);
        from_index
    }
}

#[test]
fn unchanged_folders_come_from_the_index() {
    let f = Fixture::new();
    f.write("a/one.txt", "1");
    f.write("a/b/two.txt", "22");
    f.write("c/Три.txt", "333");
    junction(&f.root.join("c/loop"), &f.root);
    assert_eq!(f.check(), 0, "there is none yet");
    f.build(false);
    assert_eq!(f.check(), 4);
    // Another program finds it as well.
    let other = Arc::new(Store::new(f.store.dir.clone()));
    let (known, places) = Known::below_with(Some(&other), &[f.root.join("a")], true);
    assert!(
        known.snapshots[0]
            .get()
            .unwrap()
            .listing(places[0].unwrap().folder, &mut Vec::new())
            .is_some()
    );
}

#[test]
fn a_tree_of_sizes_is_the_same_with_and_without_the_index() {
    use crate::usage::{Item, Progress, ROOT, scan, scan_in};
    let f = Fixture::new();
    f.write("a/one.txt", "1");
    f.write("a/b/two.txt", "22");
    f.write("c/Три.txt", "333");
    junction(&f.root.join("c/loop"), &f.root);
    f.build(false);
    f.write("a/b/new.txt", "4444");
    let cancel = CancelToken::new();
    let mut from_index = 0;
    let known = |roots: &[PathBuf]| {
        let (known, places) = Known::below_with(Some(&f.store), roots, true);
        from_index = f.walk(&known, places[0]).1;
        (known, places)
    };
    let with = scan_in(known, &f.root, &Progress::default(), &cancel).unwrap();
    assert_eq!(from_index, 3, "all but the changed folder");
    let without = scan(&f.root, &Progress::default(), &cancel).unwrap();
    assert_eq!(with.total(ROOT), without.total(ROOT));
    assert_eq!(with.total(ROOT).bytes, 10);
    for name in ["a", "a/b", "a/b/new.txt", "c/Три.txt"] {
        let path = f.root.join(name);
        let item = with.find(&path).unwrap();
        assert_eq!(with.path(item), Some(path.clone()));
        assert_eq!(
            with.bytes(item),
            without.bytes(without.find(&path).unwrap())
        );
        assert_eq!(matches!(item, Item::File { .. }), path.is_file());
    }
}

/// NTFS may bring the size of an open file up to date without telling. Here the index is not told at all.
#[test]
fn searches_show_what_is_on_the_drive_even_if_the_index_is_wrong() {
    use fx_core::query::Query;
    let f = Fixture::new();
    for name in ["a/hit", "a/deeper/other", "b/other"] {
        f.write(name, "x");
    }
    f.build(false);
    let roots = [f.root.clone()];
    let (known, places) = Known::below_with(Some(&f.store), &roots, true);
    f.write("a/hit", "much longer");
    f.write("a/second hit", "new");
    let opts = crate::search::SearchOptions {
        include_hidden: false,
        include_system: false,
        max_results: 100,
    };
    let found = Mutex::new(Vec::new());
    let stats = crate::search::search_in(
        |_, _| (known, places),
        |_, _| None,
        &roots,
        &Query::parse("hit", 0, 0),
        opts,
        &CancelToken::new(),
        &Default::default(),
        &|batch| found.lock().extend(batch),
    );
    let mut found = found.into_inner();
    found.sort_by_key(|e| e.size);
    let found: Vec<_> = found.iter().map(|e| (&*e.name, e.size)).collect();
    assert_eq!(found, [("second hit", 3), ("hit", 11)]);
    // Each one once: a, b, deeper, two hits, two others.
    assert_eq!((stats.matched, stats.scanned), (2, 7));
}

/// The date of a folder changes with what is in it, and the list of changes says nothing about that.
#[test]
fn searches_for_dates_find_folders() {
    use fx_core::query::Query;
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    f.write("old/x", "x");
    f.write("older/x", "x");
    for name in ["old", "older"] {
        let mut folder = fs::OpenOptions::new();
        let folder = folder
            .access_mode(0x100)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0);
        let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1 << 30);
        let folder = folder.open(f.root.join(name)).unwrap();
        let times = fs::FileTimes::new().set_modified(time);
        folder.set_times(times).unwrap();
    }
    f.build(false);
    let find = |query: &str| {
        let roots = [f.root.clone()];
        let (known, places) = Known::below_with(Some(&f.store), &roots, true);
        let opts = crate::search::SearchOptions {
            include_hidden: false,
            include_system: false,
            max_results: 100,
        };
        let found = Mutex::new(Vec::new());
        crate::search::search_in(
            |_, _| (known, places),
            |_, _| None,
            &roots,
            &Query::parse(query, fx_core::format::now_filetime(), 0),
            opts,
            &CancelToken::new(),
            &Default::default(),
            &|batch| found.lock().extend(batch),
        );
        let mut names: Vec<_> = found
            .into_inner()
            .iter()
            .map(|e| e.name.to_string())
            .collect();
        names.sort_unstable();
        names
    };
    assert_eq!(find("date:2004 is:folder"), ["old", "older"]);
    assert!(find("-date:2004 is:folder").is_empty());
    f.write("old/new", "x");
    // As the date was set by hand, Windows itself shows the new one only after this.
    assert_eq!(fs::read_dir(f.root.join("old")).unwrap().count(), 2);
    for _ in 0..2 {
        assert_eq!(find("date:2004 is:folder"), ["older"]);
        assert_eq!(find("-date:2004 is:folder"), ["old"]);
        assert_eq!(find("-date:2004 is:folder ol"), ["old"]);
        // Takes over what is known about the folder that both are in.
        f.build(false);
    }
}

#[test]
fn every_kind_of_change_is_seen() {
    let f = Fixture::new();
    for name in ["a/1", "a/2", "b/c/d/3", "b/c/4", "e/5", "gone/6", "g/7"] {
        f.write(name, "text");
    }
    f.build(false);
    assert_eq!(f.check(), 8);
    type Change<'a> = (&'a str, &'a dyn Fn(&Path));
    let changes: &[Change] = &[
        ("write", &|r| {
            fs::write(r.join("a/1"), "longer text").unwrap()
        }),
        ("create", &|r| fs::write(r.join("b/c/d/new"), "x").unwrap()),
        ("delete", &|r| fs::remove_file(r.join("a/2")).unwrap()),
        ("rename", &|r| {
            fs::rename(r.join("e/5"), r.join("e/six")).unwrap()
        }),
        ("rename a folder", &|r| {
            fs::rename(r.join("b"), r.join("bb")).unwrap()
        }),
        ("move a folder", &|r| {
            fs::rename(r.join("bb/c"), r.join("a/c")).unwrap()
        }),
        ("delete a tree", &|r| {
            fs::remove_dir_all(r.join("gone")).unwrap()
        }),
        ("the same name again", &|r| {
            fs::create_dir(r.join("gone")).unwrap();
            fs::write(r.join("gone/other"), "1").unwrap();
        }),
        ("swap", &|r| {
            fs::rename(r.join("e"), r.join("x")).unwrap();
            fs::rename(r.join("g"), r.join("e")).unwrap();
            fs::rename(r.join("x"), r.join("g")).unwrap();
        }),
        ("attributes", &|r| {
            let path = r.join("a/1");
            let mut p = fs::metadata(&path).unwrap().permissions();
            p.set_readonly(true);
            fs::set_permissions(&path, p).unwrap();
        }),
        ("append", &|r| {
            let file = fs::OpenOptions::new()
                .append(true)
                .open(r.join("gone/other"));
            file.unwrap().write_all(b"more").unwrap();
        }),
    ];
    for (what, change) in changes {
        println!("{what}");
        change(&f.root);
        let before = f.check();
        f.build(false);
        assert!(f.check() > before, "{what}");
    }
    let mut p = fs::metadata(f.root.join("a/1")).unwrap().permissions();
    #[expect(clippy::permissions_set_readonly_false, reason = "Windows")]
    p.set_readonly(false);
    fs::set_permissions(f.root.join("a/1"), p).unwrap();
}

/// A moved folder keeps its number, so what is known about everything in it stays good.
#[test]
fn moving_a_folder_costs_little() {
    let f = Fixture::new();
    for i in 0..30 {
        f.write(&format!("big/{i}/file"), "x");
    }
    f.write("to/x", "x");
    f.build(false);
    fs::rename(f.root.join("big"), f.root.join("to/large")).unwrap();
    // The root, `to` and the moved folder itself.
    assert_eq!(f.check(), 30);
}

/// Between the listing of its parent and its own, another folder can take the place of a folder without being changed.
#[test]
fn a_listing_is_filed_under_the_right_folder() {
    let f = Fixture::new();
    f.write("a/x", "x");
    f.write("b/y", "y");
    let count = |folder: &str, id: &str| {
        let id = locate(&f.root.join(id)).unwrap().id;
        let mut found = 0;
        list::enumerate_with(
            &f.root.join(folder),
            Ids::Of(id),
            &mut DirBuffer::new(),
            &|| false,
            &mut |chunk| found += chunk.count(),
        )
        .map(|()| found)
        .ok()
    };
    assert_eq!(count("a", "a"), Some(1));
    assert_eq!(count("a", "b"), None);
}

/// While a file is open, its size can change without any news.
#[test]
fn folders_with_open_files_are_read() {
    let f = Fixture::new();
    f.write("quiet/x", "x");
    f.write("busy/y", "x");
    let mut log = fs::File::create(f.root.join("busy/log")).unwrap();
    log.write_all(b"1").unwrap();
    f.build(false);
    assert_eq!(f.check(), 2, "the root and the quiet one");
    log.write_all(b"2").unwrap();
    log.sync_all().unwrap();
    assert_eq!(f.check(), 2);
    // The next file knows about it as well.
    f.build(false);
    assert_eq!(f.check(), 2);
    drop(log);
    f.check();
    f.build(false);
    assert_eq!(f.check(), 3);
}

#[test]
fn a_new_file_replaces_the_old_one() {
    let f = Fixture::new();
    f.write("a/x", "x");
    let first = f.build(false);
    f.check();
    f.write("a/y", "x");
    let second = f.build(false);
    assert_ne!(first, second);
    let files: Vec<_> = fs::read_dir(&f.store.dir).unwrap().flatten().collect();
    let count = |ext| files.iter().filter(|e| e.path().extension() == ext).count();
    assert_eq!(count(Some("index".as_ref())), 1);
    assert_eq!(count(Some("changes".as_ref())), 1);
    assert!(!f.store.dir.join("unfinished").exists());
    // Nothing is taken over when everything is to be read.
    let begun = |f: &Fixture| f.snapshot().unwrap().index.origin.begun;
    let before = begun(&f);
    f.build(false);
    assert_eq!(begun(&f), before);
    f.build(true);
    assert!(begun(&f) > before);
    assert_eq!(f.check(), 2);
    forget(&f.store.dir);
    let left = Store::new(f.store.dir.clone());
    drop(f.store.volumes.lock().drain());
    forget(&f.store.dir);
    assert!(left.files(locate(&f.root).unwrap().volume).is_empty());
}

#[test]
fn nothing_is_used_that_does_not_connect() {
    let f = Fixture::new();
    f.write("a/x", "x");
    let origin = f.build(false);
    let marks = f.snapshot().unwrap().changes.marks(&origin);
    let journal = Journal::open(&f.root).unwrap();
    let listings = f.store.path(&origin, LISTINGS);
    let changes = f.store.path(&origin, MARKS);
    let check = |what: &str, origin: Origin, marks: &Marks, good: bool| {
        f.store.volumes.lock().clear();
        let writer = file::Writer::new(fs::File::create(&listings).unwrap()).unwrap();
        writer.finish(origin).unwrap();
        fs::write(&changes, marks.to_bytes()).unwrap();
        assert_eq!(f.snapshot().is_some(), good, "{what}");
    };
    let with = |change: &dyn Fn(&mut Origin)| {
        let mut other = origin;
        change(&mut other);
        other
    };
    check("as it is", origin, &marks, true);
    check("list replaced", with(&|o| o.journal ^= 1), &marks, false);
    check("other drive", with(&|o| o.volume ^= 1), &marks, false);
    check("other rights", with(&|o| o.elevated ^= true), &marks, false);
    check("other file", with(&|o| o.written ^= 1), &marks, false);
    for next in [journal.first - 8, i64::MAX, -1] {
        let marks = Marks {
            next,
            ..marks.clone()
        };
        check("does not reach", origin, &marks, false);
    }
    check("again", origin, &marks, true);
    f.store.volumes.lock().clear();
    fs::remove_file(&changes).unwrap();
    assert!(f.snapshot().is_none(), "nobody knows what has changed");
}

/// What has changed until the small file was written is in there, and the rest is in the list of the drive.
#[test]
fn the_next_start_knows_what_has_changed() {
    let f = Fixture::new();
    for name in ["a/x", "b/x", "c/x"] {
        f.write(name, "x");
    }
    let origin = f.build(false);
    f.write("a/x", "longer");
    let known = f.snapshot().unwrap();
    let turn = f.store.turn().unwrap();
    f.store.save(&origin, &known.changes, &turn).unwrap();
    f.write("b/x", "longer");
    drop(known);
    f.store.volumes.lock().clear();
    assert_eq!(f.check(), 2, "the root and c");
    let known = f.snapshot().unwrap();
    assert_eq!(known.index.origin, origin);
}

/// Another window has written a new file.
#[test]
fn the_latest_file_is_used() {
    let f = Fixture::new();
    f.write("a/x", "x");
    f.build(false);
    f.check();
    let other = Fixture {
        _temp: tempfile::tempdir().unwrap(),
        root: f.root.clone(),
        store: Arc::new(Store::new(f.store.dir.clone())),
    };
    f.write("a/y", "x");
    assert_eq!(f.check(), 1);
    let origin = other.build(false);
    assert_eq!(f.check(), 2);
    assert_eq!(f.snapshot().unwrap().index.origin, origin);
}

#[test]
fn a_cancelled_build_leaves_nothing() {
    let f = Fixture::new();
    f.write("a/x", "x");
    let cancel = CancelToken::new();
    cancel.cancel();
    let turn = f.store.turn().unwrap();
    assert!(f.store.build(&f.root, None, false, &cancel, &turn).is_err());
    assert!(f.store.turn().is_none(), "one at a time");
    drop(turn);
    assert!(f.store.turn().is_some());
    let names: Vec<_> = fs::read_dir(&f.store.dir).unwrap().flatten().collect();
    assert_eq!(names.len(), 1, "only the lock: {names:?}");
}

#[test]
fn a_build_waits_while_files_are_being_moved() {
    let f = Fixture::new();
    f.write("a/b/x", "x");
    let pause = pause();
    std::thread::scope(|scope| {
        let build = scope.spawn(|| f.build(false));
        while !f.store.dir.join("unfinished").exists() && !build.is_finished() {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!build.is_finished());
        fs::rename(f.root.join("a"), f.root.join("c")).unwrap();
        drop(pause);
    });
    assert_eq!(f.check(), 1, "the root and the renamed one have changed");
}

/// Files come, go and move while index files are written: what is found afterwards is always the truth.
#[test]
fn changes_during_a_build_are_not_lost() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let f = Fixture::new();
    for i in 0..60 {
        f.write(&format!("{}/{i}/file", i % 6), "x");
    }
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut n = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let (from, to) = (n % 60, (n * 7 + 1) % 60);
                let dir = |i: usize| f.root.join(format!("{}/{i}", i % 6));
                let _ = fs::write(dir(from).join(format!("n{}", n % 9)), "x".repeat(n % 50));
                let _ = fs::rename(dir(from).join("file"), dir(to).join("file"));
                let _ = fs::remove_file(dir(to).join(format!("n{}", (n + 4) % 9)));
                let (a, b) = (f.root.join(format!("{}", n % 6)), f.root.join("away"));
                if n.is_multiple_of(5) && fs::rename(&a, &b).is_ok() {
                    let _ = fs::rename(&b, &a);
                }
                n += 1;
            }
            n
        });
        for _ in 0..15 {
            f.build(false);
        }
        stop.store(true, Ordering::Relaxed);
        assert!(writer.join().unwrap() > 50);
    });
    f.check();
    f.build(false);
    assert_eq!(f.check(), 67);
}

/// `FFE_INDEX`: folder with index files for drive C.
#[test]
#[ignore = "benchmark"]
fn bench_real_drive() {
    use std::time::Instant;
    let root = PathBuf::from("C:\\");
    let store = Arc::new(Store::new(std::env::var_os("FFE_INDEX").unwrap().into()));
    let place = locate(&root).unwrap();
    for _ in 0..3 {
        let t = Instant::now();
        let s = store.snapshot(place.volume, &root);
        println!("snapshot {:?}", t.elapsed());
        let Some(s) = s else { continue };
        println!(
            "{} folders, {} changed, {} busy",
            s.index.folders(),
            s.changes.changed.len(),
            s.busy.len()
        );
        let root = s.listing(place.id, &mut Vec::new()).is_some();
        println!("root known: {root}");
    }
}
