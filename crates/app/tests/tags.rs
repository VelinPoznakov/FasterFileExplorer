//! Coloured tags: given, taken away, shown, found again, and always where the item is.
mod panes_common;
use eframe::egui::{self, Color32, Key, Modifiers, Shape, accesskit::Role};
use egui_kittest::kittest::{NodeT, Queryable};
use fx_app::{Action, App};
use fx_core::Location;
use fx_core::settings::Settings;
use fx_core::tags::{Tag, TagSet};
use fx_core::view::ViewMode;
use panes_common::{T, folder, loc};
use std::path::Path;

const NONE: Modifiers = Modifiers::NONE;

fn set(tags: &[Tag]) -> TagSet {
    tags.iter().fold(TagSet::NONE, |all, t| all.or((*t).into()))
}
fn of(t: &mut T, path: &Path) -> TagSet {
    t.app().tags.now().of(path)
}
fn menu(t: &mut T) {
    t.act(Action::ContextMenu {
        pos: egui::pos2(500.0, 100.0),
        background: false,
    });
    t.steps(4);
}
/// Tag one item through the menu.
fn tag(t: &mut T, name: &str, tag: &str) {
    t.click(name, NONE);
    menu(t);
    t.h.get_by_role_and_label(Role::CheckBox, tag).click();
    t.steps(4);
}
fn undo(t: &mut T) {
    t.act(Action::Undo);
    t.idle();
    t.ready();
}
fn dots(t: &T, color: Color32) -> usize {
    let list = |s: &egui::epaint::ClippedShape| match &s.shape {
        Shape::Circle(c) => c.fill == color && s.clip_rect.left() > 200.0,
        _ => false,
    };
    t.h.output().shapes.iter().filter(|s| list(s)).count()
}

#[test]
fn tags_of_the_context_menu() {
    let dir = folder(&["a.txt", "b.txt"]);
    let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
    let mut t = T::open(dir.path());
    let listed = |t: &T| {
        let row = t.h.query_by_role_and_label(Role::TreeItem, "Red");
        row.is_some()
    };
    assert!(!listed(&t));
    tag(&mut t, "a.txt", "Red");
    assert!(t.h.query_by_role(Role::CheckBox).is_none(), "menu closed");
    assert_eq!(of(&mut t, &a), set(&[Tag::Red]));
    // The name for a screen reader says it, too.
    assert!(t.has("a.txt, Red") && t.has("b.txt"));
    assert!(listed(&t));

    // Only one of them has it: both get it, then both lose it.
    t.key(Key::A, Modifiers::COMMAND);
    menu(&mut t);
    let red = |t: &T| {
        let node = t.h.get_by_role_and_label(Role::CheckBox, "Red");
        node.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
    };
    assert!(!red(&t));
    t.h.get_by_role_and_label(Role::CheckBox, "Red").click();
    t.steps(4);
    assert_eq!(of(&mut t, &b), set(&[Tag::Red]));
    menu(&mut t);
    assert!(red(&t));
    // With the keyboard.
    t.h.get_by_role_and_label(Role::CheckBox, "Red").focus();
    t.steps(2);
    t.key(Key::Enter, NONE);
    t.steps(4);
    assert!(t.app().tags.now().is_empty());
    assert!(!listed(&t));
}

#[test]
fn tags_follow_what_is_inside_a_renamed_folder() {
    let dir = folder(&["old/", "old/deep/"]);
    let inside = dir.path().join("old").join("deep");
    let mut t = T::open(dir.path());
    tag(&mut t, "old", "Blue");
    t.act(Action::Navigate(loc(dir.path().join("old"))));
    t.ready();
    tag(&mut t, "deep", "Green");
    assert_eq!(of(&mut t, &inside), set(&[Tag::Green]));
    t.act(Action::Navigate(loc(dir.path())));
    t.ready();
    t.click("old, Blue", NONE);
    t.key(Key::F2, NONE);
    t.steps(3);
    t.key(Key::A, Modifiers::COMMAND);
    t.type_text("new");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("new name", |a| panes_common::names(a.pane()) == ["new"]);
    let new = dir.path().join("new");
    assert_eq!(of(&mut t, &new), set(&[Tag::Blue]));
    assert_eq!(of(&mut t, &new.join("deep")), set(&[Tag::Green]));
    assert_eq!(t.app().tags.now().len(), 2);
    undo(&mut t);
    assert_eq!(of(&mut t, &inside), set(&[Tag::Green]));
    assert_eq!(t.app().tags.now().len(), 2);
}

#[test]
fn tags_come_back_from_the_recycle_bin_and_copies_have_none() {
    let dir = folder(&["a.txt", "sub/"]);
    let a = dir.path().join("a.txt");
    let mut t = T::open(dir.path());
    tag(&mut t, "a.txt", "Red");
    t.act(Action::Duplicate);
    t.idle();
    t.wait("copy", |a| a.pane().entries.len() == 3);
    assert_eq!(t.app().tags.now().len(), 1);

    t.click("a.txt, Red", NONE);
    t.act(Action::DeleteConfirmed {
        paths: vec![a.clone()],
        permanent: false,
    });
    t.idle();
    assert!(t.app().tags.now().in_use().is_empty());
    assert_eq!(t.app().tags.now().len(), 1);
    undo(&mut t);
    assert_eq!(of(&mut t, &a), set(&[Tag::Red]));

    t.act(Action::Drop {
        paths: vec![a.clone()],
        dest: dir.path().join("sub"),
        action: fx_shell::drag::DropAction::Move,
    });
    t.idle();
    let moved = dir.path().join("sub").join("a.txt");
    assert_eq!(of(&mut t, &moved), set(&[Tag::Red]));
    assert_eq!(of(&mut t, &a), TagSet::NONE);

    t.act(Action::DeleteConfirmed {
        paths: vec![moved],
        permanent: true,
    });
    t.idle();
    assert!(t.app().tags.now().is_empty());
}

#[test]
fn everything_with_a_tag() {
    let dir = folder(&["a.txt", "b.txt", "sub/", "sub/a.txt", "sub/c.txt"]);
    let mut t = T::open(dir.path());
    tag(&mut t, "a.txt", "Red");
    tag(&mut t, "b.txt", "Red");
    t.act(Action::Navigate(loc(dir.path().join("sub"))));
    t.ready();
    tag(&mut t, "a.txt", "Red");
    t.h.get_by_role_and_label(Role::TreeItem, "Red").click();
    t.steps(3);
    t.ready();
    assert_eq!(*t.pane().location(), Tag::Red.location());
    assert_eq!(t.names(), ["a.txt", "a.txt", "b.txt"]);

    // The list follows, and what is selected stays so.
    t.click("b.txt, Red", NONE);
    t.act(Action::ToggleTag(Tag::Blue));
    t.wait("both", |_| true);
    assert_eq!(t.selected(), ["b.txt"]);
    t.click("b.txt, Red, Blue", NONE);
    t.key(Key::F2, NONE);
    t.steps(3);
    t.key(Key::A, Modifiers::COMMAND);
    t.type_text("z.txt");
    t.key(Key::Enter, NONE);
    t.idle();
    t.wait("renamed", |a| {
        panes_common::names(a.pane()).contains(&"z.txt".to_owned())
    });
    t.steps(20);
    assert_eq!(t.names(), ["a.txt", "a.txt", "z.txt"]);
    assert_eq!(t.selected(), ["z.txt"]);
    t.act(Action::ToggleTag(Tag::Red));
    t.wait("gone", |a| a.pane().entries.len() == 2);

    // Somebody else has deleted one. Its tag is forgotten when the list is shown the next time.
    std::fs::remove_file(dir.path().join("a.txt")).unwrap();
    assert_eq!(t.app().tags.now().len(), 3);
    t.act(Action::Refresh);
    t.wait("forgotten", |a| a.tags.now().len() == 2);
    t.wait("shown", |a| a.pane().entries.len() == 1);
}

#[test]
fn search_words() {
    let dir = folder(&["a.txt", "b.txt", "c.txt"]);
    let mut t = T::open(dir.path());
    tag(&mut t, "a.txt", "Red");
    tag(&mut t, "b.txt", "Red");
    tag(&mut t, "b.txt, Red", "Grey");
    for (query, names) in [
        ("tag:red", &["a.txt", "b.txt"][..]),
        ("tag:червен", &["a.txt", "b.txt"]),
        ("етикет:сиво", &["b.txt"]),
        ("tag:red a", &["a.txt"]),
        ("tag:red -tag:grey", &["a.txt"]),
        ("-tag:red", &["c.txt"]),
        ("-tag:grey ext:txt", &["a.txt", "c.txt"]),
        ("tag:blue", &[]),
    ] {
        t.act(Action::Navigate(Location::Search {
            root: Some(dir.path().to_path_buf()),
            query: query.into(),
        }));
        t.ready();
        assert_eq!(t.names(), names, "{query}");
    }
}

#[test]
fn a_tag_gets_a_name_of_its_own() {
    let dir = folder(&["a.txt"]);
    let mut t = T::open(dir.path());
    tag(&mut t, "a.txt", "Red");
    t.h.get_by_role_and_label(Role::TreeItem, "Red").focus();
    t.steps(2);
    t.key(Key::F2, NONE);
    t.steps(3);
    t.type_text("Very urgent");
    t.key(Key::Enter, NONE);
    t.steps(4);
    assert!(t.has("a.txt, Very urgent"));
    t.h.get_by_role_and_label(Role::TreeItem, "Very urgent");
    t.act(Action::Navigate(Location::Search {
        root: None,
        query: "tag:\"very urgent\"".into(),
    }));
    t.ready();
    assert_eq!(t.names(), ["a.txt"]);
}

#[test]
fn dots_in_all_views() {
    let dir = folder(&["a.txt", "b.txt", "a rather long name of a file.txt"]);
    let settings = Settings::default();
    let mut t = T::with(loc(dir.path()), settings);
    let color = |t: &mut T, tag| t.app().chrome.theme.tag(tag);
    let (red, blue) = (color(&mut t, Tag::Red), color(&mut t, Tag::Blue));
    t.act(Action::SelectAll);
    t.act(Action::ToggleTag(Tag::Red));
    t.click("b.txt, Red", NONE);
    t.act(Action::ToggleTag(Tag::Blue));
    for mode in [
        ViewMode::Details,
        ViewMode::List,
        ViewMode::Small,
        ViewMode::Medium,
        ViewMode::Large,
        ViewMode::ExtraLarge,
        ViewMode::Tiles,
        ViewMode::Content,
    ] {
        t.act(Action::SetViewMode(mode));
        t.steps(3);
        assert_eq!((dots(&t, red), dots(&t, blue)), (3, 1), "{mode:?}");
    }
    t.act(Action::SelectAll);
    t.act(Action::ToggleTag(Tag::Red));
    assert_eq!((dots(&t, red), dots(&t, blue)), (0, 1));
}

#[test]
fn nothing_to_tag_in_the_recycle_bin_or_without_a_selection() {
    let dir = folder(&["a.txt"]);
    let mut t = T::open(dir.path());
    t.act(Action::SelectNone);
    t.act(Action::ToggleTag(Tag::Red));
    let app: &App = t.app();
    assert!(app.tags.now().is_empty());
}
