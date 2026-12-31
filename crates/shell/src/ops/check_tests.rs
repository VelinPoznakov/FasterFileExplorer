//! Comparing every copy with its original.
use super::fidelity::{set_attrs, set_times, tool};
use super::same::{SPOILING, Spoiling};
use super::tests::{PATIENCE, RIGHTS, STREAMS, copy, missing, mv, names, quiet, read, temp, write};
use super::*;
use fx_core::entry::ATTR_READONLY;
use fx_core::ops::Resolution;
use std::fs;
use std::time::Duration;

/// Replaces whatever is there.
fn checked(req: OpRequest) -> (OpOutcome, OpProgress) {
    let (progress, control) = (Arc::<Mutex<OpProgress>>::default(), Arc::default());
    let shared = Arc::new(Shared::new(progress.clone(), Arc::clone(&control), quiet()));
    let (tx, rx) = bounded(1);
    std::thread::spawn(move || {
        let mut engine = Engine::new(shared.clone(), 0, true);
        engine.check = true;
        engine.run(req);
        let _ = tx.send(shared.take_outcome());
    });
    let start = std::time::Instant::now();
    loop {
        if let Ok(out) = rx.recv_timeout(Duration::from_millis(2)) {
            let progress = progress.lock().clone();
            return (out, progress);
        }
        if let Some(question) = control.question() {
            control.answer(vec![Resolution::Replace; question.len()]);
        }
        assert!(start.elapsed() < PATIENCE, "hangs");
    }
}

#[test]
fn good_copies_pass() {
    let (_t, d) = temp();
    let source = d.join("source");
    write(&source.join("empty"), "");
    set_times(&write(&source.join("sub/small"), "small"), 500_000);
    set_attrs(&write(&source.join("read-only"), "fixed"), ATTR_READONLY);
    fs::write(source.join("medium"), vec![7; (3 << 20) + 5]).unwrap();
    fs::write(source.join("large"), vec![9; (70 << 20) + 5]).unwrap();
    if !missing(STREAMS) {
        fs::write(source.join("sub/small:more"), "stream").unwrap();
    }
    for moving in [false, true] {
        let into = d.join(format!("into{moving}"));
        write(&into.join("source/sub/small"), "old");
        let request = if moving { mv } else { copy };
        let (out, progress) = checked(request(&[&source], &into, false));
        assert!(out.errors.is_empty() && !out.aborted, "{out:?}");
        assert!(progress.done <= progress.total, "{progress:?}");
        assert_eq!(source.exists(), !moving);
        let there = into.join("source");
        assert_eq!(
            names(&there),
            ["empty", "large", "medium", "read-only", "sub"]
        );
        assert_eq!(names(&there.join("sub")), ["small"]);
        assert_eq!(read(there.join("sub/small")), "small");
        assert_eq!(
            fs::read(there.join("large")).unwrap(),
            vec![9; (70 << 20) + 5]
        );
        set_attrs(&there.join("read-only"), 0);
    }
}

/// Does something to every copy in `dir`, or to its original, before the two are compared.
struct Spoiled(PathBuf);

impl Spoiled {
    fn new(dir: &Path, how: Spoiling) -> Self {
        SPOILING.lock().push((dir.into(), how));
        Self(dir.into())
    }
}
impl Drop for Spoiled {
    fn drop(&mut self) {
        SPOILING.lock().retain(|(dir, _)| *dir != self.0);
    }
}

/// As if the drive had stored something else.
fn wrong_bit(copy: &Path, _: &Path) {
    let attrs = crate::places::attributes(copy).unwrap();
    set_attrs(copy, 0);
    let mut data = fs::read(copy).unwrap();
    *data.last_mut().unwrap() ^= 1;
    fs::write(copy, data).unwrap();
    set_attrs(copy, attrs);
}

fn somebody_writes(copy: &Path, original: &Path) {
    // Nobody should come across a copy that is not known to be good.
    assert_ne!(copy.file_name(), original.file_name());
    let mut data = fs::read(original).unwrap();
    data.extend(b"more");
    fs::write(original, data).unwrap();
}

#[test]
fn bad_copies_are_removed_and_originals_stay() {
    let (_t, d) = temp();
    let into = d.join("into");
    let _spoiled = Spoiled::new(&into, wrong_bit);
    let small = write(&d.join("small"), "small");
    let medium = d.join("medium");
    fs::write(&medium, vec![7; 2 << 20]).unwrap();
    let fixed = write(&d.join("read-only"), "fixed");
    set_attrs(&fixed, ATTR_READONLY);
    let replacing = write(&d.join("replacing"), "new");
    for request in [copy, mv] {
        write(&into.join("replacing"), "old");
        let sources: [&Path; 4] = [&small, &medium, &fixed, &replacing];
        let (out, _) = checked(request(&sources, &into, false));
        assert_eq!(out.errors.len(), 4, "{out:?}");
        assert!(
            out.errors
                .iter()
                .all(|e| e.message.contains("not the same"))
        );
        assert!(out.records.is_empty(), "{out:?}");
        assert_eq!(names(&into), ["replacing"]);
        assert_eq!(read(into.join("replacing")), "old");
        assert_eq!(
            (read(&small), read(&replacing)),
            ("small".into(), "new".into())
        );
        assert!(medium.exists() && fixed.exists());
    }
    set_attrs(&fixed, 0);
}

#[test]
fn a_file_that_somebody_writes_to_is_no_bad_copy() {
    let (_t, d) = temp();
    let into = d.join("into");
    fs::create_dir(&into).unwrap();
    let _spoiled = Spoiled::new(&into, somebody_writes);
    let log = write(&d.join("log"), "text");
    let (out, progress) = checked(copy(&[&log], &into, false));
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert!(out.errors[0].message.contains("was changed"), "{out:?}");
    assert_eq!(out.records.len(), 1, "{out:?}");
    assert_eq!((progress.done, progress.total), (8, 8));
    assert_eq!(
        (read(into.join("log")), read(&log)),
        ("text".into(), "textmore".into())
    );
    // An original only goes when there is a copy known to be good.
    fs::remove_file(into.join("log")).unwrap();
    let (out, _) = checked(mv(&[&log], &into, false));
    assert_eq!((out.errors.len(), out.records.len()), (1, 0), "{out:?}");
    assert!(names(&into).is_empty());
    assert_eq!(read(&log), "textmoremore");
}

/// Folders in which we may create files, but neither delete them nor change that.
#[test]
fn a_bad_copy_that_has_to_stay_is_not_said_to_be_gone() {
    if missing(RIGHTS) {
        return;
    }
    let (_t, d) = temp();
    let into = d.join("into");
    fs::create_dir(&into).unwrap();
    let rules = ["/deny", "*S-1-1-0:(OI)(CI)(DE,DC,WDAC)"];
    let path = into.to_str().unwrap();
    assert!(tool("icacls", &[path, rules[0], rules[1]]));
    let file = write(&d.join("file"), "text");
    let (good, _) = checked(copy(&[&file], &into, false));
    let spoiled = Spoiled::new(&into, wrong_bit);
    let other = write(&d.join("other"), "text");
    let (bad, _) = checked(copy(&[&other], &into, false));
    drop(spoiled);
    let found = names(&into);
    assert!(tool("icacls", &[path, "/reset", "/T"]));
    assert!(good.errors.is_empty(), "{good:?}");
    assert_eq!(read(into.join("file")), "text");
    assert_eq!(bad.errors.len(), 1, "{bad:?}");
    let is_gone = !found.contains(&"other".to_owned());
    assert_eq!(
        bad.errors[0].message.contains("was removed"),
        is_gone,
        "{bad:?}"
    );
    assert_eq!(found.len(), if is_gone { 1 } else { 2 }, "{found:?}");
}

/// Backups do that to files they have saved.
#[test]
fn a_bad_copy_stays_one_when_only_the_attributes_of_the_original_change() {
    fn how(copy: &Path, original: &Path) {
        wrong_bit(copy, original);
        set_attrs(original, 0x80);
    }
    let (_t, d) = temp();
    let into = d.join("into");
    let file = write(&d.join("file"), "new");
    write(&into.join("file"), "old");
    let _spoiled = Spoiled::new(&into, how);
    let (out, _) = checked(copy(&[&file], &into, false));
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert!(out.errors[0].message.contains("not the same"), "{out:?}");
    assert_eq!(
        (names(&into), read(into.join("file"))),
        (vec!["file".into()], "old".into())
    );
}
