//! What people expect of a program on a Mac: its keys, words and packages. Only touches temporary folders.
#![cfg(target_os = "macos")]
mod panes_common;

use eframe::egui::accesskit::Role;
use eframe::egui::{Key, Modifiers};
use egui_kittest::kittest::Queryable;
use fx_app::Action;
use fx_core::Location;
use fx_core::settings::Settings;
use panes_common::{T, folder, loc};

const NONE: Modifiers = Modifiers::NONE;
const CMD: Modifiers = Modifiers::COMMAND;

fn open(dir: &std::path::Path) -> T {
    let settings = Settings {
        // Not the first start.
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        ..Default::default()
    };
    T::with(loc(dir), settings)
}

#[test]
fn command_and_the_delete_key() {
    let dir = folder(&["one.txt", "two.txt"]);
    let mut t = open(dir.path());
    t.click("one.txt", NONE);
    t.forget_actions();
    t.key(Key::Backspace, CMD);
    t.wait("trash", |a| a.pane().view.order.len() == 1);
    assert!(!dir.path().join("one.txt").exists());
    assert!(t.saw("Delete") && !t.saw("DeletePermanently"));
    t.key(Key::Z, CMD);
    t.wait("undone", |a| a.pane().view.order.len() == 2);

    // Nothing is lost without a question.
    t.click("two.txt", NONE);
    t.key(Key::Backspace, CMD.plus(Modifiers::ALT));
    t.steps(20);
    assert!(t.saw("DeletePermanently"));
    assert!(dir.path().join("two.txt").exists());
}

#[test]
fn keys_of_the_finder() {
    let dir = folder(&["inner/", "inner/file.txt"]);
    let mut t = open(dir.path());
    let inner = loc(dir.path().join("inner"));
    t.click("inner", NONE);
    t.key(Key::ArrowDown, CMD);
    t.wait("inside", |a| *a.pane().location() == inner);
    t.ready();
    t.key(Key::ArrowUp, CMD);
    t.wait("outside", |a| *a.pane().location() == loc(dir.path()));
    t.ready();
    t.key(Key::OpenBracket, CMD);
    t.wait("back", |a| *a.pane().location() == inner);
    t.ready();
    t.key(Key::T, CMD);
    assert_eq!(t.app().tabs.len(), 2);
    t.key(Key::W, CMD);
    assert_eq!(t.app().tabs.len(), 1);
}

#[test]
fn programs_are_started_and_not_entered() {
    let dir = folder(&["Tool.app/", "Tool.app/Contents/", "Tool.app/Contents/x"]);
    let mut t = open(dir.path());
    let opened = t.h.state().opened.clone();
    t.double_click("Tool.app");
    let app = dir.path().join("Tool.app");
    t.wait("start", |_| *opened.lock().unwrap() == [app.clone()]);
    assert_eq!(*t.pane().location(), loc(dir.path()));
    // Its content can still be seen.
    t.click("Tool.app", NONE);
    t.key(Key::Enter, CMD);
    t.wait("new tab", |a| a.tabs.len() == 2);
    t.act(Action::NextTab);
    t.wait("content", |a| *a.pane().location() == loc(&app));
}

#[test]
fn words_of_a_mac() {
    let dir = folder(&["a.txt"]);
    let mut t = open(dir.path());
    let tree = |t: &T, name: &str| t.h.query_by_role_and_label(Role::TreeItem, name).is_some();
    assert!(tree(&t, "Trash") && !tree(&t, "Recycle Bin"));
    assert!(tree(&t, "This Mac") && !tree(&t, "This PC"));
    t.act(Action::ShowSettings);
    t.steps(5);
    let shown = |t: &T, text: &str| t.h.query_all_by_label_contains(text).next().is_some();
    assert!(shown(&t, "Download and install new versions by hand"));
    assert!(shown(&t, "Open the download page"));
    for text in [
        "Explorer",
        "protected operating system files",
        "at the next start",
    ] {
        assert!(!shown(&t, text), "{text}");
    }
    t.act(Action::Navigate(Location::ThisPc));
    t.steps(5);
}
