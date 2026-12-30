//! Browsing: loading, sorting, selection, keyboard, navigation, views.
mod panes_common;
use eframe::egui::{Key, Modifiers, PointerButton, Rect, pos2, vec2};
use egui_kittest::kittest::Queryable;
use fx_app::Action;
use fx_app::state::LoadState;
use fx_core::Location;
use fx_core::settings::Settings;
use fx_core::view::{Column, GroupBy, ViewMode};
use panes_common::*;

const NONE: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::COMMAND;
const SHIFT: Modifiers = Modifiers::SHIFT;

#[test]
fn loads_and_sorts() {
    let dir = folder(&["b.txt", "a10.txt", "a2.txt", "sub/", "Alpha/"]);
    let mut t = T::open(dir.path());
    assert_eq!(t.names(), ["Alpha", "sub", "a2.txt", "a10.txt", "b.txt"]);
    assert!(t.has("a10.txt"));
    t.act(Action::SortBy(Column::Name));
    assert_eq!(t.names(), ["sub", "Alpha", "b.txt", "a10.txt", "a2.txt"]);
    t.act(Action::SetGroup(GroupBy::Type));
    assert!(!t.pane().view.groups.is_empty());
    assert!(t.has("a2.txt"));
}

#[test]
fn header_sorts_resizes_and_reorders() {
    let dir = folder(&["b.txt", "a.txt"]);
    let mut t = T::open(dir.path());
    let name = t.h.get_by_label("Name").rect();
    t.click_at(name.center(), PointerButton::Primary, NONE);
    t.steps(3);
    assert_eq!(t.names(), ["b.txt", "a.txt"]);
    // The column fills the free room until somebody drags one of the handles.
    let before = name.width();
    let edge = pos2(name.right(), name.center().y);
    t.drag(edge, edge + vec2(60.0, 0.0), NONE);
    let after = t.app().settings.columns[0].1;
    assert!((after - before - 60.0).abs() < 6.0, "{before} -> {after}");
    let size = t.h.get_by_label("Size").rect().center();
    let modified = t.h.get_by_label("Date modified").rect();
    t.drag(size, modified.left_center() + vec2(20.0, 0.0), NONE);
    let order: Vec<Column> = t.app().settings.columns.iter().map(|(c, _)| *c).collect();
    assert_eq!(
        order,
        [Column::Name, Column::Size, Column::Modified, Column::Type]
    );
    t.act(Action::AutoSizeColumns);
    assert!(t.app().settings.columns[0].1 < 200.0);
}

#[test]
fn mouse_selection() {
    let dir = folder(&["a", "b", "c", "d", "e"]);
    let mut t = T::open(dir.path());
    t.click("b", NONE);
    assert_eq!(t.selected(), ["b"]);
    assert_eq!(t.pane().selected_bytes, 1);
    t.click("d", SHIFT);
    assert_eq!(t.selected(), ["b", "c", "d"]);
    t.click("c", CTRL);
    assert_eq!(t.selected(), ["b", "d"]);
    t.click("e", CTRL);
    assert_eq!(t.selected(), ["b", "d", "e"]);
    // A plain click on a selected item reduces the selection on release.
    t.click("d", NONE);
    assert_eq!(t.selected(), ["d"]);
    let below = t.rect("e").center() + vec2(0.0, 200.0);
    t.click_at(below, PointerButton::Primary, NONE);
    assert!(t.selected().is_empty());
}

#[test]
fn check_boxes_toggle() {
    let dir = folder(&["a", "b", "c"]);
    let mut t = T::with(
        loc(dir.path()),
        Settings {
            show_checkboxes: true,
            ..Default::default()
        },
    );
    for name in ["a", "c"] {
        let at = t.rect(name).left_center() + vec2(26.0, 0.0);
        t.click_at(at, PointerButton::Primary, NONE);
        t.steps(25);
    }
    assert_eq!(t.selected(), ["a", "c"]);
}

#[test]
fn marquee_selects_in_every_view() {
    let dir = numbered(12, |i| format!("f{i:02}"));
    let mut t = T::open(dir.path());
    let start = t.rect("f03").left_center() + vec2(400.0, 0.0);
    let end = t.rect("f06").left_center() + vec2(300.0, 0.0);
    t.drag(start, end, NONE);
    assert_eq!(t.selected(), ["f03", "f04", "f05", "f06"]);
    // Ctrl toggles against the previous selection.
    let start = t.rect("f09").left_center() + vec2(400.0, 0.0);
    let end = t.rect("f05").left_center() + vec2(300.0, 0.0);
    t.drag(start, end, CTRL);
    assert_eq!(
        t.selected(),
        ["f03", "f04", "f07", "f08", "f09"].map(String::from)
    );

    t.h.set_size(vec2(1000.0, 800.0));
    let window = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0)).shrink(10.0);
    for mode in [
        ViewMode::Large,
        ViewMode::Medium,
        ViewMode::Small,
        ViewMode::List,
        ViewMode::Tiles,
    ] {
        t.act(Action::SelectNone);
        t.act(Action::SetViewMode(mode));
        t.steps(2);
        let from = t.rect("f11").left_bottom() + vec2(40.0, 8.0);
        assert!(window.contains(from), "{mode:?}");
        let to = t.rect("f00").min + vec2(14.0, 14.0);
        t.drag(from, to, NONE);
        assert_eq!(
            t.selected().first().map(String::as_str),
            Some("f00"),
            "{mode:?}"
        );
        assert!(t.selected().len() >= 4, "{mode:?}: {:?}", t.selected());
    }
}

#[test]
fn marquee_scrolls_at_the_edge() {
    let dir = numbered(400, |i| format!("f{i:03}"));
    let mut t = T::open(dir.path());
    let start = t.rect("f002").left_center() + vec2(400.0, 0.0);
    t.drag_start(start, pos2(start.x, 760.0), NONE);
    t.steps(60);
    assert!(!t.has("f002"), "scrolled away");
    let n = t.selected().len();
    assert!(n > 30, "{n}");
    assert_eq!(t.selected()[0], "f002");
    t.button(pos2(start.x, 760.0), PointerButton::Primary, false, NONE);
    t.steps(5);
    assert!(t.selected().len() >= n);
}

#[test]
fn keyboard_navigation() {
    let dir = numbered(200, |i| format!("file {i:03}"));
    let mut t = T::open(dir.path());
    t.key(Key::ArrowDown, NONE);
    assert_eq!(t.selected(), ["file 000"]);
    t.key(Key::ArrowDown, NONE);
    t.key(Key::ArrowDown, SHIFT);
    t.key(Key::ArrowDown, SHIFT);
    assert_eq!(t.selected(), ["file 001", "file 002", "file 003"]);
    // With Command the arrow opens, as in the Finder.
    if !cfg!(target_os = "macos") {
        t.key(Key::ArrowDown, CTRL);
        assert_eq!(t.focus().unwrap(), "file 004");
        assert_eq!(t.selected().len(), 3);
        t.key(Key::Space, CTRL);
        assert_eq!(t.selected().len(), 4);
    }
    t.key(Key::End, NONE);
    t.steps(2);
    assert_eq!(t.selected(), ["file 199"]);
    assert!(t.has("file 199"), "scrolled into view");
    assert!(!t.has("file 000"));
    t.key(Key::PageUp, NONE);
    t.steps(2);
    let at: usize = t.focus().unwrap()[5..].parse().unwrap();
    assert!((165..190).contains(&at), "{at}");
    t.key(Key::Home, SHIFT);
    assert_eq!(t.selected().len(), at + 1);
    t.act(Action::InvertSelection);
    assert_eq!(t.selected().len(), 199 - at);
    t.act(Action::SelectAll);
    assert_eq!(t.selected().len(), 200);
}

#[test]
fn type_ahead() {
    let dir = folder(&["apple", "banana", "bear", "berry", "cat"]);
    let mut t = T::open(dir.path());
    t.type_text("b");
    assert_eq!(t.selected(), ["banana"]);
    t.steps(70);
    t.type_text("b");
    assert_eq!(t.selected(), ["bear"], "one letter again: next item");
    t.type_text("e");
    t.type_text("r");
    assert_eq!(t.selected(), ["berry"]);
    t.steps(70);
    t.type_text("b");
    assert_eq!(t.selected(), ["banana"]);
    t.type_text("b");
    assert_eq!(t.selected(), ["bear"], "repeating a letter cycles");
}

#[test]
fn navigation_and_history() {
    let dir = folder(&["one/", "one/two/", "one/two/x.txt", "one/three/", "file"]);
    let mut t = T::open(dir.path());
    t.double_click("one");
    t.ready();
    assert_eq!(t.names(), ["three", "two"]);
    t.click("two", NONE);
    t.key(Key::Enter, NONE);
    t.steps(2);
    t.ready();
    assert_eq!(t.names(), ["x.txt"]);
    t.key(Key::Backspace, NONE);
    t.steps(2);
    t.ready();
    assert_eq!(t.selected(), ["two"], "back restores the focused item");
    t.act(Action::Forward);
    t.ready();
    assert_eq!(t.names(), ["x.txt"]);
    t.act(Action::Up);
    t.ready();
    assert_eq!(t.selected(), ["two"]);
    t.act(Action::Up);
    t.ready();
    assert_eq!(t.selected(), ["one"], "the folder we came from");
    t.act(Action::HistoryJump(-2));
    t.ready();
    assert_eq!(t.names(), ["x.txt"]);
    t.act(Action::Reveal(dir.path().join("file")));
    t.ready();
    assert_eq!(t.selected(), ["file"]);
    let at = t.at("one");
    t.click_at(at, PointerButton::Middle, NONE);
    t.steps(2);
    assert_eq!(t.app().tabs.len(), 2);
    assert_eq!(t.app().active_tab, 0);
}

#[test]
fn errors_offer_a_way_out() {
    let dir = folder(&["a/"]);
    let gone = dir.path().join("a").join("nothing here").join("deeper");
    let mut t = T::with(loc(&gone), Settings::default());
    assert!(
        matches!(&t.pane().load, LoadState::Failed(m) if m.contains("could not be found")),
        "{:?}",
        t.pane().load
    );
    t.steps(3);
    t.h.get_by_label("Go to the nearest folder").click();
    let parent = loc(dir.path().join("a"));
    t.wait("parent folder", |a| {
        *a.pane().location() == parent && a.pane().load == LoadState::Ready
    });
}

#[test]
fn filter() {
    let dir = folder(&["report.txt", "Report 2.doc", "photo.jpg"]);
    let mut t = T::open(dir.path());
    t.click("photo.jpg", NONE);
    t.act(Action::SetFilter("REP".into()));
    // At once, unless the folder happens to be read again at this moment.
    t.wait("filter", |a| {
        names(a.pane()) == ["Report 2.doc", "report.txt"]
    });
    assert!(
        t.selected().is_empty(),
        "items that are filtered out are not selected"
    );
    t.act(Action::SetFilter("*.jpg".into()));
    t.wait("pattern", |a| names(a.pane()) == ["photo.jpg"]);
    t.act(Action::SetFilter("nothing".into()));
    t.wait("nothing", |a| names(a.pane()).is_empty());
    t.act(Action::SetFilter(String::new()));
    t.wait("everything", |a| names(a.pane()).len() == 3);
}

#[test]
fn views_scroll_and_are_remembered() {
    let dir = numbered(300, |i| format!("n{i:03}.txt"));
    let mut t = T::open(dir.path());
    for mode in [
        ViewMode::ExtraLarge,
        ViewMode::Large,
        ViewMode::Medium,
        ViewMode::Small,
        ViewMode::List,
        ViewMode::Tiles,
        ViewMode::Content,
        ViewMode::Details,
    ] {
        t.act(Action::SetViewMode(mode));
        t.key(Key::Home, NONE);
        t.steps(2);
        assert!(t.has("n000.txt"), "{mode:?}");
        t.key(Key::End, NONE);
        t.steps(2);
        assert!(t.has("n299.txt"), "{mode:?}");
        assert!(!t.has("n000.txt"), "{mode:?} is virtualised");
    }
    t.act(Action::SetViewMode(ViewMode::Tiles));
    let start = t.pane().location().clone();
    t.act(Action::Navigate(Location::ThisPc));
    t.act(Action::Back);
    t.ready();
    assert_eq!(*t.pane().location(), start);
    assert_eq!(t.pane().folder_view.mode, ViewMode::Tiles);
}

#[test]
fn ctrl_wheel_changes_the_view() {
    use eframe::egui::{Event, MouseWheelSource, MouseWheelUnit, TouchPhase};
    let dir = folder(&["a", "b"]);
    let mut t = T::open(dir.path());
    let at = t.at("a");
    t.move_to(at);
    t.modifiers(CTRL);
    t.h.event(Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, 1.0),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: CTRL,
    });
    t.h.step();
    t.modifiers(NONE);
    assert_eq!(t.pane().folder_view.mode, ViewMode::List);
}

#[test]
fn right_click_selects_first() {
    let dir = folder(&["a", "b", "c"]);
    let mut t = T::open(dir.path());
    t.click("a", NONE);
    let at = t.at("c");
    t.click_at(at, PointerButton::Secondary, NONE);
    t.steps(2);
    assert_eq!(t.selected(), ["c"]);
}

#[test]
fn groups_collapse() {
    let dir = folder(&["a/", "b.txt", "c.txt"]);
    let mut t = T::open(dir.path());
    t.act(Action::SetGroup(GroupBy::Type));
    let header = t.rect("b.txt").left_top() + vec2(12.0, -12.0);
    t.click_at(header, PointerButton::Primary, NONE);
    t.steps(25);
    assert!(!t.has("b.txt"));
    t.click_at(header, PointerButton::Primary, NONE);
    t.steps(25);
    assert!(t.has("b.txt"));
    t.click_at(header + vec2(60.0, 0.0), PointerButton::Primary, NONE);
    assert_eq!(t.selected(), ["b.txt", "c.txt"]);
}

#[test]
fn dual_pane() {
    let dir = folder(&["sub/", "sub/inner.txt", "a.txt"]);
    let mut t = T::open(dir.path());
    t.act(Action::ToggleDualPane);
    assert_eq!(t.app().tab().panes.len(), 2);
    t.act(Action::SwitchPane);
    t.ready();
    t.act(Action::Navigate(loc(dir.path().join("sub"))));
    t.ready();
    assert_eq!(names(&t.app().tab().panes[0]), ["sub", "a.txt"]);
    assert_eq!(names(&t.app().tab().panes[1]), ["inner.txt"]);
    t.click("a.txt", NONE);
    assert_eq!(t.app().tab().active, 0, "a click activates the pane");
    assert_eq!(t.selected(), ["a.txt"]);
    t.act(Action::SwitchPane);
    t.act(Action::ToggleDualPane);
    assert_eq!(t.app().tab().panes.len(), 1);
    assert_eq!(t.names(), ["inner.txt"], "the active pane stays");
}

#[test]
fn nothing_is_repainted_without_need() {
    let dir = numbered(50, |i| format!("f{i}"));
    let mut t = T::open(dir.path());
    t.click("f3", NONE);
    for mode in [ViewMode::Details, ViewMode::Large] {
        t.act(Action::SetViewMode(mode));
        // Icons may arrive late on a busy machine; endless repainting would never settle.
        let begin = std::time::Instant::now();
        while t.h.run_ok().is_none() {
            assert!(
                begin.elapsed().as_secs() < 20,
                "{mode:?}: {:?}",
                t.h.ctx.repaint_causes()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[test]
fn scrolls_with_the_wheel_and_keeps_its_place() {
    use eframe::egui::{Event, MouseWheelSource, MouseWheelUnit, TouchPhase};
    let dir = numbered(300, |i| format!("m{i:03}"));
    let mut t = T::open(dir.path());
    let at = t.at("m005");
    t.move_to(at);
    for _ in 0..5 {
        t.h.event(Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, -20.0),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: NONE,
        });
        t.h.step();
    }
    t.steps(60);
    assert!(!t.has("m005"));
    let top = (0..300)
        .map(|i| format!("m{i:03}"))
        .find(|n| t.has(n))
        .unwrap();
    let before = t.rect(&top).top();
    // New files above the visible part must not move it.
    add(dir.path(), &["a1", "a2", "a3"]);
    t.wait("new files", |a| a.pane().view.order.len() == 303);
    t.steps(3);
    assert!((t.rect(&top).top() - before).abs() < 1.5);
}

#[cfg(windows)]
#[test]
fn the_entry_in_the_menu_of_windows_explorer_is_off_until_wanted() {
    use fx_shell::register::Entry;
    let mut t = T::with(Location::ThisPc, Settings::default());
    t.act(Action::ShowSettings);
    t.steps(5);
    let text = "Offer “Open in Faster File Explorer” in the menu of folders and drives";
    for expected in [Entry::Off, Entry::On, Entry::Off] {
        assert_eq!(fx_app::panes::menu_entry(t.app()), Some(expected));
        t.h.get_by_label(text).click_accesskit();
        t.steps(3);
    }
}

#[test]
fn dates_and_sizes_start_with_the_newest_and_largest() {
    use fx_core::view::Column;
    let dir = tempfile::tempdir().unwrap();
    for (name, size) in [("a", 10), ("b", 30), ("c", 20)] {
        std::fs::write(dir.path().join(name), vec![0u8; size]).unwrap();
    }
    let mut t = T::open(dir.path());
    t.act(Action::SortBy(Column::Size));
    assert_eq!(t.names(), ["b", "c", "a"]);
    t.act(Action::SortBy(Column::Size));
    assert_eq!(t.names(), ["a", "c", "b"]);
    t.act(Action::SortBy(Column::Name));
    assert_eq!(t.names(), ["a", "b", "c"]);
}

#[test]
fn the_keyboard_opens_menus_at_the_selected_item() {
    let dir = folder(&["a", "b", "c"]);
    let mut t = T::open(dir.path());
    t.click("b", Modifiers::NONE);
    // Far away from the item.
    t.move_to(pos2(900.0, 600.0));
    let row = t.rect("b");
    t.key(Key::Menu, Modifiers::NONE);
    t.steps(3);
    let menu = t.h.get_by_label("Copy as path").rect();
    assert!(
        menu.top() > row.top() && menu.left() < row.left() + 100.0,
        "{menu:?}"
    );
}

#[test]
fn escape_in_the_list_ends_the_filter() {
    let dir = folder(&["apple", "banana"]);
    let mut t = T::open(dir.path());
    t.act(Action::SetFilter("app".into()));
    assert_eq!(t.names(), ["apple"]);
    t.act(Action::FocusPane);
    t.key(Key::Escape, Modifiers::NONE);
    t.steps(3);
    assert_eq!(t.names(), ["apple", "banana"]);
}

#[test]
fn every_column_of_the_list_view_is_as_wide_as_its_own_names() {
    let long = "a name that needs far more room than all the others";
    let dir = numbered(60, |i| match i {
        59 => format!("{i:02} {long}"),
        _ => format!("{i:02}"),
    });
    let mut t = T::open(dir.path());
    t.act(Action::SetViewMode(ViewMode::List));
    t.steps(2);
    let last = format!("59 {long}");
    let first = t.rect("00").width();
    // Into view, all of it.
    t.click("00", NONE);
    t.key(Key::End, NONE);
    t.steps(3);
    let wide = t.rect(&last);
    assert!(
        first <= 150.0 && wide.width() > 300.0 && wide.right() <= 1000.0,
        "{first} {wide:?}"
    );
    // Without gaps, and every item is where it is drawn.
    let right = wide.right() - 20.0;
    t.act(Action::SelectNone);
    assert!(t.selected().is_empty());
    t.steps(25);
    t.click_at(pos2(right, wide.center().y), PointerButton::Primary, NONE);
    assert_eq!(t.selected(), std::slice::from_ref(&last));
    t.key(Key::ArrowLeft, NONE);
    let before = t.selected();
    let to = t.rect(&before[0]);
    assert_eq!((to.right(), to.top()), (wide.left(), wide.top()));
    t.key(Key::ArrowRight, NONE);
    assert_eq!(t.selected(), [last]);
}

#[test]
fn a_missing_folder_is_shown_when_it_comes_back() {
    let dir = folder(&["a"]);
    let missing = dir.path().join("stick");
    let mut t = T::open(dir.path());
    t.act(Action::Navigate(loc(missing.clone())));
    t.wait("failure", |a| matches!(a.pane().load, LoadState::Failed(_)));
    std::fs::create_dir(&missing).unwrap();
    std::fs::write(missing.join("inside"), "").unwrap();
    t.wait("the folder", |a| a.pane().load == LoadState::Ready);
    t.ready();
    assert_eq!(t.names(), ["inside"]);
    // From then on it is watched like any other.
    std::fs::write(missing.join("later"), "").unwrap();
    t.wait("the new file", |a| a.pane().view.order.len() == 2);
}
