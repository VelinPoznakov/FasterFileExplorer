//! What the version for macOS can do, and what it cannot yet. The file operations are the real ones here.
#![cfg(target_os = "macos")]
mod panes_common;

use eframe::egui::{Key, Modifiers};
use egui_kittest::kittest::Queryable;
use fx_app::Action;
use fx_app::panes::{Engine, set_engine};
use fx_app::state::LoadState;
use fx_core::Location;
use fx_core::ops::OpRequest;
use fx_core::settings::{Settings, SidePane};
use panes_common::{T, folder, loc, names};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::SystemTime;

const NOT_YET: &str = "is not available on macOS yet";

fn open(dir: &Path) -> T {
    let settings = Settings {
        // Not the first start.
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        side_pane: SidePane::Preview,
        ..Default::default()
    };
    let mut t = T::with(loc(dir), settings);
    let opened = t.h.state().opened.clone();
    let engine = Engine {
        open: Arc::new(move |p| {
            opened.lock().unwrap().push(p.to_path_buf());
            Ok(())
        }),
        ..Engine::default()
    };
    set_engine(t.app(), engine);
    t
}

/// Everything below a folder, with content and time.
fn state(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut all = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let modified = path.symlink_metadata().unwrap().modified().unwrap();
            let content = if path.is_dir() {
                folders.push(path.clone());
                Vec::new()
            } else {
                std::fs::read(&path).unwrap()
            };
            all.push((path, content, modified));
        }
    }
    all.sort();
    all
}

/// A folder with a text and an archive.
fn sample() -> tempfile::TempDir {
    let dir = folder(&["docs/", "docs/inside.txt", "note.txt"]);
    let zip = Command::new("/usr/bin/zip")
        .args(["-q", "-r", "docs.zip", "docs"])
        .current_dir(dir.path())
        .status();
    assert!(zip.unwrap().success());
    dir
}

#[test]
fn browsing_searching_and_previews() {
    let dir = sample();
    let before = state(dir.path());
    let mut t = open(dir.path());
    assert_eq!(t.names(), ["docs", "docs.zip", "note.txt"]);
    t.double_click("docs");
    t.ready();
    assert_eq!(t.names(), ["inside.txt"]);
    t.key(Key::Backspace, Modifiers::NONE);
    t.wait("way back", |a| a.pane().location() == &loc(dir.path()));
    t.ready();

    t.click("note.txt", Modifiers::NONE);
    let label = |t: &T, text: &str| t.h.query_by_label_contains(text).is_some();
    for _ in 0..2000 {
        if label(&t, "1 line") {
            break;
        }
        t.steps(1);
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    assert!(label(&t, "1 line"), "preview");
    let opened = t.h.state().opened.clone();
    t.double_click("note.txt");
    t.wait("program", |_| {
        *opened.lock().unwrap() == [dir.path().join("note.txt")]
    });

    t.act(Action::Search("inside".into()));
    t.wait("result", |a| {
        a.pane().load == LoadState::Ready && names(a.pane()).contains(&"inside.txt".to_owned())
    });
    t.act(Action::Navigate(loc(dir.path())));
    t.ready();

    t.double_click("docs.zip");
    t.wait("archive", |a| {
        matches!(a.pane().location(), Location::Archive { .. }) && a.pane().load == LoadState::Ready
    });
    assert_eq!(t.names(), ["docs"]);
    for place in [Location::Home, Location::ThisPc, Location::Network] {
        t.act(Action::Navigate(place));
        t.steps(5);
    }
    assert_eq!(state(dir.path()), before);
}

/// Not the Trash: these folders are on the volume of the system, so things would end up in that of the person whose Mac
/// this is. The tests of the file operations use one on a disk image.
#[test]
fn files_can_be_changed_and_changed_back() {
    let dir = sample();
    let at = |name: &str| dir.path().join(name);
    let before = names_and_contents(dir.path());
    let rename = OpRequest::Rename {
        renames: vec![(at("note.txt"), "other.txt".into())],
    };
    let run = |label: &str, request| Action::RunOp {
        label: label.into(),
        request,
    };
    for (action, gone, new) in [
        (Action::NewFile("new.txt".into()), None, "new.txt"),
        (Action::Duplicate, None, "note copy.txt"),
        (Action::CopyTo(at("docs")), None, "docs/note.txt"),
        (
            Action::MoveTo(at("docs")),
            Some("note.txt"),
            "docs/note.txt",
        ),
        (Action::CreateShortcut, None, "note - Shortcut.txt"),
        (run("Rename", rename), Some("note.txt"), "other.txt"),
    ] {
        let name = format!("{action:?}");
        let undone_by_recycling = gone.is_none();
        let mut t = open(dir.path());
        t.click("note.txt", Modifiers::NONE);
        t.act(action);
        t.idle();
        let exists = |name: &str| at(name).symlink_metadata().is_ok();
        assert!(exists(new), "{name}: {:?}", state(dir.path()));
        assert_eq!(exists("note.txt"), gone.is_none(), "{name}");
        t.wait("undo", |a| a.undo.undo_id().is_some());
        if undone_by_recycling {
            std::fs::remove_file(at(new)).unwrap();
        } else {
            t.act(Action::Undo);
            t.wait("undone", |a| {
                a.undo.redo_label().is_some() && fx_app::panes::working(a) == 0
            });
        }
        assert_eq!(names_and_contents(dir.path()), before, "{name}");
    }

    let mut t = open(dir.path());
    t.act(Action::NewFolder);
    t.idle();
    let new: Vec<_> = names_and_contents(dir.path())
        .into_iter()
        .filter(|item| !before.contains(item))
        .collect();
    assert_eq!(new.len(), 1);
    assert!(new[0].0.is_dir());

    let mut t = open(dir.path());
    t.click("note.txt", Modifiers::NONE);
    t.act(Action::ToggleHiddenAttribute);
    t.idle();
    use std::os::macos::fs::MetadataExt;
    const UF_HIDDEN: u32 = 0x8000;
    let flags = std::fs::metadata(at("note.txt")).unwrap().st_flags();
    assert_eq!(flags & UF_HIDDEN, UF_HIDDEN);

    let mut t = open(dir.path());
    t.act(Action::DeleteConfirmed {
        paths: vec![at("docs")],
        permanent: true,
    });
    t.idle();
    assert!(!at("docs").exists() && at("docs.zip").exists() && at("note.txt").exists());
}

fn names_and_contents(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let all = state(dir).into_iter();
    all.map(|(path, content, _)| (path, content)).collect()
}

#[test]
fn files_in_archives_can_be_opened() {
    let dir = sample();
    let before = state(dir.path());
    let mut t = open(dir.path());
    t.double_click("docs.zip");
    t.wait("archive", |a| {
        matches!(a.pane().location(), Location::Archive { .. }) && a.pane().load == LoadState::Ready
    });
    t.double_click("docs");
    t.ready();
    t.double_click("inside.txt");
    let opened = t.h.state().opened.clone();
    t.wait("opened", |_| !opened.lock().unwrap().is_empty());
    let copy = opened.lock().unwrap()[0].clone();
    // Changes to it would not get back into the archive.
    assert!(!copy.starts_with(dir.path()) && copy.ends_with("inside.txt"));
    assert!(copy.metadata().unwrap().permissions().readonly());
    assert_eq!(state(dir.path()), before);
}

#[test]
fn what_does_not_work_yet_says_so() {
    let dir = sample();
    let before = state(dir.path());
    let mut t = open(dir.path());
    t.click("note.txt", Modifiers::NONE);
    t.act(Action::RunAsAdmin);
    t.idle();
    t.steps(20);
    assert!(t.h.query_all_by_label_contains(NOT_YET).next().is_some());
    assert_eq!(state(dir.path()), before);
}

/// Only looks at the list: nothing may be opened.
#[test]
fn programs_to_open_with_are_listed() {
    let dir = sample();
    let before = state(dir.path());
    let mut t = open(dir.path());
    t.click("note.txt", Modifiers::NONE);
    t.act(Action::OpenWith);
    let listed = |t: &T| t.h.query_by_label_contains("TextEdit").is_some();
    for _ in 0..3000 {
        if listed(&t) {
            break;
        }
        t.steps(1);
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    assert!(listed(&t));
    assert!(t.h.query_by_label_contains(", default").is_some());
    t.key(Key::Escape, Modifiers::NONE);
    t.steps(5);
    assert!(!listed(&t));
    assert_eq!(state(dir.path()), before);
}
