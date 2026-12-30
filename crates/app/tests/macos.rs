//! What the first version for macOS can do, and that it changes nothing. The file operations are the real ones here.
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

#[test]
fn nothing_can_be_changed() {
    let dir = sample();
    let at = |name: &str| dir.path().join(name);
    let before = state(dir.path());
    let actions = [
        Action::NewFolder,
        Action::NewFile("new.txt".into()),
        Action::Duplicate,
        Action::CopyTo(at("docs")),
        Action::MoveTo(at("docs")),
        Action::Cut,
        Action::Paste,
        Action::Copy,
        Action::Paste,
        Action::CreateShortcut,
        Action::CompressToZip,
        Action::ToggleHiddenAttribute,
        Action::RunOp {
            label: "Rename".into(),
            request: OpRequest::Rename {
                renames: vec![(at("note.txt"), "other.txt".into())],
            },
        },
        Action::DeleteConfirmed {
            paths: vec![at("note.txt")],
            permanent: false,
        },
        Action::DeleteConfirmed {
            paths: vec![at("note.txt")],
            permanent: true,
        },
    ];
    for action in actions {
        let name = format!("{action:?}");
        let mut t = open(dir.path());
        t.click("note.txt", Modifiers::NONE);
        t.act(action);
        t.idle();
        t.steps(5);
        assert_eq!(state(dir.path()), before, "{name}");
        assert!(t.app().undo.undo_id().is_none(), "{name}");
        if name != "Paste" {
            let message = t.h.query_all_by_label_contains("macOS yet").next();
            assert!(message.is_some(), "{name} says nothing");
        }
    }
    let mut t = open(dir.path());
    t.click("docs.zip", Modifiers::NONE);
    t.act(Action::ExtractAll);
    t.idle();
    assert_eq!(state(dir.path()), before);
    // A file inside of an archive would have to be written somewhere to be opened.
    let mut t = open(dir.path());
    t.double_click("docs.zip");
    t.wait("archive", |a| {
        matches!(a.pane().location(), Location::Archive { .. }) && a.pane().load == LoadState::Ready
    });
    t.double_click("docs");
    t.ready();
    t.double_click("inside.txt");
    t.steps(20);
    assert!(t.h.query_all_by_label_contains(NOT_YET).next().is_some());
    assert_eq!(state(dir.path()), before);
}
