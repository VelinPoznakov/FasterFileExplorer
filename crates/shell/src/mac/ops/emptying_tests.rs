//! Emptying a Trash in a temporary folder. The real one cannot be reached from here: see `Knobs::home`.
use super::emptying::list;
use super::safety_tests::interfering;
use super::tests::*;
use super::*;
use crate::types::Trash;
use fx_core::CancelToken;
use fx_core::ops::{TrashItem, TrashTimes};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::sync::Arc;
use std::time::Duration;

/// A home folder with a Trash, and things around it that must stay.
fn home() -> (tempfile::TempDir, PathBuf) {
    let (t, d) = temp();
    write(&d.join("Documents/precious.txt"), "precious");
    write(&d.join(".Trash/a.txt"), "12345");
    write(&d.join(".Trash/folder/sub/b.txt"), "123");
    write(&d.join(".Trash/folder/.hidden"), "1");
    write(&d.join(".Trash/.DS_Store"), "of the Finder");
    symlink(d.join("Documents"), d.join(".Trash/link")).unwrap();
    symlink("../../Documents", d.join(".Trash/folder/link")).unwrap();
    (t, d)
}

fn look(home: &Path) -> Trash {
    list(home, &CancelToken::new()).unwrap()
}

fn knobs(home: &Path) -> Knobs {
    Knobs {
        home: Some(home.to_owned()),
        ..Knobs::default()
    }
}

fn request(trash: Trash) -> OpRequest {
    OpRequest::EmptyTrash {
        items: trash.items,
        seen: trash.seen,
    }
}

/// As if all of this had been in the Trash when it was listed, so that only the place can stop a request.
pub fn seen_everywhere(root: &Path) -> Arc<TrashTimes> {
    let mut seen = TrashTimes::new();
    let mut left = vec![root.to_owned()];
    while let Some(path) = left.pop() {
        let facts = fs::symlink_metadata(&path).unwrap();
        seen.insert(facts.ino(), (facts.ctime(), facts.ctime_nsec()));
        if facts.is_dir() {
            left.extend(names(&path).iter().map(|n| path.join(n)));
        }
    }
    Arc::new(seen)
}

/// The clock of the file system has to move on.
fn pause() {
    std::thread::sleep(Duration::from_millis(30));
}

fn is_unhurt(home: &Path) {
    assert_eq!(text(&home.join("Documents/precious.txt")), "precious");
}

#[test]
fn everything_that_was_listed_goes_and_nothing_else() {
    let (_t, d) = home();
    let trash = look(&d);
    let names_of = |trash: &Trash| -> Vec<_> {
        let names = trash.items.iter().map(|i| i.path.file_name().unwrap());
        names.map(|n| n.to_str().unwrap().to_owned()).collect()
    };
    assert_eq!(names_of(&trash), ["a.txt", "folder", "link"]);
    let link = fs::symlink_metadata(d.join(".Trash/link")).unwrap().len();
    let deep = fs::symlink_metadata(d.join(".Trash/folder/link"))
        .unwrap()
        .len();
    assert_eq!(trash.bytes, 5 + 3 + 1 + link + deep);

    let outcome = run_with(request(trash), knobs(&d));
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(outcome.records.len(), 3);
    assert_eq!(names(&d.join(".Trash")), [".DS_Store"]);
    is_unhurt(&d);
    let trash = look(&d);
    assert!(trash.items.is_empty() && trash.bytes == 0);
}

#[test]
fn what_comes_later_stays() {
    let (_t, d) = home();
    write(&d.join("new.txt"), "new");
    write(&d.join("deep.txt"), "deep");
    write(&d.join("other.txt"), "other");
    let trash = look(&d);
    pause();
    // Another item, one with a name that was listed, and one inside of a listed folder.
    fs::rename(d.join("new.txt"), d.join(".Trash/new.txt")).unwrap();
    fs::rename(d.join("other.txt"), d.join(".Trash/a.txt")).unwrap();
    fs::rename(d.join("deep.txt"), d.join(".Trash/folder/sub/deep.txt")).unwrap();
    let outcome = run_with(request(trash), knobs(&d));
    assert_eq!(text(&d.join(".Trash/new.txt")), "new");
    assert_eq!(text(&d.join(".Trash/a.txt")), "other");
    assert_eq!(text(&d.join(".Trash/folder/sub/deep.txt")), "deep");
    assert_eq!(outcome.errors.len(), 2, "{outcome:?}");
    assert!(
        outcome
            .errors
            .iter()
            .all(|e| e.message.contains("after the question"))
    );
    is_unhurt(&d);
}

#[test]
fn what_has_changed_stays() {
    let (_t, d) = home();
    let trash = look(&d);
    pause();
    write(&d.join(".Trash/a.txt"), "changed");
    write(&d.join(".Trash/folder/sub/b.txt"), "changed");
    run_with(request(trash), knobs(&d));
    assert_eq!(text(&d.join(".Trash/a.txt")), "changed");
    assert_eq!(text(&d.join(".Trash/folder/sub/b.txt")), "changed");
    assert_eq!(names(&d.join(".Trash/folder")), ["sub"], "the rest is gone");
    is_unhurt(&d);
}

#[test]
fn items_elsewhere_are_refused() {
    let (_t, d) = home();
    write(&d.join(".Trash2/x"), "x");
    let number = |path: &Path| fs::symlink_metadata(path).map_or(0, |m| m.ino());
    let paths = [
        d.join("Documents/precious.txt"),
        d.join("Documents"),
        d.join(".Trash"),
        d.join(".Trash/.."),
        d.join(".Trash/../Documents"),
        d.join(".Trash/link/precious.txt"),
        d.join(".Trash/folder/sub"),
        d.join(".Trash/.DS_Store"),
        d.join(".Trash2/x"),
        d.clone(),
        "/".into(),
        "".into(),
        "a.txt".into(),
    ];
    let items = paths.map(|path| TrashItem {
        number: number(&path),
        path,
    });
    let before = super::tests::list(&d);
    let count = items.len();
    let request = OpRequest::EmptyTrash {
        items: items.into(),
        seen: seen_everywhere(&d),
    };
    let outcome = run_with(request, knobs(&d));
    assert_eq!(outcome.errors.len(), count, "{outcome:?}");
    assert!(outcome.records.is_empty());
    assert_eq!(super::tests::list(&d), before);
}

/// A Trash that leads somewhere else would lose what is there.
#[test]
fn a_link_in_its_place_is_refused() {
    let (_t, d) = home();
    let trash = look(&d);
    fs::rename(d.join(".Trash"), d.join("aside")).unwrap();
    symlink(d.join("aside"), d.join(".Trash")).unwrap();
    assert!(list(&d, &CancelToken::new()).is_err());
    let before = super::tests::list(&d);
    let outcome = run_with(request(trash), knobs(&d));
    assert!(!outcome.errors.is_empty() && outcome.records.is_empty());
    assert_eq!(super::tests::list(&d), before);
}

/// Exchanged by a link after it was looked at.
#[test]
fn links_that_appear_later_are_not_followed() {
    let (_t, d) = home();
    let (folder, documents) = (d.join(".Trash/folder"), d.join("Documents"));
    let trash = look(&d);
    let hook = interfering(knobs(&d), Moment::Deleting, "b.txt", {
        let folder = folder.clone();
        move || {
            if fs::rename(&folder, folder.with_file_name("moved")).is_ok() {
                symlink(&documents, &folder).unwrap();
            }
            None
        }
    });
    run_with(request(trash), hook);
    is_unhurt(&d);
}

/// Without the right to look at everything, nobody can say what would be lost.
#[test]
fn what_cannot_be_looked_at_is_left_to_the_finder() {
    let (_t, d) = home();
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let cancel = CancelToken::new();
    for path in [d.join(".Trash"), d.join(".Trash/folder/sub")] {
        mode(&path, 0o000);
        let result = list(&d, &cancel);
        mode(&path, 0o700);
        let error = result.unwrap_err();
        assert!(error.contains("only the Finder"), "{error}");
        let is_all = path.ends_with(".Trash");
        assert_eq!(error.contains("Full Disk Access"), is_all, "{error}");
    }
    // There is no Trash yet.
    let (_t, empty) = temp();
    assert!(look(&empty).items.is_empty());
    let nothing = request(look(&d));
    assert!(!run_with(nothing, knobs(&empty)).errors.is_empty());
    is_unhurt(&d);
}

/// Of the person whose Mac this is. Only our own rule stands between this request and their Trash, so it names nothing.
#[test]
fn tests_have_no_trash_of_their_own() {
    let request = OpRequest::EmptyTrash {
        items: Vec::new(),
        seen: Arc::default(),
    };
    assert_eq!(run(request).errors.len(), 1);
}

#[test]
fn locked_items_and_cancelling() {
    let (_t, d) = home();
    lock(&d.join(".Trash/a.txt"), true);
    let outcome = run_with(request(look(&d)), knobs(&d));
    lock(&d.join(".Trash/a.txt"), false);
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert_eq!(outcome.errors[0].message, LOCKED);
    assert_eq!(names(&d.join(".Trash")), [".DS_Store", "a.txt"]);
    let stopped = CancelToken::new();
    stopped.cancel();
    assert!(list(&d, &stopped).is_err());
    is_unhurt(&d);
}

/// The times come from the disk, and their order says nothing.
#[test]
fn an_older_time_is_a_change_as_well() {
    let (_t, d) = home();
    let trash = look(&d);
    let mut seen = TrashTimes::clone(&trash.seen);
    let number = fs::metadata(d.join(".Trash/folder/sub")).unwrap().ino();
    seen.get_mut(&number).unwrap().0 += 1000;
    let request = OpRequest::EmptyTrash {
        items: trash.items,
        seen: Arc::new(seen),
    };
    let outcome = run_with(request, knobs(&d));
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
    assert_eq!(text(&d.join(".Trash/folder/sub/b.txt")), "123");
    assert_eq!(names(&d.join(".Trash")), [".DS_Store", "folder"]);
}
