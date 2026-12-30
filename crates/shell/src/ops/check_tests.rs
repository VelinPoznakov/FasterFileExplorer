//! Comparing every copy with its original.
use super::fidelity::{set_attrs, set_times};
use super::same::BAD_DRIVE;
use super::tests::{PATIENCE, STREAMS, copy, missing, mv, names, quiet, read, temp, write};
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

#[test]
fn bad_copies_are_removed_and_originals_stay() {
    let (_t, d) = temp();
    let into = d.join("into");
    *BAD_DRIVE.lock() = Some(into.clone());
    let small = write(&d.join("small"), "small");
    let medium = d.join("medium");
    fs::write(&medium, vec![7; 2 << 20]).unwrap();
    let replacing = write(&d.join("replacing"), "new");
    for request in [copy, mv] {
        write(&into.join("replacing"), "old");
        let (out, _) = checked(request(&[&small, &medium, &replacing], &into, false));
        assert_eq!(out.errors.len(), 3, "{out:?}");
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
        assert!(medium.exists());
    }
    *BAD_DRIVE.lock() = None;
}
