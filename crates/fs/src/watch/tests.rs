use super::*;
use std::fs;

struct Probe {
    watcher: Option<DirWatcher>,
    events: Receiver<(Instant, WatchEvent)>,
}

fn watch(path: &Path) -> Probe {
    let (tx, events) = crossbeam_channel::unbounded();
    let watcher = DirWatcher::new(path, move |e| tx.send((Instant::now(), e)).unwrap()).unwrap();
    assert_eq!(watcher.path(), path);
    Probe {
        watcher: Some(watcher),
        events,
    }
}

impl Probe {
    fn next(&self) -> WatchEvent {
        self.events
            .recv_timeout(Duration::from_secs(5))
            .expect("an event")
            .1
    }
    /// All names until things are quiet.
    fn names(&self) -> HashSet<OsString> {
        let mut all = HashSet::new();
        while let Ok((_, e)) = self.events.recv_timeout(Duration::from_millis(400)) {
            match e {
                WatchEvent::Changed(names) => all.extend(names),
                other => panic!("unexpected {other:?}"),
            }
        }
        all
    }
    /// `Gone` must be the last event.
    fn expect_gone(&self) {
        while self.next() != WatchEvent::Gone {}
        assert!(
            self.events
                .recv_timeout(Duration::from_millis(300))
                .is_err()
        );
    }
}

fn set(names: &[&str]) -> HashSet<OsString> {
    names.iter().map(OsString::from).collect()
}

#[test]
fn reports_leaf_names() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir(t.path().join("sub")).unwrap();
    fs::write(t.path().join("old"), b"").unwrap();
    let p = watch(t.path());
    fs::write(t.path().join("ново.txt"), b"1").unwrap();
    fs::rename(t.path().join("old"), t.path().join("new")).unwrap();
    assert_eq!(p.names(), set(&["ново.txt", "old", "new"]));
    fs::remove_file(t.path().join("new")).unwrap();
    assert_eq!(p.names(), set(&["new"]));
    // Not recursive, but the folder itself is modified.
    fs::write(t.path().join("sub/deep"), b"1").unwrap();
    assert!(p.names().is_subset(&set(&["sub"])));
}

#[test]
fn coalesces_with_bounded_delay() {
    let t = tempfile::tempdir().unwrap();
    let p = watch(t.path());
    let start = Instant::now();
    let mut i = 0;
    while start.elapsed() < Duration::from_millis(1300) {
        fs::write(t.path().join(format!("f{}", i % 5)), b"x").unwrap();
        std::thread::sleep(Duration::from_millis(5));
        i += 1;
    }
    let (first, _) = p.events.recv().unwrap();
    assert!(
        first - start < Duration::from_millis(800),
        "{:?}",
        first - start
    );
    let rest = p.events.try_iter().count();
    assert!((1..=4).contains(&rest), "{rest}");
}

#[test]
fn nothing_is_lost_in_a_flood() {
    const COUNT: usize = 2000;
    let t = tempfile::tempdir().unwrap();
    let p = watch(t.path());
    for i in 0..COUNT {
        fs::write(
            t.path()
                .join(format!("a rather long file name to fill the buffer {i}")),
            b"",
        )
        .unwrap();
    }
    // Whether it overflows depends on the speed of the machine.
    let (mut overflow, mut names) = (false, HashSet::new());
    while let Ok((_, e)) = p.events.recv_timeout(Duration::from_millis(400)) {
        match e {
            WatchEvent::Changed(n) => names.extend(n),
            WatchEvent::Overflow => overflow = true,
            WatchEvent::Gone => panic!("gone"),
        }
    }
    assert!(overflow || names.len() == COUNT, "{}", names.len());
    fs::write(t.path().join("still alive"), b"").unwrap();
    assert_eq!(p.names(), set(&["still alive"]));
}

#[test]
fn many_names_become_overflow() {
    let mut pending = Pending::default();
    for i in 0..MAX_NAMES {
        pending.add(format!("{i}").into());
        pending.add("0".into());
    }
    assert!(!pending.overflow && pending.names.len() == MAX_NAMES);
    pending.add("one more".into());
    pending.add("and another".into());
    assert!(pending.due().is_some());
    assert_eq!(pending.take(), WatchEvent::Overflow);
    assert!(pending.due().is_none());
}

#[test]
fn gone_when_deleted() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("dir");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("f"), b"").unwrap();
    let p = watch(&dir);
    fs::remove_dir_all(&dir).unwrap();
    assert!(!dir.exists());
    p.expect_gone();
}

#[test]
fn gone_when_renamed_away() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("dir");
    fs::create_dir(&dir).unwrap();
    let p = watch(&dir);
    fs::rename(&dir, t.path().join("other")).unwrap();
    p.expect_gone();
}

#[test]
fn parents_can_be_renamed_and_deleted() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("a/b/c");
    fs::create_dir_all(&dir).unwrap();
    let p = watch(&dir);
    // Changes break the lock; it has to be taken again.
    for _ in 0..3 {
        fs::write(dir.join("x"), b"").unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::rename(t.path().join("a"), t.path().join("z")).unwrap();
    p.expect_gone();

    let p = watch(&t.path().join("z/b/c"));
    fs::remove_dir_all(t.path().join("z")).unwrap();
    p.expect_gone();
}

#[test]
fn survives_failed_deletion_and_replacement() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("dir");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("f"), b"").unwrap();
    let p = watch(&dir);
    assert!(fs::remove_dir(&dir).is_err(), "not empty");
    assert_eq!(p.next(), WatchEvent::Overflow);
    fs::write(dir.join("g"), b"").unwrap();
    assert_eq!(p.names(), set(&["g"]));
}

#[test]
fn drops_quickly_even_from_the_callback() {
    let t = tempfile::tempdir().unwrap();
    let mut p = watch(t.path());
    let start = Instant::now();
    p.watcher.take();
    assert!(
        start.elapsed() < Duration::from_millis(200),
        "{:?}",
        start.elapsed()
    );
    assert!(p.events.recv_timeout(Duration::from_millis(100)).is_err());

    let slot = Arc::new(parking_lot::Mutex::new(None::<DirWatcher>));
    let (tx, rx) = bounded(1);
    let inner = slot.clone();
    let w = DirWatcher::new(t.path(), move |_| {
        drop(inner.lock().take());
        let _ = tx.send(());
    });
    *slot.lock() = Some(w.unwrap());
    fs::write(t.path().join("x"), b"").unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn errors_on_bad_paths() {
    let t = tempfile::tempdir().unwrap();
    assert!(
        DirWatcher::new(&t.path().join("nope"), |_| {})
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    );
    let f = t.path().join("f");
    fs::write(&f, b"").unwrap();
    assert!(DirWatcher::new(&f, |_| {}).is_err_and(|e| e.kind() == io::ErrorKind::NotADirectory));
}

#[test]
fn statting_changed_files_does_not_cause_more_changes() {
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("log");
    let mut file = fs::File::create(&path).unwrap();
    let p = watch(t.path());
    file.write_all(b"hello").unwrap();
    let mut rounds = 0;
    while p.events.recv_timeout(Duration::from_millis(400)).is_ok() {
        assert_eq!(list::stat(&path).unwrap().size, 5);
        rounds += 1;
        assert!(rounds < 6, "endless loop");
    }
}

#[test]
fn name_parser() {
    let mut units: Vec<u16> = Vec::new();
    for (next, name) in [(20u16, "ab"), (0, "xyz")] {
        units.extend([next, 0, 1, 0, name.len() as u16 * 2, 0]);
        units.extend(name.encode_utf16());
        units.resize(units.len().next_multiple_of(2), 0);
        if next != 0 {
            units.resize(usize::from(next) / 2, 0);
        }
    }
    let words: Vec<u32> = units
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[a, b]| u32::from(a) | u32::from(b) << 16)
        .collect();
    assert_eq!(names(&words, words.len() * 4), ["ab", "xyz"]);
    assert!(names(&words, 10).is_empty());
    assert_eq!(names(&words, 24), ["ab"]);
    assert!(names(&[], 0).is_empty());
}
