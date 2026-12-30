//! Changing things: rename, create, delete, drag & drop, archives, search, live refresh. Only touches temporary folders.
mod panes_common;
use eframe::egui::{Key, Modifiers, PointerButton, pos2, vec2};
use egui_kittest::kittest::Queryable;
use fx_app::Action;
use fx_app::state::LoadState;
use fx_core::Location;
use fx_core::settings::Settings;
use fx_core::view::ViewMode;
use panes_common::*;
use std::fs;
use std::time::Duration;

const NONE: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::COMMAND;
const SHIFT: Modifiers = Modifiers::SHIFT;

/// Replace the selected part of the open rename box.
fn retype(t: &mut T, text: &str) {
    t.steps(2);
    t.type_text(text);
}

#[test]
fn rename_with_f2() {
    let dir = folder(&["old.txt", "other.txt"]);
    let mut t = T::open(dir.path());
    t.click("old.txt", NONE);
    t.act(Action::Rename);
    // Only the stem is selected.
    retype(&mut t, "new");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("new name", |a| names(a.pane()).contains(&"new.txt".into()));
    assert!(dir.path().join("new.txt").exists() && !dir.path().join("old.txt").exists());
    assert_eq!(t.selected(), ["new.txt"], "still selected");
    t.act(Action::Undo);
    t.idle();
    t.wait("old name", |a| names(a.pane()) == ["old.txt", "other.txt"]);
    assert_eq!(t.selected(), ["old.txt"]);
    t.act(Action::Redo);
    t.idle();
    t.wait("redone", |a| names(a.pane()).contains(&"new.txt".into()));
    // Only the case.
    t.act(Action::Rename);
    retype(&mut t, "NEW");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("new case", |a| names(a.pane()).contains(&"NEW.txt".into()));
}

#[test]
fn rename_is_checked_and_can_be_cancelled() {
    let dir = folder(&["a.txt", "b.txt", "c.txt"]);
    let mut t = T::open(dir.path());
    t.click("a.txt", NONE);
    t.act(Action::Rename);
    retype(&mut t, "b");
    t.key(Key::Enter, NONE);
    t.steps(5);
    assert!(
        dir.path().join("a.txt").exists(),
        "the name is taken: nothing happens"
    );
    t.key(Key::A, CTRL);
    t.type_text("x?");
    t.key(Key::Enter, NONE);
    t.key(Key::Escape, NONE);
    t.steps(5);
    assert_eq!(t.names(), ["a.txt", "b.txt", "c.txt"]);
    // Clicking elsewhere commits.
    t.act(Action::Rename);
    retype(&mut t, "z");
    t.click("c.txt", NONE);
    t.idle();
    t.wait("renamed", |a| {
        names(a.pane()) == ["b.txt", "c.txt", "z.txt"]
    });
    assert_eq!(t.selected(), ["c.txt"], "the click counts as well");
    // Tab goes on with the next item.
    t.click("b.txt", NONE);
    t.act(Action::Rename);
    retype(&mut t, "b1");
    t.key(Key::Tab, NONE);
    retype(&mut t, "c1");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("both", |a| names(a.pane()) == ["b1.txt", "c1.txt", "z.txt"]);
}

#[test]
fn losing_the_known_extension_takes_a_second_yes() {
    let dir = folder(&["a.jpg", "b.txt", "v1.2"]);
    let mut t = T::open(dir.path());
    let rename = |t: &mut T, from: &str, to: &str| {
        t.click(from, NONE);
        t.act(Action::Rename);
        t.steps(2);
        t.key(Key::A, CTRL);
        t.type_text(to);
    };
    let asks = |t: &T| t.h.query_by_label_contains("Press Enter again").is_some();
    rename(&mut t, "a.jpg", "a.png");
    assert!(!asks(&t), "not while typing");
    t.key(Key::Enter, NONE);
    t.steps(5);
    assert!(asks(&t) && dir.path().join("a.jpg").exists());
    // Another name is another question.
    t.key(Key::Backspace, NONE);
    t.steps(2);
    assert!(!asks(&t));
    t.key(Key::Enter, NONE);
    t.steps(5);
    assert!(asks(&t) && dir.path().join("a.jpg").exists());
    t.key(Key::Escape, NONE);
    t.steps(5);
    assert!(!asks(&t));
    assert_eq!(t.names(), ["a.jpg", "b.txt", "v1.2"]);
    // Clicking elsewhere, twice.
    rename(&mut t, "a.jpg", "a");
    t.click("b.txt", NONE);
    t.steps(5);
    assert!(asks(&t) && dir.path().join("a.jpg").exists());
    t.click("b.txt", NONE);
    t.idle();
    t.wait("renamed", |a| names(a.pane()) == ["a", "b.txt", "v1.2"]);
    // Tab goes on only after the second time.
    rename(&mut t, "b.txt", "b.md");
    t.key(Key::Tab, NONE);
    t.steps(5);
    assert!(asks(&t));
    t.key(Key::Tab, NONE);
    t.idle();
    t.wait("renamed", |a| names(a.pane()) == ["a", "b.md", "v1.2"]);
    t.key(Key::Escape, NONE);
    // Nothing to ask about here.
    rename(&mut t, "v1.2", "v1.3");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("renamed", |a| names(a.pane()) == ["a", "b.md", "v1.3"]);
}

#[test]
fn slow_second_click_renames_but_double_click_does_not() {
    let dir = folder(&["name.zzz", "sub/"]);
    let mut t = T::open(dir.path());
    t.click("name.zzz", NONE);
    t.click("name.zzz", NONE);
    t.steps(40);
    retype(&mut t, "slow");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("renamed", |a| names(a.pane()).contains(&"slow.zzz".into()));
    t.click("sub", NONE);
    t.double_click("sub");
    t.ready();
    assert_eq!(*t.pane().location(), loc(dir.path().join("sub")));
}

#[test]
fn new_folder_is_selected_and_renamed() {
    let dir = folder(&["New folder/", "zebra.txt"]);
    let mut t = T::open(dir.path());
    t.act(Action::NewFolder);
    t.idle();
    t.wait("new folder", |a| a.pane().selection.len() == 1);
    assert_eq!(t.selected(), ["New folder (2)"]);
    retype(&mut t, "Mine");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("renamed", |a| names(a.pane()).contains(&"Mine".into()));
    assert!(dir.path().join("Mine").is_dir());
    assert_eq!(t.selected(), ["Mine"]);
    t.act(Action::NewFile("Note.txt".into()));
    t.idle();
    t.wait("file", |a| names(a.pane()).contains(&"Note.txt".into()));
    t.key(Key::Escape, NONE);
    assert!(dir.path().join("Note.txt").is_file());
}

#[test]
fn delete_and_undo() {
    let dir = folder(&["keep.txt", "fx-test-recycled.txt", "z.txt"]);
    let mut t = T::open(dir.path());
    t.click("fx-test-recycled.txt", NONE);
    t.key(Key::Delete, NONE);
    t.steps(2);
    t.idle();
    t.wait("gone", |a| names(a.pane()) == ["keep.txt", "z.txt"]);
    assert!(!dir.path().join("fx-test-recycled.txt").exists());
    assert_eq!(
        t.focus().as_deref(),
        Some("keep.txt"),
        "focus goes to a neighbour"
    );
    // Restoring takes the file out of the Recycle Bin again.
    t.act(Action::Undo);
    t.idle();
    t.wait("back", |a| names(a.pane()).len() == 3);
    assert_eq!(
        fs::read_to_string(dir.path().join("fx-test-recycled.txt")).unwrap(),
        "fx-test-recycled.txt"
    );
    assert_eq!(t.selected(), ["fx-test-recycled.txt"]);
}

#[test]
fn deletion_asks_when_it_should() {
    let dir = folder(&["a.txt"]);
    let mut t = T::with(
        loc(dir.path()),
        Settings {
            confirm_recycle: true,
            ..Default::default()
        },
    );
    t.click("a.txt", NONE);
    t.key(Key::Delete, NONE);
    t.key(Key::Delete, SHIFT);
    t.steps(20);
    t.idle();
    assert!(dir.path().join("a.txt").exists(), "nobody confirmed");
    t.act(Action::DeleteConfirmed {
        paths: vec![dir.path().join("a.txt")],
        permanent: true,
    });
    t.idle();
    t.wait("deleted", |a| a.pane().view.order.is_empty());
}

#[test]
fn live_refresh_keeps_selection_and_rename() {
    let dir = folder(&["b.txt", "d.txt"]);
    let mut t = T::open(dir.path());
    t.steps(5);
    t.click("d.txt", NONE);
    add(dir.path(), &["a.txt", "c.txt"]);
    t.wait("new files", |a| a.pane().view.order.len() == 4);
    assert_eq!(t.names(), ["a.txt", "b.txt", "c.txt", "d.txt"]);
    assert_eq!(t.selected(), ["d.txt"]);
    t.act(Action::Rename);
    t.steps(2);
    t.type_text("ren");
    fs::remove_file(dir.path().join("a.txt")).unwrap();
    fs::write(dir.path().join("b.txt"), "much longer than before").unwrap();
    t.wait("changes", |a| {
        let p = a.pane();
        names(p) == ["b.txt", "c.txt", "d.txt"] && p.entries.iter().any(|e| e.size == 23)
    });
    t.type_text("amed");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("renamed", |a| {
        names(a.pane()).contains(&"renamed.txt".into())
    });
}

#[test]
fn vanished_folder_leads_to_its_parent() {
    let dir = folder(&["sub/", "sub/deep/", "x"]);
    let mut t = T::open(&dir.path().join("sub").join("deep"));
    t.steps(5);
    fs::remove_dir(dir.path().join("sub").join("deep")).unwrap();
    fs::remove_dir(dir.path().join("sub")).unwrap();
    let parent = loc(dir.path());
    t.wait("parent", |a| {
        *a.pane().location() == parent && a.pane().load == LoadState::Ready
    });
    assert_eq!(t.names(), ["x"]);
}

#[test]
fn files_vanishing_at_any_moment() {
    let dir = numbered(400, |i| format!("f{i:03}.txt"));
    let mut t = T::open(dir.path());
    let path = dir.path().to_path_buf();
    let chaos = std::thread::spawn(move || {
        for i in 0..400 {
            let _ = fs::remove_file(path.join(format!("f{i:03}.txt")));
            let _ = fs::write(path.join(format!("g{:03}.txt", i % 50)), "x");
            if i % 20 == 0 {
                std::thread::sleep(Duration::from_millis(12));
            }
        }
    });
    let modes = [
        ViewMode::Large,
        ViewMode::Details,
        ViewMode::List,
        ViewMode::Tiles,
    ];
    for round in 0..60 {
        t.act(Action::SetViewMode(modes[round % modes.len()]));
        t.act(Action::SelectAll);
        t.key(if round % 2 == 0 { Key::End } else { Key::Home }, SHIFT);
        t.key(Key::ArrowDown, NONE);
        if round % 7 == 0 {
            t.act(Action::Rename);
            t.key(Key::Escape, NONE);
        }
        let at = pos2(300.0, 160.0 + (round * 37 % 440) as f32);
        t.click_at(at, PointerButton::Primary, NONE);
        if round % 10 == 0 {
            t.act(Action::Refresh);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    chaos.join().unwrap();
    t.wait("final state", |a| a.pane().view.order.len() == 50);
}

#[test]
fn drag_into_folder_and_back() {
    let dir = folder(&["target/", "one.txt", "two.txt", "three.txt"]);
    let mut t = T::open(dir.path());
    t.click("one.txt", NONE);
    t.click("two.txt", CTRL);
    let (from, to) = (t.at("one.txt"), t.at("target"));
    t.drag_start(from, to, NONE);
    assert!(t.app().panes.dragging());
    t.button(to, PointerButton::Primary, false, NONE);
    t.steps(3);
    t.idle();
    t.wait("moved", |a| names(a.pane()) == ["target", "three.txt"]);
    assert!(dir.path().join("target").join("one.txt").exists());
    t.act(Action::Undo);
    t.idle();
    t.wait("moved back", |a| a.pane().view.order.len() == 4);
    // With Ctrl it is a copy, on a Mac with Option.
    let copy = if cfg!(target_os = "macos") {
        Modifiers::ALT
    } else {
        CTRL
    };
    let (from, to) = (t.at("three.txt"), t.at("target"));
    t.drag(from, to, copy);
    t.idle();
    assert!(dir.path().join("three.txt").exists());
    assert!(dir.path().join("target").join("three.txt").exists());
}

#[test]
fn pointless_drags_do_nothing() {
    let dir = folder(&["a/", "a/inner/", "b.txt"]);
    let mut t = T::open(dir.path());
    let free = t.rect("b.txt").center() + vec2(0.0, 150.0);
    let from = t.at("b.txt");
    t.drag(from, free, NONE);
    let from = t.at("a");
    t.drag(from, from + vec2(30.0, 2.0), NONE);
    t.steps(3);
    assert!(t.app().ops.is_empty() && !t.saw("Drop {"));
    // Escape cancels.
    let (from, to) = (t.at("b.txt"), t.at("a"));
    t.drag_start(from, to, NONE);
    t.key(Key::Escape, NONE);
    assert!(!t.app().panes.dragging());
    t.button(to, PointerButton::Primary, false, NONE);
    t.steps(3);
    assert!(dir.path().join("b.txt").exists());
}

#[test]
fn hovering_a_folder_while_dragging_opens_it() {
    let dir = folder(&["target/", "target/in.txt", "x.txt"]);
    let mut t = T::open(dir.path());
    let (from, to) = (t.at("x.txt"), t.at("target"));
    t.drag_start(from, to, NONE);
    let inside = loc(dir.path().join("target"));
    t.wait("spring", |a| {
        *a.pane().location() == inside && a.pane().load == LoadState::Ready
    });
    assert!(t.app().panes.dragging());
    t.move_to(to + vec2(0.0, 200.0));
    t.button(to + vec2(0.0, 200.0), PointerButton::Primary, false, NONE);
    t.steps(3);
    t.idle();
    t.wait("moved", |a| names(a.pane()) == ["in.txt", "x.txt"]);
    assert!(!dir.path().join("x.txt").exists());
}

#[test]
fn duplicate_copy_and_move() {
    let dir = folder(&["a.txt", "dest/"]);
    let mut t = T::open(dir.path());
    t.click("a.txt", NONE);
    t.act(Action::Duplicate);
    t.idle();
    t.wait("copy", |a| a.pane().view.order.len() == 3);
    assert_ne!(t.selected(), ["a.txt"], "the copy is selected");
    t.click("a.txt", NONE);
    t.act(Action::CopyTo(dir.path().join("dest")));
    t.idle();
    assert!(dir.path().join("dest").join("a.txt").exists());
    // A folder never goes into itself.
    t.click("dest", NONE);
    t.act(Action::MoveTo(dir.path().join("dest")));
    t.idle();
    assert!(dir.path().join("dest").join("a.txt").exists());
}

#[test]
fn zip_round_trip() {
    let dir = folder(&["docs/", "docs/deep/", "readme.txt"]);
    fs::write(
        dir.path().join("docs").join("deep").join("x.txt"),
        "content",
    )
    .unwrap();
    let mut t = T::open(dir.path());
    t.click("docs", NONE);
    t.act(Action::CompressToZip);
    t.idle();
    // Including the disappearance of the temporary file.
    t.wait("zip", |a| {
        names(a.pane()) == ["docs", "docs.zip", "readme.txt"]
    });
    t.key(Key::Escape, NONE);
    t.click("docs.zip", NONE);
    t.act(Action::OpenSelection);
    t.wait("inside", |a| {
        matches!(a.pane().location(), Location::Archive { .. }) && a.pane().load == LoadState::Ready
    });
    assert_eq!(t.names(), ["docs"]);
    t.double_click("docs");
    t.ready();
    assert_eq!(t.names(), ["deep"]);
    t.click("deep", NONE);
    t.act(Action::CopyTo(dir.path().to_path_buf()));
    t.idle();
    assert_eq!(
        fs::read_to_string(dir.path().join("deep").join("x.txt")).unwrap(),
        "content"
    );
    t.act(Action::Up);
    t.ready();
    assert_eq!(t.selected(), ["docs"]);
    t.act(Action::Up);
    t.ready();
    assert_eq!(t.selected(), ["docs.zip"]);
    t.act(Action::ExtractAll);
    t.wait("extracted", |a| {
        names(a.pane()).contains(&"docs (2)".into()) && a.ops.is_empty()
    });
    assert!(
        dir.path()
            .join("docs (2)")
            .join("docs")
            .join("deep")
            .join("x.txt")
            .exists()
    );
}

/// They are looked into like .zip files.
#[test]
fn seven_zip_files() {
    let dir = folder(&["other.txt"]);
    let archive = include_bytes!("../../fs/tests/data/tar-of-windows.7z");
    fs::write(dir.path().join("Backup.7Z"), archive).unwrap();
    let mut t = T::open(dir.path());
    t.double_click("Backup.7Z");
    t.wait("inside", |a| {
        matches!(a.pane().location(), Location::Archive { .. }) && a.pane().load == LoadState::Ready
    });
    assert_eq!(t.names(), ["docs"]);
    t.double_click("docs");
    t.ready();
    assert_eq!(t.names(), ["deep", "empty", "text.txt", "zero"]);
    t.click("text.txt", NONE);
    t.act(Action::CopyTo(dir.path().to_path_buf()));
    t.idle();
    let copy = fs::read_to_string(dir.path().join("text.txt")).unwrap();
    assert_eq!(copy, "Здравей");
    // Nothing in it can be changed.
    t.act(Action::Rename);
    t.steps(3);
    t.h.get_by_label("Items inside an archive can't be changed. Extract them first.");
    t.act(Action::Navigate(loc(dir.path())));
    t.ready();
    t.click("Backup.7Z", NONE);
    t.act(Action::ExtractAll);
    t.wait("extracted", |a| {
        names(a.pane()).contains(&"Backup".into()) && a.ops.is_empty()
    });
    let copy = fs::read_to_string(dir.path().join("Backup/docs/deep/x.txt")).unwrap();
    assert_eq!(copy, "content");
}

#[test]
fn path_into_a_zip_file_opens_the_archive() {
    let dir = folder(&["docs/", "docs/x.txt"]);
    let mut t = T::open(dir.path());
    t.click("docs", NONE);
    t.act(Action::CompressToZip);
    t.idle();
    t.act(Action::Navigate(loc(dir
        .path()
        .join("docs.zip")
        .join("docs"))));
    t.wait(
        "archive",
        |a| matches!(a.pane().location(), Location::Archive { inner, .. } if inner == "docs"),
    );
    t.ready();
    assert_eq!(t.names(), ["x.txt"]);
    t.act(Action::Back);
    t.ready();
    assert_eq!(*t.pane().location(), loc(dir.path()));
}

#[test]
fn search_and_changes_in_results() {
    let dir = folder(&[
        "a/",
        "a/b/",
        "a/b/needle one.txt",
        "a/Needle two.txt",
        "hay.txt",
        "needle.md",
    ]);
    let mut t = T::open(dir.path());
    t.act(Action::Search("needle".into()));
    t.wait("results", |a| {
        !a.pane().searching && a.pane().load == LoadState::Ready
    });
    assert_eq!(t.names(), ["needle one.txt", "Needle two.txt", "needle.md"]);
    t.act(Action::Search("needle ext:txt".into()));
    t.wait("refined", |a| {
        !a.pane().searching && a.pane().view.order.len() == 2
    });
    t.click("Needle two.txt", NONE);
    assert_eq!(
        t.pane().selected_paths(),
        [dir.path().join("a").join("Needle two.txt")]
    );
    t.act(Action::Rename);
    retype(&mut t, "found");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("renamed result", |a| {
        names(a.pane()).contains(&"found.txt".into())
    });
    assert!(dir.path().join("a").join("found.txt").exists());
    t.act(Action::Back);
    t.ready();
    assert_eq!(
        *t.pane().location(),
        loc(dir.path()),
        "refining a search is one step"
    );
}

/// A search must not look complete when it is not.
#[cfg(windows)]
#[test]
fn search_counts_folders_it_cannot_read() {
    let dir = folder(&["open/", "open/needle.txt", "closed/", "closed/needle.txt"]);
    let closed = dir.path().join("closed");
    let rights = |change: &[&str]| {
        let done = std::process::Command::new("icacls")
            .arg(&closed)
            .args(change)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    // "Everyone" by its number, as the name depends on the language. RD = list the folder.
    rights(&["/deny", "*S-1-1-0:(RD)"]);
    let mut t = T::open(dir.path());
    t.act(Action::Search("needle".into()));
    let done = |a: &fx_app::App| !a.pane().searching && a.pane().load == LoadState::Ready;
    t.wait("results", done);
    let found = (t.names().len(), t.pane().unread);
    rights(&["/remove:d", "*S-1-1-0"]);
    assert_eq!(found, (1, 1));
    t.act(Action::Search("needle ext:txt".into()));
    t.wait("everything", |a| done(a) && a.pane().view.order.len() == 2);
    assert_eq!(t.pane().unread, 0);
}

#[test]
fn inactive_tabs_catch_up() {
    let dir = folder(&["a.txt"]);
    let mut t = T::open(dir.path());
    t.act(Action::NavigateNewTab(Location::ThisPc, true));
    t.steps(3);
    add(dir.path(), &["b.txt"]);
    t.steps(3);
    t.app().active_tab = 0;
    t.wait("new file", |a| names(a.pane()) == ["a.txt", "b.txt"]);
    add(dir.path(), &["c.txt"]);
    t.wait("watched again", |a| a.pane().view.order.len() == 3);
}

#[cfg(windows)]
#[test]
fn hidden_attribute() {
    let dir = folder(&["a.txt", "b.txt"]);
    let mut t = T::open(dir.path());
    t.click("a.txt", NONE);
    t.act(Action::ToggleHiddenAttribute);
    t.wait("hidden", |a| names(a.pane()) == ["b.txt"]);
    t.app().settings.show_hidden = true;
    fx_app::panes::rebuild_all(t.app());
    t.wait("shown", |a| a.pane().view.order.len() == 2);
}

#[test]
fn folder_sizes() {
    let dir = folder(&["a/", "a/b/"]);
    fs::write(dir.path().join("a").join("b").join("big"), vec![0u8; 5000]).unwrap();
    let mut t = T::with(
        loc(dir.path()),
        Settings {
            folder_sizes: true,
            ..Default::default()
        },
    );
    // No way to read painted text: just make sure that the background work does not disturb anything.
    for _ in 0..20 {
        t.steps(2);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(t.names(), ["a"]);
}

/// The only test with the real shell engine and the real Recycle Bin.
#[test]
#[ignore = "puts a file into the user's Recycle Bin (and takes it out again, unless it fails half-way)"]
fn recycle_bin_lists_and_restores() {
    // A name that nothing else in the user's Recycle Bin can have; only this item is ever touched.
    let name = format!(
        "fx-test-{}-{}.txt",
        std::process::id(),
        fx_core::format::now_filetime()
    );
    let dir = folder(&[&name, "z.txt"]);
    let mut t = T::open(dir.path());
    fx_app::panes::set_engine(t.app(), Default::default());
    t.click(&name, NONE);
    t.act(Action::Delete);
    t.idle();
    t.wait("recycled", |a| a.pane().view.order.len() == 1);
    t.act(Action::Navigate(Location::RecycleBin));
    t.ready();
    assert_eq!(t.pane().load, LoadState::Ready);
    let find = |t: &T| t.pane().entries.iter().position(|e| *e.name == *name);
    let i = find(&t).expect("listed in the Recycle Bin") as u32;
    let entry = t.pane().entries[i as usize].clone();
    let info = entry.recycle.as_ref().unwrap();
    assert!(fx_core::location::same_path(
        &fs::canonicalize(&info.original_dir).unwrap(),
        &fs::canonicalize(dir.path()).unwrap()
    ));
    t.app().pane_mut().selection.select_only(i);
    // Opening is harmless, deleting asks.
    t.act(Action::OpenSelection);
    t.forget_actions();
    t.act(Action::Cut);
    t.idle();
    assert!(info.physical.exists());
    t.act(Action::RestoreSelection);
    t.idle();
    assert_eq!(fs::read_to_string(dir.path().join(&name)).unwrap(), name);
    t.wait("gone from the bin", |a| {
        !a.pane().entries.iter().any(|e| *e.name == *name)
    });
}

#[test]
fn drag_to_the_other_pane() {
    let dir = folder(&["left/", "left/file.txt", "right/"]);
    let mut t = T::open(&dir.path().join("left"));
    t.act(Action::ToggleDualPane);
    t.act(Action::SwitchPane);
    t.act(Action::Navigate(loc(dir.path().join("right"))));
    t.ready();
    t.act(Action::SwitchPane);
    t.steps(3);
    let from = t.at("file.txt");
    t.drag(from, pos2(850.0, 500.0), NONE);
    t.idle();
    let right = |a: &fx_app::App| names(&a.tab().panes[1]) == ["file.txt"];
    t.wait("moved to the other side", right);
    assert!(dir.path().join("right").join("file.txt").exists());
    assert_eq!(
        t.app().tab().panes[1].selection.len(),
        1,
        "selected where it arrived"
    );
}

#[test]
fn many_files_stream_in() {
    let dir = numbered(6000, |i| format!("{i}.dat"));
    let mut t = T::open(dir.path());
    assert_eq!(t.pane().view.order.len(), 6000);
    assert_eq!(&t.names()[..3], ["0.dat", "1.dat", "2.dat"]);
    // Sorting happens on a worker now.
    t.act(Action::SetSortDescending(true));
    t.wait("sorted", |a| names(a.pane())[0] == "5999.dat");
}

#[test]
fn a_drive_can_be_released_for_ejecting() {
    let dir = folder(&["a.txt"]);
    let mut t = T::open(dir.path());
    let root = dir.path().ancestors().last().unwrap().to_path_buf();
    fx_app::panes::release_drive(t.app(), &root);
    add(dir.path(), &["b.txt"]);
    t.steps(20);
    std::thread::sleep(Duration::from_millis(400));
    t.steps(3);
    assert_eq!(t.names(), ["a.txt"], "no longer watched");
    // It was not ejected after all.
    t.wait("watched again", |a| a.pane().view.order.len() == 2);
}

#[test]
fn files_open_in_their_program() {
    let dir = folder(&["a.txt", "docs/", "docs/x.txt"]);
    let mut t = T::open(dir.path());
    let opened = t.h.state().opened.clone();
    t.double_click("a.txt");
    t.wait("opened", |_| {
        *opened.lock().unwrap() == [dir.path().join("a.txt")]
    });
    assert_eq!(t.app().tabs.len(), 1);
    // From an archive: a temporary copy that can't be changed by mistake.
    t.click("docs", NONE);
    t.act(Action::CompressToZip);
    t.idle();
    t.act(Action::Navigate(Location::Archive {
        zip: dir.path().join("docs.zip"),
        inner: "docs".into(),
    }));
    t.ready();
    t.forget_actions();
    t.double_click("x.txt");
    t.wait("copy opened", |_| opened.lock().unwrap().len() == 2);
    let copy = opened.lock().unwrap()[1].clone();
    assert_eq!(fs::read_to_string(&copy).unwrap(), "docs/x.txt");
    assert!(fs::metadata(&copy).unwrap().permissions().readonly());
    t.steps(5);
    t.h.get_by_label("Opened a read-only copy from docs.zip. Extract it to make changes.");
    // It goes when the app ends.
    drop(t);
    assert!(!copy.exists() && !copy.parent().unwrap().exists());
}

/// Copying and moving by the real engine (which leaves Windows' own out of it), the rest by the stand-in.
#[cfg(windows)]
fn with_real_moves(t: &mut T) {
    use fx_core::ops::OpRequest;
    let fake = panes_common::fake::runner();
    let run = std::sync::Arc::new(move |request, hwnd, wake| match request {
        OpRequest::Copy { .. } | OpRequest::Move { .. } => {
            fx_shell::ops::start(request, hwnd, wake)
        }
        other => fake(other, hwnd, wake),
    });
    let open = std::sync::Arc::new(|_: &std::path::Path| Ok(()));
    fx_app::panes::set_engine(t.app(), fx_app::panes::Engine { run, open });
}

/// Run a request, replacing whatever is in the way.
#[cfg(windows)]
fn replacing(t: &mut T, label: &str, request: fx_core::ops::OpRequest) {
    t.act(Action::RunOp {
        label: label.into(),
        request,
    });
    t.wait("end of operation", |a| {
        for op in &a.ops {
            if let Some(q) = op.handle.control.question() {
                op.handle
                    .control
                    .answer(vec![fx_core::ops::Resolution::Replace; q.len()]);
            }
        }
        fx_app::panes::working(a) == 0
    });
    t.steps(3);
}

fn undo(t: &mut T) {
    t.act(Action::Undo);
    // The comparison with the state after the operation runs in the background.
    for _ in 0..40 {
        t.steps(1);
        std::thread::sleep(Duration::from_millis(5));
    }
    t.idle();
}

#[cfg(windows)]
#[test]
fn undo_never_reaches_past_an_operation_that_is_final() {
    use fx_core::ops::OpRequest;
    let dir = folder(&[
        "a/",
        "a/F/",
        "a/F/1.txt",
        "b/",
        "b/F/",
        "b/F/2.txt",
        "dest/",
        "unrelated.txt",
    ]);
    let at = |s: &str| dir.path().join(s);
    let mut t = T::open(dir.path());
    with_real_moves(&mut t);
    let renames = vec![(at("unrelated.txt"), "renamed.txt".to_owned())];
    replacing(&mut t, "Rename", OpRequest::Rename { renames });
    let mv = |from: &str| OpRequest::Move {
        sources: vec![at(from)],
        dest_dir: at("dest"),
        keep_both: false,
    };
    replacing(&mut t, "Move F", mv("a/F"));
    replacing(&mut t, "Move F", mv("b/F"));
    assert!(at("dest/F/1.txt").exists() && at("dest/F/2.txt").exists());
    undo(&mut t);
    t.h.get_by_label("“Move F” can't be undone.");
    undo(&mut t);
    // The older "Move F" is gone; the one before has nothing to do with it.
    assert!(at("dest/F/1.txt").exists() && at("dest/F/2.txt").exists() && !at("a/F").exists());
    assert!(at("unrelated.txt").exists());
    undo(&mut t);
    assert!(at("unrelated.txt").exists() && at("dest/F/2.txt").exists());
}

#[cfg(windows)]
#[test]
fn undo_does_not_take_a_replaced_file_for_the_old_one() {
    use fx_core::ops::OpRequest;
    let dir = folder(&["a.txt", "in/"]);
    let at = |s: &str| dir.path().join(s);
    fs::write(at("in/x.txt"), "only copy").unwrap();
    let mut t = T::open(dir.path());
    with_real_moves(&mut t);
    let renames = vec![(at("a.txt"), "x.txt".to_owned())];
    replacing(&mut t, "Rename", OpRequest::Rename { renames });
    let sources = vec![at("in/x.txt")];
    let dest_dir = dir.path().to_path_buf();
    replacing(
        &mut t,
        "Move x.txt",
        OpRequest::Move {
            sources,
            dest_dir,
            keep_both: false,
        },
    );
    assert_eq!(fs::read_to_string(at("x.txt")).unwrap(), "only copy");
    for _ in 0..3 {
        undo(&mut t);
    }
    assert_eq!(fs::read_to_string(at("x.txt")).unwrap(), "only copy");
    assert!(!at("a.txt").exists());
}

#[test]
fn undo_asks_if_the_file_has_changed_since() {
    let dir = folder(&["report.txt", "dest/"]);
    let copy = dir.path().join("dest").join("report.txt");
    let mut t = T::open(dir.path());
    t.click("report.txt", NONE);
    t.act(Action::CopyTo(dir.path().join("dest")));
    t.idle();
    t.wait("copy", |_| copy.exists());
    // Give the background the time to note the state.
    for _ in 0..20 {
        t.steps(1);
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::write(&copy, "three hours of work").unwrap();
    t.act(Action::Undo);
    let asks = |t: &T| t.h.query_by_label("Undo anyway").is_some();
    for _ in 0..200 {
        t.steps(1);
        if asks(&t) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(asks(&t));
    // Enter goes to the harmless button.
    t.key(Key::Enter, NONE);
    t.steps(5);
    assert!(!asks(&t) && t.app().ops.is_empty());
    assert_eq!(fs::read_to_string(&copy).unwrap(), "three hours of work");
    // The entry is still there; this time the user means it.
    t.act(Action::Undo);
    for _ in 0..200 {
        t.steps(1);
        if asks(&t) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    t.h.get_by_label("Undo anyway").click();
    t.steps(3);
    t.wait("recycled", |_| !copy.exists());
    t.idle();
    assert!(dir.path().join("report.txt").exists());
}

#[test]
fn undo_steps_run_one_after_the_other() {
    let dir = folder(&["a.txt"]);
    let mut t = T::open(dir.path());
    for (from, to) in [("a.txt", "b.txt"), ("b.txt", "c.txt"), ("c.txt", "d.txt")] {
        let renames = vec![(dir.path().join(from), to.to_owned())];
        let request = fx_core::ops::OpRequest::Rename { renames };
        t.act(Action::RunOp {
            label: "Rename".into(),
            request,
        });
        t.idle();
    }
    for _ in 0..3 {
        t.app().push(Action::Undo);
    }
    t.wait("all undone", |_| dir.path().join("a.txt").exists());
    t.idle();
    for _ in 0..2 {
        t.app().push(Action::Redo);
    }
    t.wait("two redone", |_| dir.path().join("c.txt").exists());
}

#[test]
fn a_hopeless_undo_does_not_block_older_ones() {
    let dir = folder(&["a.txt", "x.txt"]);
    let mut t = T::open(dir.path());
    for (from, to) in [("a.txt", "b.txt"), ("x.txt", "y.txt")] {
        let renames = vec![(dir.path().join(from), to.to_owned())];
        let request = fx_core::ops::OpRequest::Rename { renames };
        t.act(Action::RunOp {
            label: format!("Rename {from}"),
            request,
        });
        t.idle();
    }
    // Something else sits where "x.txt" would have to go.
    fs::write(dir.path().join("x.txt"), "new").unwrap();
    for _ in 0..3 {
        undo(&mut t);
        t.key(Key::Escape, NONE);
        t.steps(3);
    }
    t.wait("older one undone", |_| dir.path().join("a.txt").exists());
    assert_eq!(fs::read_to_string(dir.path().join("x.txt")).unwrap(), "new");
    assert!(dir.path().join("y.txt").exists());
}

#[test]
fn work_left_in_a_temporary_folder_is_one_click_away() {
    let dir = folder(&["report edited.txt"]);
    let mut t = T::with(Location::ThisPc, Settings::default());
    for n in 1..3 {
        t.act(Action::Offer {
            text: "Files are left.".into(),
            button: format!("Open folder {n}"),
            action: Box::new(Action::ShowKept(dir.path().to_path_buf())),
        });
    }
    t.steps(3);
    t.h.get_by_label("Open folder 1");
    t.h.get_by_label("Open folder 2").click();
    t.steps(3);
    t.ready();
    assert_eq!(*t.pane().location(), loc(dir.path()));
    assert_eq!(t.names(), ["report edited.txt"]);
}

#[test]
fn after_deleting_the_next_item_has_the_focus() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    // (clicked first, then with Shift), and where the arrow keys go on from.
    for (from, to, next) in [
        ("c", "c", "d"),
        ("b", "d", "e"),
        ("d", "b", "e"),
        ("f", "h", "e"),
        ("a", "h", ""),
    ] {
        let dir = folder(&names);
        let mut t = T::open(dir.path());
        t.click(from, NONE);
        t.click(to, SHIFT);
        let doomed = t.selected();
        t.key(Key::Delete, NONE);
        t.steps(2);
        t.idle();
        t.wait("gone", |a| names_of(a).iter().all(|n| !doomed.contains(n)));
        let focus = t.focus().unwrap_or_default();
        assert_eq!(focus, next, "{from} to {to}");
        assert!(t.selected().is_empty(), "nothing more may be deleted");
    }
}

fn names_of(a: &fx_app::App) -> Vec<String> {
    names(a.pane())
}
