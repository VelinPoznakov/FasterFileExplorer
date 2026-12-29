//! Headless tests of tabs, bars, dialogs, palette and shortcuts. They use temporary folders only and no window.
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Event, Key, Modifiers, Pos2, Vec2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fx_app::state::RunningOp;
use fx_app::{Action, App};
use fx_core::Location;
use fx_core::ops::{OpError, OpHandle, OpOutcome, OpProgress, OpRecord};
use fx_core::settings::{Settings, SidePane, StartWith, ThemeChoice};
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

type Ui = Harness<'static, Option<App>>;

const CTRL: Modifiers = Modifiers::COMMAND;

fn settings() -> Settings {
    // A stored window means "not the first start": pins of the real user are not taken over.
    Settings {
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        theme: ThemeChoice::Dark,
        ..Default::default()
    }
}

fn open_with(settings: Settings, folders: &[&Path], size: Vec2) -> Ui {
    let mut settings = Some(settings);
    let args: Vec<OsString> = folders.iter().map(Into::into).collect();
    let mut ui = Harness::builder()
        .with_size(size)
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    App::new(
                        ui.ctx(),
                        settings.take().unwrap_or_default(),
                        None,
                        0,
                        args.clone(),
                    )
                })
                .frame(ui);
            },
            None,
        );
    let n = folders.len();
    wait(&mut ui, "folders to load", |a| {
        n == 0 || !a.pane().entries.is_empty() || a.pane().load != fx_app::state::LoadState::Loading
    });
    ui
}

fn open(folders: &[&Path]) -> Ui {
    open_with(settings(), folders, vec2(1000.0, 700.0))
}

fn app(ui: &Ui) -> &App {
    ui.state().as_ref().expect("app")
}

fn push(ui: &mut Ui, action: Action) {
    ui.state_mut().as_mut().expect("app").push(action);
    ui.run_steps(3);
}

/// Background work needs real time.
fn wait(ui: &mut Ui, what: &str, done: impl Fn(&App) -> bool) {
    wait_ui(ui, what, |ui| done(app(ui)));
}

fn wait_ui(ui: &mut Ui, what: &str, done: impl Fn(&Ui) -> bool) {
    let start = Instant::now();
    loop {
        ui.run_steps(2);
        if done(ui) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn press(ui: &mut Ui, modifiers: Modifiers, key: Key) {
    ui.key_press_modifiers(modifiers, key);
    ui.run_steps(2);
}

fn click(ui: &mut Ui, label: &str) {
    ui.get_by_label(label).click();
    ui.run_steps(3);
}

fn type_text(ui: &mut Ui, text: &str) {
    ui.event(Event::Text(text.to_owned()));
    ui.run_steps(2);
}

fn folder(path: &Path) -> Location {
    Location::Folder(path.to_path_buf())
}

fn temp() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    // The long form: `%TEMP%` may contain an 8.3 name.
    for d in ["alpha", "beta"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
        std::fs::write(dir.path().join(d).join("inside.txt"), d).unwrap();
    }
    for f in ["one.txt", "two.txt", "three.log"] {
        std::fs::write(dir.path().join(f), f).unwrap();
    }
    dir
}

#[test]
fn tabs_open_close_move_and_reopen() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL, Key::T);
    assert_eq!(app(&ui).tabs.len(), 2);
    assert_eq!(app(&ui).active_tab, 1);
    assert_eq!(*app(&ui).pane().location(), Location::Home);

    press(&mut ui, CTRL, Key::Num1);
    assert_eq!(app(&ui).active_tab, 0);
    press(&mut ui, CTRL, Key::Num9);
    assert_eq!(app(&ui).active_tab, 1);
    press(&mut ui, CTRL, Key::Tab);
    assert_eq!(app(&ui).active_tab, 0);
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::Tab);
    assert_eq!(app(&ui).active_tab, 1);

    push(&mut ui, Action::MoveTab { from: 1, to: 0 });
    assert_eq!(app(&ui).active_tab, 0);
    assert_eq!(*app(&ui).pane().location(), Location::Home);

    // Close the folder tab with its button after activating it.
    press(&mut ui, CTRL, Key::Num2);
    let name = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    click(&mut ui, &format!("Close tab {name}"));
    assert_eq!(app(&ui).tabs.len(), 1);
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::T);
    assert_eq!(app(&ui).tabs.len(), 2);
    assert_eq!(*app(&ui).pane().location(), folder(dir.path()));

    push(&mut ui, Action::DuplicateTab(1));
    assert_eq!(app(&ui).tabs.len(), 3);
    push(&mut ui, Action::CloseOtherTabs(2));
    assert_eq!(app(&ui).tabs.len(), 1);
    assert_eq!(*app(&ui).pane().location(), folder(dir.path()));
}

#[test]
fn closing_the_last_tab_closes_the_window() {
    let mut ui = open(&[]);
    press(&mut ui, CTRL, Key::W);
    assert_eq!(app(&ui).tabs.len(), 1, "never empty");
    ui.state_mut().as_mut().unwrap().push(Action::CloseTab(0));
    ui.step();
    let root = &ui.output().viewport_output[&egui::ViewportId::ROOT];
    assert!(
        root.commands
            .iter()
            .any(|c| matches!(c, egui::ViewportCommand::Close))
    );
}

#[test]
fn breadcrumbs_navigate() {
    let dir = temp();
    let deep = dir.path().join("alpha");
    let mut ui = open(&[&deep]);
    let name = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    ui.get_by_role_and_label(Role::Link, &name).click();
    wait(&mut ui, "navigation", |a| {
        *a.pane().location() == folder(dir.path())
    });

    // The chevron lists the sub-folders.
    ui.get_by_label(&format!("Folders in {name}")).click();
    wait_ui(&mut ui, "sub-folders", |ui| {
        ui.query_by_role_and_label(Role::MenuItem, "beta").is_some()
    });
    ui.get_by_role_and_label(Role::MenuItem, "beta").click();
    wait(&mut ui, "navigation", |a| {
        *a.pane().location() == folder(&dir.path().join("beta"))
    });
}

#[test]
fn address_is_edited_completed_and_checked() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL, Key::L);
    assert!(app(&ui).chrome.captures_keyboard(&ui.ctx));
    let shown = ui.get_by_label("Address").value().unwrap_or_default();
    assert_eq!(Path::new(&shown), dir.path());

    // Everything is selected, so typing replaces it. Tab completes from the disk.
    type_text(&mut ui, &format!("{}\\alp", dir.path().display()));
    wait_ui(&mut ui, "completion", |ui| {
        ui.query_by_role_and_label(Role::ListBoxOption, "alpha")
            .is_some()
    });
    press(&mut ui, Modifiers::NONE, Key::Tab);
    assert_eq!(
        ui.get_by_label("Address").value().unwrap_or_default(),
        format!("{}\\alpha\\", dir.path().display())
    );
    press(&mut ui, Modifiers::NONE, Key::Enter);
    wait(&mut ui, "navigation", |a| {
        fx_core::location::same_path(
            a.pane().location().folder().unwrap(),
            &dir.path().join("alpha"),
        )
    });
    assert!(!app(&ui).chrome.captures_keyboard(&ui.ctx));

    // Something that does not exist: a message, and we stay where we are.
    press(&mut ui, Modifiers::ALT, Key::D);
    type_text(&mut ui, "no-such-folder-here");
    press(&mut ui, Modifiers::NONE, Key::Enter);
    wait_ui(&mut ui, "error message", |ui| {
        ui.query_by_label_contains("Cannot find 'no-such-folder-here'")
            .is_some()
    });

    // Esc gives up.
    press(&mut ui, Modifiers::NONE, Key::F4);
    assert!(ui.query_by_label("Address").is_some());
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("Address").is_none());
}

#[test]
fn search_box_filters_the_folder() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL, Key::F);
    type_text(&mut ui, "o.txt");
    wait(&mut ui, "filter", |a| {
        a.pane().filter == "o.txt" && a.pane().view.order.len() == 1
    });
    assert_eq!(
        &*app(&ui).pane().entries[app(&ui).pane().view.order[0] as usize].name,
        "two.txt"
    );
    // Letters typed into the box must not reach the list or trigger shortcuts.
    press(&mut ui, Modifiers::NONE, Key::Escape);
    wait(&mut ui, "cleared filter", |a| {
        a.pane().filter.is_empty() && a.pane().view.order.len() == 5
    });
}

#[test]
fn shortcuts_leave_text_fields_alone() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL, Key::A);
    assert_eq!(app(&ui).pane().selection.len(), 5);
    push(&mut ui, Action::SelectNone);

    press(&mut ui, CTRL, Key::F);
    type_text(&mut ui, "abc");
    press(&mut ui, CTRL, Key::A);
    assert_eq!(
        app(&ui).pane().selection.len(),
        0,
        "Ctrl+A selects the text"
    );
    let hidden = app(&ui).settings.show_hidden;
    press(&mut ui, CTRL, Key::H);
    assert_eq!(app(&ui).settings.show_hidden, hidden);
    // Tabs still work from there.
    press(&mut ui, CTRL, Key::T);
    assert_eq!(app(&ui).tabs.len(), 2);
}

#[test]
fn navigation_keys_and_mouse_buttons() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    push(&mut ui, Action::Navigate(folder(&dir.path().join("alpha"))));
    press(&mut ui, Modifiers::ALT, Key::ArrowLeft);
    assert_eq!(*app(&ui).pane().location(), folder(dir.path()));
    press(&mut ui, Modifiers::ALT, Key::ArrowRight);
    assert_eq!(
        *app(&ui).pane().location(),
        folder(&dir.path().join("alpha"))
    );
    for (button, expected) in [
        (egui::PointerButton::Extra1, dir.path().to_path_buf()),
        (egui::PointerButton::Extra2, dir.path().join("alpha")),
    ] {
        for pressed in [true, false] {
            ui.event(Event::PointerButton {
                pos: Pos2::new(600.0, 400.0),
                button,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        ui.run_steps(3);
        assert_eq!(*app(&ui).pane().location(), folder(&expected));
    }
    press(&mut ui, Modifiers::ALT, Key::ArrowUp);
    assert_eq!(*app(&ui).pane().location(), folder(dir.path()));
}

#[test]
fn view_shortcuts() {
    use fx_core::view::ViewMode;
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::Num2);
    assert_eq!(app(&ui).pane().folder_view.mode, ViewMode::Large);
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::Num6);
    assert_eq!(app(&ui).pane().folder_view.mode, ViewMode::Details);
    press(&mut ui, Modifiers::ALT, Key::P);
    assert_eq!(app(&ui).settings.side_pane, SidePane::Preview);
}

#[test]
fn palette_finds_and_runs_commands() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::P);
    assert!(app(&ui).chrome.captures_keyboard(&ui.ctx));
    type_text(&mut ui, "theme light");
    press(&mut ui, Modifiers::NONE, Key::Enter);
    ui.run_steps(3);
    assert_eq!(app(&ui).settings.theme, ThemeChoice::Light);
    assert!(!app(&ui).chrome.theme.dark);
    assert!(ui.query_by_label("Command palette").is_none());

    // Go to a typed path.
    press(&mut ui, CTRL, Key::P);
    type_text(&mut ui, &dir.path().join("beta").display().to_string());
    press(&mut ui, Modifiers::NONE, Key::Enter);
    wait(&mut ui, "navigation", |a| {
        *a.pane().location() == folder(&dir.path().join("beta"))
    });

    press(&mut ui, CTRL | Modifiers::SHIFT, Key::P);
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("Command palette").is_none());
}

#[test]
fn permanent_deletion_defaults_to_cancel() {
    let dir = temp();
    let file = dir.path().join("one.txt");
    let mut ui = open(&[dir.path()]);
    let ask = Action::ConfirmDelete {
        paths: vec![file.clone()],
        permanent: true,
    };
    push(&mut ui, ask.clone());
    assert!(ui.query_by_label_contains("delete \"one.txt\"").is_some());
    assert!(ui.get_by_label("Cancel").is_focused());
    press(&mut ui, Modifiers::NONE, Key::Enter);
    ui.run_steps(5);
    assert!(ui.query_by_label("Delete permanently").is_none(), "closed");
    assert!(file.exists());

    push(&mut ui, ask);
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("Delete permanently").is_none());
    assert!(file.exists());
    assert!(app(&ui).ops.is_empty());
}

#[test]
fn emptying_the_recycle_bin_defaults_to_cancel() {
    let mut ui = open(&[]);
    push(&mut ui, Action::ConfirmEmptyRecycleBin);
    assert!(ui.get_by_label("Cancel").is_focused());
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("Cancel").is_none());
    assert!(app(&ui).ops.is_empty());
}

#[test]
fn dialogs_trap_the_focus() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    push(
        &mut ui,
        Action::ConfirmDelete {
            paths: vec![dir.path().join("one.txt")],
            permanent: true,
        },
    );
    for _ in 0..7 {
        press(&mut ui, Modifiers::NONE, Key::Tab);
        let inside = ui.get_by_label("Cancel").is_focused()
            || ui.get_by_label("Delete permanently").is_focused();
        assert!(inside, "Tab must stay in the dialog");
    }
    // Shortcuts do not work behind a dialog.
    press(&mut ui, CTRL, Key::T);
    assert_eq!(app(&ui).tabs.len(), 1);
}

#[test]
fn settings_apply_immediately() {
    let dir = temp();
    std::fs::write(dir.path().join("hidden.txt"), "").unwrap();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL, Key::Comma);
    click(&mut ui, "Compact view");
    assert!(app(&ui).settings.compact);
    assert!(app(&ui).chrome.theme.row_height < 25.0);
    click(&mut ui, "Light");
    assert!(!app(&ui).chrome.theme.dark);
    click(&mut ui, "Show file name extensions");
    assert!(!app(&ui).settings.show_extensions);
    click(&mut ui, "Close");
    assert!(ui.query_by_label("Compact view").is_none());
}

#[test]
fn bulk_rename_end_to_end() {
    let dir = temp();
    std::fs::remove_dir_all(dir.path().join("alpha")).unwrap();
    std::fs::remove_dir_all(dir.path().join("beta")).unwrap();
    let mut ui = open(&[dir.path()]);
    push(&mut ui, Action::SelectAll);
    push(&mut ui, Action::Rename);
    wait_ui(&mut ui, "dialog", |ui| {
        ui.query_by_role_and_label(Role::TextInput, "New name")
            .is_some()
    });
    assert!(
        ui.get_by_role_and_label(Role::TextInput, "New name")
            .is_focused()
    );
    type_text(&mut ui, "trip");
    wait_ui(&mut ui, "preview", |ui| {
        ui.query_by_label_contains("trip (3)").is_some()
    });
    press(&mut ui, Modifiers::NONE, Key::Enter);
    wait_ui(&mut ui, "renamed files", |_| {
        dir.path().join("trip (1).txt").exists() || dir.path().join("trip (1).log").exists()
    });
    wait(&mut ui, "operation to finish", |a| a.ops.is_empty());
    let mut names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 3);
    assert!(names.iter().all(|n| n.starts_with("trip (")), "{names:?}");
}

#[test]
fn bulk_rename_flags_problems() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    push(&mut ui, Action::SelectAll);
    push(&mut ui, Action::ShowBulkRename);
    click(&mut ui, "Find and replace");
    ui.get_by_role_and_label(Role::TextInput, "Find").click();
    ui.run_steps(2);
    type_text(&mut ui, "one");
    ui.get_by_role_and_label(Role::TextInput, "Replace with")
        .click();
    ui.run_steps(2);
    type_text(&mut ui, "two");
    wait_ui(&mut ui, "problem", |ui| {
        ui.query_by_label_contains("a problem").is_some()
            || ui.query_by_label_contains("have problems").is_some()
    });
    press(&mut ui, Modifiers::NONE, Key::Enter);
    assert!(app(&ui).ops.is_empty());
    assert!(
        ui.query_by_role_and_label(Role::TextInput, "Find")
            .is_some(),
        "stays open"
    );
    assert!(dir.path().join("one.txt").exists());
}

#[test]
fn context_menu_opens_and_closes() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    push(
        &mut ui,
        Action::ContextMenu {
            pos: Pos2::new(500.0, 300.0),
            background: true,
        },
    );
    assert!(ui.query_by_label("Open terminal here").is_some());
    assert!(app(&ui).chrome.captures_keyboard(&ui.ctx));
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("Open terminal here").is_none());

    push(&mut ui, Action::SelectAll);
    push(
        &mut ui,
        Action::ContextMenu {
            pos: Pos2::new(990.0, 690.0),
            background: false,
        },
    );
    let menu = ui.get_by_label("Compress to ZIP file").rect();
    assert!(
        menu.max.x <= 1000.0 && menu.max.y <= 700.0,
        "stays inside the window: {menu:?}"
    );
}

#[test]
fn pins_and_sidebar() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    push(&mut ui, Action::TogglePin(dir.path().join("beta")));
    assert_eq!(app(&ui).settings.pinned.len(), 1);
    ui.get_by_role_and_label(Role::TreeItem, "beta").click();
    wait(&mut ui, "navigation", |a| {
        *a.pane().location() == folder(&dir.path().join("beta"))
    });
    push(&mut ui, Action::TogglePin(dir.path().join("BETA")));
    assert!(
        app(&ui).settings.pinned.is_empty(),
        "unpinned whatever the case"
    );
    push(&mut ui, Action::ToggleSidebar);
    assert!(ui.query_by_role_and_label(Role::TreeItem, "Home").is_none());
}

#[test]
fn preview_pane_shows_text() {
    let dir = temp();
    let mut ui = open_with(
        Settings {
            side_pane: SidePane::Preview,
            ..settings()
        },
        &[dir.path()],
        vec2(1100.0, 700.0),
    );
    push(&mut ui, Action::Reveal(dir.path().join("one.txt")));
    wait_ui(&mut ui, "text preview", |ui| {
        ui.query_by_label_contains("1 line").is_some()
    });
}

#[test]
fn every_window_size_works() {
    let dir = temp();
    for size in [
        vec2(1600.0, 900.0),
        vec2(700.0, 400.0),
        vec2(560.0, 360.0),
        vec2(300.0, 200.0),
        vec2(120.0, 90.0),
        vec2(20.0, 20.0),
    ] {
        let mut ui = open_with(
            Settings {
                side_pane: SidePane::Details,
                ..settings()
            },
            &[dir.path()],
            size,
        );
        for action in [
            Action::NewTab,
            Action::ActivateTab(0),
            Action::SelectAll,
            Action::FocusAddress,
            Action::FocusSearch,
            Action::ShowPalette,
        ] {
            push(&mut ui, action);
        }
        press(&mut ui, Modifiers::NONE, Key::Escape);
        for action in [
            Action::ShowSettings,
            Action::ShowShortcuts,
            Action::ShowBulkRename,
            Action::ConfirmEmptyRecycleBin,
        ] {
            push(&mut ui, action);
        }
        press(&mut ui, Modifiers::NONE, Key::Escape);
        push(
            &mut ui,
            Action::ContextMenu {
                pos: Pos2::new(5.0, 5.0),
                background: false,
            },
        );
    }
}

#[test]
fn many_tabs_scroll() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    for _ in 0..25 {
        push(&mut ui, Action::DuplicateTab(0));
    }
    push(&mut ui, Action::ActivateTab(25));
    ui.run_steps(4);
    let name = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let close = ui.get_by_label(&format!("Close tab {name}")).rect();
    assert!(
        close.max.x <= 1000.0 && close.min.x >= 0.0,
        "active tab is visible: {close:?}"
    );
}

#[test]
fn start_pages() {
    for (start, label) in [
        (StartWith::Home, "Pinned"),
        (StartWith::ThisPc, "Devices and drives"),
    ] {
        let ui = open_with(
            Settings {
                start_with: start,
                ..settings()
            },
            &[],
            vec2(900.0, 600.0),
        );
        assert!(ui.query_by_label(label).is_some(), "{label}");
    }
}

#[test]
fn idle_without_repaints() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    wait_ui(&mut ui, "quiet", |ui| {
        ui.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay > Duration::from_secs(1)
    });
}

/// An operation that runs until the test ends it.
fn fake_operation(ui: &mut Ui, label: &str) -> (OpHandle, crossbeam_channel::Sender<OpOutcome>) {
    let (tx, outcome) = crossbeam_channel::bounded(1);
    let progress = OpProgress {
        current: "big.iso".into(),
        done: 25 << 20,
        total: 100 << 20,
        in_bytes: true,
    };
    let handle = OpHandle {
        progress: std::sync::Arc::new(parking_lot::Mutex::new(progress)),
        control: Default::default(),
        outcome,
    };
    let started = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
    let op = RunningOp {
        label: label.into(),
        handle: handle.clone(),
        started,
        inner: Default::default(),
    };
    ui.state_mut().as_mut().unwrap().ops.push(op);
    ui.run_steps(3);
    (handle, tx)
}

#[test]
fn operations_can_be_paused_and_cancelled() {
    let mut ui = open(&[]);
    let (op, tx) = fake_operation(&mut ui, "Copy 3 items");
    assert!(ui.query_by_label_contains("25.0 MB of 100 MB").is_some());
    click(&mut ui, "Pause operation");
    assert!(op.control.is_paused());
    click(&mut ui, "Resume operation");
    assert!(!op.control.is_paused());
    click(&mut ui, "Cancel operation");
    assert!(op.control.is_cancelled());
    tx.send(OpOutcome {
        aborted: true,
        ..Default::default()
    })
    .unwrap();
    wait_ui(&mut ui, "message", |ui| {
        ui.query_by_label("Copy 3 items cancelled").is_some()
    });
    assert!(app(&ui).ops.is_empty());
}

#[test]
fn failed_operations_list_their_errors() {
    let mut ui = open(&[]);
    let (_op, tx) = fake_operation(&mut ui, "Copy 2 items");
    let error = |n: &str| OpError {
        path: n.into(),
        message: format!("{n} is locked"),
    };
    tx.send(OpOutcome {
        errors: vec![error("a.txt"), error("b.txt")],
        ..Default::default()
    })
    .unwrap();
    wait_ui(&mut ui, "error list", |ui| {
        ui.query_by_label("Copy 2 items failed").is_some()
    });
    assert!(ui.query_by_label("b.txt is locked").is_some());
    press(&mut ui, Modifiers::NONE, Key::Enter);
    ui.run_steps(2);
    assert!(ui.query_by_label("b.txt is locked").is_none());

    // Part of it succeeded.
    let (_op, tx) = fake_operation(&mut ui, "Compress 2 items");
    let records = vec![OpRecord::Created {
        path: "x.zip".into(),
    }];
    tx.send(OpOutcome {
        records,
        errors: vec![error("link")],
        aborted: false,
    })
    .unwrap();
    wait_ui(&mut ui, "error list", |ui| {
        ui.query_by_label("Compress 2 items finished with 1 problem")
            .is_some()
    });
}

fn close_window(ui: &mut Ui) -> Vec<egui::ViewportCommand> {
    let root = ui
        .input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default();
    root.events.push(egui::ViewportEvent::Close);
    ui.step();
    ui.output().viewport_output[&egui::ViewportId::ROOT]
        .commands
        .clone()
}

#[test]
fn closing_while_busy_asks_first() {
    let mut ui = open(&[]);
    let (op, tx) = fake_operation(&mut ui, "Move 9 items");
    assert!(
        close_window(&mut ui)
            .iter()
            .any(|c| matches!(c, egui::ViewportCommand::CancelClose))
    );
    ui.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .clear();
    ui.run_steps(3);
    assert!(ui.get_by_label("Keep window open").is_focused());
    press(&mut ui, Modifiers::NONE, Key::Enter);
    ui.run_steps(2);
    assert!(!op.control.is_cancelled());
    assert!(ui.query_by_label("Keep window open").is_none());

    close_window(&mut ui);
    ui.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .clear();
    ui.run_steps(3);
    click(&mut ui, "Cancel and close");
    assert!(op.control.is_cancelled());
    assert!(
        ui.query_by_label("Close right now").is_some(),
        "waits for the engine"
    );
    tx.send(OpOutcome {
        aborted: true,
        ..Default::default()
    })
    .unwrap();
    wait_ui(&mut ui, "closing", |ui| {
        ui.query_by_label("Close right now").is_none()
    });
    // Now closing is no longer held up.
    fake_operation(&mut ui, "Another");
    assert!(
        !close_window(&mut ui)
            .iter()
            .any(|c| matches!(c, egui::ViewportCommand::CancelClose))
    );
}

#[test]
fn settings_are_written_in_the_background_and_at_exit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sub").join("settings.json");
    let mut ui = open(&[]);
    ui.state_mut().as_mut().unwrap().settings_file = Some(file.clone());
    push(&mut ui, Action::ToggleCompact);
    wait_ui(&mut ui, "saved file", |_| {
        file.exists() && Settings::load(&file).compact
    });
    let app = ui.state_mut().as_mut().unwrap();
    app.push(Action::ToggleCompact);
    ui.run_steps(2);
    ui.state_mut().as_mut().unwrap().shutdown();
    let saved = Settings::load(&file);
    assert!(!saved.compact);
    assert_eq!(saved.last_session, [Location::Home]);
}

#[test]
fn dropping_on_home_and_bin_is_translated() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    // Drag "beta" from the list and drop it on Home.
    let row = ui.get_by_role_and_label(Role::ListItem, "beta").rect();
    let from = row.left_center() + vec2(40.0, 0.0);
    let home = ui
        .get_by_role_and_label(Role::TreeItem, "Home")
        .rect()
        .center();
    ui.hover_at(from);
    ui.drag_at(from);
    ui.run_steps(2);
    for n in 1..=8 {
        ui.hover_at(from.lerp(home, n as f32 / 8.0));
        ui.run_steps(2);
    }
    assert!(
        ui.query_by_role_and_label(Role::TreeItem, "Home (drop to pin)")
            .is_some()
    );
    ui.drop_at(home);
    ui.run_steps(2);
    wait(&mut ui, "pin", |a| {
        a.settings.pinned == [dir.path().join("beta")]
    });
    assert!(dir.path().join("beta").exists());
}

/// With `NativeOptions::clipboard_shortcuts == false` the combinations arrive as plain keys.
#[test]
fn raw_clipboard_keys_reach_text_fields_and_files() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::P);
    type_text(&mut ui, "abc");
    press(&mut ui, CTRL, Key::A);
    press(&mut ui, CTRL, Key::X);
    assert_eq!(
        ui.get_by_label("Command palette")
            .value()
            .unwrap_or_default(),
        ""
    );
    press(&mut ui, Modifiers::NONE, Key::Escape);

    // Shift+Delete, which egui-winit reports as "cut", asks before deleting for good.
    push(&mut ui, Action::Reveal(dir.path().join("one.txt")));
    wait(&mut ui, "selection", |a| a.pane().selection.len() == 1);
    ui.event(Event::ModifiersChanged(Modifiers::SHIFT));
    ui.event(Event::Cut);
    ui.event(Event::ModifiersChanged(Modifiers::NONE));
    ui.run_steps(4);
    assert!(ui.get_by_label("Cancel").is_focused());
    assert!(dir.path().join("one.txt").exists());
}
