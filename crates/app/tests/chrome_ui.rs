//! Headless tests of tabs, bars, dialogs, palette and shortcuts. They use temporary folders only and no window.
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Event, Key, Modifiers, Pos2, Vec2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fx_app::panes::Engine;
use fx_app::state::{LoadState, RunningOp};
use fx_app::{Action, App};
use fx_core::Location;
use fx_core::ops::{
    Conflict, ConflictSide, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, Resolution, Wake,
};
use fx_core::settings::{Settings, SidePane, StartWith, ThemeChoice};
use fx_core::text::LINE_END;
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

#[path = "panes_common/fake.rs"]
mod fake;

type Ui = Harness<'static, Option<App>>;

const CTRL: Modifiers = Modifiers::COMMAND;

/// Goes from tab to tab: Command+Tab belongs to macOS.
const TABS: Modifiers = if cfg!(target_os = "macos") {
    Modifiers::CTRL
} else {
    CTRL
};

/// What these places are called.
const BIN: &str = if cfg!(target_os = "macos") {
    "Trash"
} else {
    "Recycle Bin"
};
const PC: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This PC"
};

fn settings() -> Settings {
    // A stored window means "not the first start": pins of the real user are not taken over.
    Settings {
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        theme: ThemeChoice::Dark,
        ..Default::default()
    }
}

fn open_with(settings: Settings, folders: &[&Path], size: Vec2) -> Ui {
    let mut ui = start(settings, folders, size, None);
    loaded(&mut ui, folders.len());
    ui
}

/// The very first frames.
fn start(
    settings: Settings,
    folders: &[&Path],
    size: Vec2,
    settings_file: Option<std::path::PathBuf>,
) -> Ui {
    let mut settings = Some(settings);
    let args: Vec<OsString> = folders.iter().map(Into::into).collect();
    Harness::builder()
        .with_size(size)
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    let mut app = App::new(
                        ui.ctx(),
                        settings.take().unwrap_or_default(),
                        settings_file.clone(),
                        0,
                        args.clone(),
                    );
                    // Neither the shell nor the user's Recycle Bin is touched.
                    let engine = Engine {
                        run: fake::runner(),
                        open: std::sync::Arc::new(|_| Ok(())),
                    };
                    fx_app::panes::set_engine(&mut app, engine);
                    app
                })
                .frame(ui);
            },
            None,
        )
}

fn loaded(ui: &mut Ui, n: usize) {
    wait(ui, "folders to load", |a| {
        let ready = a.pane().load == LoadState::Ready;
        n == 0 || (ready && !a.pane().view.order.is_empty())
    });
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
    press(&mut ui, TABS, Key::Tab);
    assert_eq!(app(&ui).active_tab, 0);
    press(&mut ui, TABS | Modifiers::SHIFT, Key::Tab);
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
    type_text(&mut ui, &dir.path().join("alp").to_string_lossy());
    wait_ui(&mut ui, "completion", |ui| {
        ui.query_by_role_and_label(Role::ListBoxOption, "alpha")
            .is_some()
    });
    press(&mut ui, Modifiers::NONE, Key::Tab);
    assert_eq!(
        ui.get_by_label("Address").value().unwrap_or_default(),
        dir.path().join("alpha").join("").to_string_lossy()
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

/// What only Windows can do is not offered anywhere else.
#[test]
fn commands_fit_the_system() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    for (typed, everywhere) in [("Map network drive", false), ("New window", true)] {
        press(&mut ui, CTRL | Modifiers::SHIFT, Key::P);
        type_text(&mut ui, typed);
        ui.run_steps(2);
        let offered = ui.query_all_by_label(typed).next().is_some();
        assert_eq!(offered, everywhere || cfg!(windows), "{typed}");
        press(&mut ui, Modifiers::NONE, Key::Escape);
    }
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
    assert!(app(&ui).chrome.theme.row_height < 30.0);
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
    wait(&mut ui, "operation to finish", |a| {
        fx_app::panes::working(a) == 0
    });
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
        let mut ui = open_with(
            Settings {
                start_with: start,
                ..settings()
            },
            &[],
            vec2(900.0, 600.0),
        );
        wait_ui(&mut ui, label, |ui| ui.query_by_label(label).is_some());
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
        not_undoable: false,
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

// ---- conflicts ----

fn conflict(name: &str, new: (u64, u64), old: (u64, u64), old_is_dir: bool) -> Conflict {
    let side = |dir: &str, (size, modified): (u64, u64), is_dir| ConflictSide {
        path: Path::new(dir).join(name),
        is_dir,
        size,
        modified: modified * 10_000_000 + 134_000_000_000_000_000,
    };
    Conflict {
        source: side("C:/from", new, false),
        target: side("C:/to", old, old_is_dir),
    }
}

fn some_conflicts() -> Vec<Conflict> {
    vec![
        conflict("newer.txt", (10, 2000), (20, 1000), false),
        conflict("older.txt", (10, 1000), (10, 2000), false),
        conflict("folder", (10, 2000), (0, 1000), true),
    ]
}

type Asked = std::thread::JoinHandle<Option<Vec<Resolution>>>;

/// The engine side: asks and waits.
fn ask(ui: &mut Ui, op: &OpHandle, list: Vec<Conflict>) -> Asked {
    let control = op.control.clone();
    let ctx = ui.ctx.clone();
    let wake: Wake = std::sync::Arc::new(move || ctx.request_repaint());
    let engine = std::thread::spawn(move || control.ask(list, &wake));
    wait_ui(ui, "question", |ui| ui.query_by_label("Skip all").is_some());
    // The dialog ignores Enter in its first moments.
    ui.run_steps(4);
    engine
}

#[test]
fn conflicts_are_skipped_by_default() {
    let mut ui = open(&[]);
    let (op, _tx) = fake_operation(&mut ui, "Copy 3 items");
    let engine = ask(&mut ui, &op, some_conflicts());
    assert!(ui.query_by_label("3 files already exist in to").is_some());
    assert!(
        ui.query_by_label("File operations").is_none(),
        "nothing covers the dialog"
    );
    assert!(ui.get_by_label("Skip all").is_focused());
    press(&mut ui, Modifiers::NONE, Key::Enter);
    assert_eq!(engine.join().unwrap(), Some(vec![Resolution::Skip; 3]));
    ui.run_steps(3);
    assert!(ui.query_by_label("Skip all").is_none());
    assert!(!op.control.is_cancelled());
}

#[test]
fn conflicts_quick_decisions() {
    use Resolution::{KeepBoth, Replace, Skip};
    for (button, expected) in [
        ("Replace all", vec![Replace, Replace, Skip]),
        ("Only replace older ones", vec![Replace, Skip, Skip]),
        ("Keep both", vec![KeepBoth; 3]),
    ] {
        let mut ui = open(&[]);
        let (op, _tx) = fake_operation(&mut ui, "Copy 3 items");
        let engine = ask(&mut ui, &op, some_conflicts());
        click(&mut ui, button);
        assert_eq!(engine.join().unwrap(), Some(expected), "{button}");
    }
}

#[test]
fn conflicts_are_decided_one_by_one_and_survive_the_close_question() {
    use Resolution::{KeepBoth, Replace, Skip};
    let mut ui = open(&[]);
    let (op, tx) = fake_operation(&mut ui, "Copy 3 items");
    let engine = ask(&mut ui, &op, some_conflicts());
    click(&mut ui, "Replace older.txt");
    click(&mut ui, "Keep both of folder");
    click(&mut ui, "Replace folder");

    // The window is closed meanwhile, but the user changes their mind.
    close_window(&mut ui);
    ui.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .clear();
    ui.run_steps(3);
    click(&mut ui, "Keep window open");
    assert!(ui.get_by_label("Skip all").is_focused());
    click(&mut ui, "Use these choices");
    assert_eq!(engine.join().unwrap(), Some(vec![Skip, Replace, KeepBoth]));

    // Closing for good releases a waiting engine.
    let engine = ask(&mut ui, &op, some_conflicts());
    close_window(&mut ui);
    ui.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .clear();
    ui.run_steps(3);
    click(&mut ui, "Cancel and close");
    assert_eq!(engine.join().unwrap(), None);
    tx.send(OpOutcome {
        aborted: true,
        ..Default::default()
    })
    .unwrap();
    wait_ui(&mut ui, "closing", |ui| {
        ui.query_by_label("Close right now").is_none()
    });
}

#[test]
fn escape_cancels_the_operation_and_the_next_one_asks() {
    let mut ui = open(&[]);
    let (first, _tx1) = fake_operation(&mut ui, "Copy A");
    let (second, _tx2) = fake_operation(&mut ui, "Copy B");
    let one = ask(&mut ui, &first, some_conflicts());
    let two = {
        let control = second.control.clone();
        std::thread::spawn(move || {
            let wake: Wake = std::sync::Arc::new(|| {});
            control.ask(vec![conflict("b.txt", (1, 1), (1, 1), false)], &wake)
        })
    };
    while second.control.question().is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert_eq!(one.join().unwrap(), None);
    assert!(first.control.is_cancelled());
    wait_ui(&mut ui, "second question", |ui| {
        ui.query_by_label("1 file already exists in to").is_some()
    });
    ui.run_steps(4);
    click(&mut ui, "Keep both");
    assert_eq!(two.join().unwrap(), Some(vec![Resolution::KeepBoth]));
    assert!(!second.control.is_cancelled());
}

#[test]
fn ten_thousand_conflicts_are_smooth() {
    let mut ui = open(&[]);
    let (op, _tx) = fake_operation(&mut ui, "Copy 10,000 items");
    let list = (0..10_000)
        .map(|n| conflict(&format!("file {n}.txt"), (n, n), (5, 5), false))
        .collect();
    let engine = ask(&mut ui, &op, list);
    let rows = ui.query_all_by_label_contains("Replace file").count();
    assert!(
        (1..40).contains(&rows),
        "only visible rows are built: {rows}"
    );
    let start = Instant::now();
    ui.run_steps(20);
    let per_frame = start.elapsed() / 20;
    // Generous: tests run unoptimised and side by side.
    assert!(per_frame < Duration::from_millis(100), "{per_frame:?}");
    click(&mut ui, "Skip all");
    assert_eq!(engine.join().unwrap().unwrap().len(), 10_000);
}

// ---- properties ----

fn show_properties(ui: &mut Ui, paths: Vec<std::path::PathBuf>) {
    fx_app::chrome::show_properties(ui.state_mut().as_mut().unwrap(), paths);
    ui.run_steps(3);
}

#[test]
fn properties_show_facts_without_moving_and_rename() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    show_properties(&mut ui, vec![dir.path().join("alpha")]);
    let ok = ui.get_by_label("OK").rect();
    assert!(ui.get_by_label("OK").is_focused());
    wait_ui(&mut ui, "sizes", |ui| {
        ui.query_by_label("Contains: 1 file, 0 folders").is_some()
            && ui.query_by_label("Size: 5 bytes (5 bytes)").is_some()
            && ui.query_by_label_contains("Calculating").is_none()
    });
    assert_eq!(
        ui.get_by_label("OK").rect(),
        ok,
        "nothing moves when the values arrive"
    );
    assert!(ui.get_by_label("OK").is_focused());
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("OK").is_none());

    show_properties(&mut ui, vec![dir.path().join("one.txt")]);
    ui.get_by_role_and_label(Role::TextInput, "Name").click();
    ui.run_steps(2);
    press(&mut ui, CTRL, Key::A);
    type_text(&mut ui, "a/b");
    press(&mut ui, Modifiers::NONE, Key::Enter);
    assert!(
        ui.query_by_label("OK").is_some(),
        "an invalid name is refused"
    );
    press(&mut ui, CTRL, Key::A);
    type_text(&mut ui, "renamed.txt");
    press(&mut ui, Modifiers::NONE, Key::Enter);
    wait_ui(&mut ui, "renamed file", |_| {
        dir.path().join("renamed.txt").exists()
    });
    assert!(!dir.path().join("one.txt").exists());
    wait(&mut ui, "operation to finish", |a| {
        fx_app::panes::working(a) == 0
    });
}

#[cfg(windows)]
#[test]
fn properties_change_attributes_of_several_items() {
    let dir = temp();
    let files = [dir.path().join("one.txt"), dir.path().join("two.txt")];
    let hidden = |p: &Path| fx_fs::list::stat(p).unwrap().is_hidden();
    let mut ui = open(&[dir.path()]);
    show_properties(&mut ui, files.to_vec());
    wait_ui(&mut ui, "facts", |ui| {
        ui.query_by_label("Kind: ...").is_none()
    });
    click(&mut ui, "Hidden");
    click(&mut ui, "OK");
    wait_ui(&mut ui, "attributes", |_| files.iter().all(|f| hidden(f)));
}

// ---- nothing moves ----

#[test]
fn sidebar_and_start_page_do_not_shift_while_loading() {
    // Both wait 3 s for drives and special folders and then show what is there. On a completely overloaded machine the
    // rest arrives even later and may move things: such a run says nothing.
    let conclusive = (0..5).any(|_| {
        let start = Instant::now();
        match first_shift() {
            None => true,
            Some(what) if start.elapsed() < Duration::from_secs(3) => panic!("{what} moved"),
            Some(_) => false,
        }
    });
    assert!(conclusive, "the machine was too busy five times in a row");
}

/// Label of the first thing that changes its place while the app starts.
fn first_shift() -> Option<&'static str> {
    let mut settings = settings();
    let dir = temp();
    settings.pinned = vec![dir.path().join("alpha")];
    settings.recent_folders = vec![dir.path().join("beta")];
    let mut ui = open_with(settings, &[], vec2(1000.0, 800.0));
    let place =
        |ui: &Ui, role, label: &str| ui.query_by_role_and_label(role, label).map(|n| n.rect());
    let watched = [
        (Role::TreeItem, "alpha"),
        (Role::TreeItem, BIN),
        (Role::TreeItem, PC),
        (Role::Button, "beta"),
    ];
    let mut first = [None; 4];
    let start = Instant::now();
    let mut complete: Option<Instant> = None;
    // Some more time after everything has shown up.
    while complete.is_none_or(|t| t.elapsed() < Duration::from_millis(400)) {
        assert!(start.elapsed() < Duration::from_secs(20), "{first:?}");
        ui.run_steps(1);
        for (seen, (role, label)) in first.iter_mut().zip(watched) {
            let now = place(&ui, role, label);
            if let (Some(was), Some(now)) = (*seen, now)
                && was != now
            {
                return Some(label);
            }
            *seen = seen.or(now);
        }
        if complete.is_none() && first.iter().all(Option::is_some) {
            complete = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

#[test]
fn details_pane_buttons_stay_put() {
    let dir = temp();
    let mut ui = open_with(
        Settings {
            side_pane: SidePane::Details,
            ..settings()
        },
        &[dir.path()],
        vec2(1100.0, 800.0),
    );
    push(&mut ui, Action::Reveal(dir.path().join("alpha")));
    wait_ui(&mut ui, "details", |ui| {
        ui.query_by_role_and_label(Role::Button, "Properties")
            .is_some()
    });
    let at = ui.get_by_role_and_label(Role::Button, "Properties").rect();
    wait_ui(&mut ui, "size", |ui| {
        ui.query_by_label("5 bytes in 1 file").is_some()
    });
    assert_eq!(
        ui.get_by_role_and_label(Role::Button, "Properties").rect(),
        at
    );
}

#[test]
fn finished_operations_keep_their_line_under_the_pointer() {
    let mut ui = open(&[]);
    let (_a, tx) = fake_operation(&mut ui, "Copy A");
    let (_b, _tx) = fake_operation(&mut ui, "Copy B");
    let line = ui.get_by_label("Copy A").rect();
    let hide = ui.get_by_label("Hide").rect();
    assert!(
        hide.max.y < ui.get_by_label("Copy B").rect().min.y && line.max.y < 700.0 - 34.0,
        "the panel grows"
    );
    ui.hover_at(line.center());
    ui.run_steps(2);
    tx.send(OpOutcome::default()).unwrap();
    wait_ui(&mut ui, "end", |ui| ui.query_by_label("Done").is_some());
    let b = ui.get_by_label("Copy B").rect();
    assert_eq!(ui.get_by_label("Copy A").rect(), line);
    ui.hover_at(Pos2::new(300.0, 300.0));
    ui.run_steps(3);
    assert!(ui.query_by_label("Copy A").is_none());
    assert!(ui.query_by_label("Copy B").is_some() && b.is_finite());
}

#[test]
fn folders_whose_contents_are_indexed() {
    let dir = temp();
    let deep = dir.path().join("alpha");
    let mut ui = open_with(settings(), &[&deep], vec2(1000.0, 800.0));
    assert!(!app(&ui).settings.content_index, "off unless asked for");
    push(&mut ui, Action::ShowSettings);
    let add = "Add the current folder";
    // It is further down than the dialog is high.
    let click = |ui: &mut Ui, label: &str| {
        ui.get_by_role_and_label(Role::Button, label).scroll_to_me();
        ui.run_steps(20);
        ui.get_by_role_and_label(Role::Button, label).click();
        ui.run_steps(3);
    };
    click(&mut ui, add);
    let folders = |ui: &Ui| app(ui).settings.content_folders.clone();
    assert_eq!(folders(&ui), std::slice::from_ref(&deep));
    assert!(app(&ui).settings.content_index);
    // It is on the list already: nothing happens.
    click(&mut ui, add);
    assert_eq!(folders(&ui).len(), 1);
    // The folder above contains it.
    push(&mut ui, Action::Navigate(folder(dir.path())));
    push(&mut ui, Action::ShowSettings);
    click(&mut ui, add);
    assert_eq!(folders(&ui), [dir.path().to_path_buf()]);
    let remove = format!("Remove {} from the list", dir.path().display());
    click(&mut ui, &remove);
    assert!(folders(&ui).is_empty());
}

// ---- repaints ----

fn repaint_delay(ui: &Ui) -> Duration {
    ui.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay
}

#[test]
fn open_dialogs_and_pages_are_idle() {
    let dir = temp();
    for action in [
        Action::ShowSettings,
        Action::ShowShortcuts,
        Action::ShowPalette,
        Action::ConfirmDelete {
            paths: vec![dir.path().join("one.txt")],
            permanent: true,
        },
        Action::ContextMenu {
            pos: Pos2::new(400.0, 300.0),
            background: true,
        },
        Action::NewTab,
    ] {
        let mut ui = open(&[dir.path()]);
        let name = format!("{action:?}");
        push(&mut ui, action);
        wait_ui(&mut ui, &name, |ui| {
            repaint_delay(ui) > Duration::from_secs(1)
        });
    }
    let mut ui = open(&[dir.path()]);
    show_properties(&mut ui, vec![dir.path().join("alpha")]);
    wait_ui(&mut ui, "properties", |ui| {
        repaint_delay(ui) > Duration::from_secs(1)
    });
}

#[test]
fn animations_are_slow_and_stop_when_nobody_looks() {
    let mut ui = open(&[]);
    let (op, _tx) = fake_operation(&mut ui, "Copy");
    // An unknown total is shown by a moving block.
    op.progress.lock().total = 0;
    ui.run_steps(10);
    wait_ui(&mut ui, "calm", |ui| {
        repaint_delay(ui) >= Duration::from_millis(15)
    });
    assert!(
        repaint_delay(&ui) <= Duration::from_millis(400),
        "{:?}",
        repaint_delay(&ui)
    );

    let hide = |ui: &mut Ui| {
        let root = ui
            .input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default();
        root.minimized = Some(true);
        root.occluded = Some(false);
        ui.step();
    };
    hide(&mut ui);
    hide(&mut ui);
    let start = Instant::now();
    while repaint_delay(&ui) < Duration::from_secs(1) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "still repainting while minimised"
        );
        hide(&mut ui);
    }
    // Paused: nothing changes, nothing is drawn.
    let root = ui
        .input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default();
    root.minimized = Some(false);
    op.control.set_paused(true);
    wait_ui(&mut ui, "pause", |ui| {
        repaint_delay(ui) > Duration::from_secs(1)
    });
}

#[test]
fn long_lists_use_the_room_they_have() {
    let dir = temp();
    for n in 0..40 {
        std::fs::create_dir(dir.path().join(format!("folder {n}"))).unwrap();
    }
    let mut ui = open(&[dir.path()]);
    let name = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    ui.get_by_label(&format!("Folders in {name}")).click();
    let rows = |ui: &Ui| ui.query_all_by_role(Role::MenuItem).count();
    wait_ui(&mut ui, "list", |ui| rows(ui) >= 12);
    press(&mut ui, Modifiers::NONE, Key::Escape);

    // The palette shrinks and grows again with the number of hits.
    press(&mut ui, CTRL | Modifiers::SHIFT, Key::P);
    let hits = |ui: &Ui| ui.query_all_by_role(Role::ListBoxOption).count();
    let all = hits(&ui);
    assert!(all >= 10, "{all}");
    type_text(&mut ui, "reopen closed");
    ui.run_steps(3);
    assert!(hits(&ui) < all);
    press(&mut ui, CTRL, Key::A);
    press(&mut ui, Modifiers::NONE, Key::Backspace);
    ui.run_steps(4);
    assert_eq!(hits(&ui), all);
}

// ---- what is remembered ----

#[cfg(windows)]
#[test]
fn the_second_start_shows_the_sidebar_at_once() {
    let dir = temp();
    let file = dir.path().join("profile").join("settings.json");
    let size = vec2(1000.0, 700.0);
    let mut ui = start(settings(), &[dir.path()], size, Some(file.clone()));
    let drive = |ui: &Ui| {
        ui.query_all_by_role(Role::TreeItem)
            .any(|n| format!("{n:?}").contains("C:"))
    };
    wait_ui(&mut ui, "drives", drive);
    // Written soon, not only at exit.
    wait_ui(&mut ui, "remembered lists", |_| {
        file.with_file_name("places.json").exists()
    });
    ui.run_steps(5);
    ui.state_mut().as_mut().unwrap().shutdown();

    let mut ui = start(settings(), &[dir.path()], size, Some(file));
    let place = |ui: &Ui, label: &str| {
        ui.query_by_role_and_label(Role::TreeItem, label)
            .map(|n| n.rect())
    };
    let first: Vec<_> = [BIN, PC, "Network"].map(|l| place(&ui, l)).into();
    assert!(
        first.iter().all(Option::is_some),
        "not in the first frame: {first:?}"
    );
    assert!(drive(&ui));
    // The check after 1.5 s finds the same and moves nothing.
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_millis(2500) {
        ui.run_steps(1);
        let now: Vec<_> = [BIN, PC, "Network"].map(|l| place(&ui, l)).into();
        assert_eq!(now, first);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn view_changes_are_saved_without_an_exit() {
    let dir = temp();
    let file = dir.path().join("profile").join("settings.json");
    let mut ui = start(
        settings(),
        &[dir.path()],
        vec2(1000.0, 700.0),
        Some(file.clone()),
    );
    loaded(&mut ui, 1);
    push(&mut ui, Action::SetViewMode(fx_core::view::ViewMode::Large));
    wait_ui(&mut ui, "saved view", |_| {
        file.exists()
            && Settings::load(&file).view_for(dir.path()).mode == fx_core::view::ViewMode::Large
    });
}

#[test]
fn about_names_product_license_and_home() {
    let mut ui = open(&[]);
    press(&mut ui, CTRL, Key::Comma);
    click(&mut ui, "About");
    assert!(ui.query_by_label("Faster File Explorer").is_some());
    assert!(ui.query_by_label_contains("MIT license").is_some());
    assert!(
        ui.query_by_role_and_label(
            Role::Link,
            "https://github.com/VelinPoznakov/FasterFileExplorer"
        )
        .is_some()
    );
    let libraries = "Libraries and fonts inside, and their licenses";
    assert!(
        ui.query_by_role_and_label(Role::Link, libraries).is_some(),
        "what the licenses of others ask for"
    );
    assert!(ui.get_by_label("Close").is_focused());
}

// ---- the design ----

#[test]
fn narrow_windows_lay_the_sidebar_over_the_list() {
    let dir = temp();
    let mut ui = open_with(settings(), &[dir.path()], vec2(560.0, 600.0));
    let tree = |ui: &Ui| ui.query_all_by_role(Role::TreeItem).count();
    assert_eq!(tree(&ui), 0);
    click(&mut ui, "Sidebar");
    // The drives may still be on their way.
    wait_ui(&mut ui, "places", |ui| tree(ui) > 1);
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert_eq!(tree(&ui), 0);
    click(&mut ui, "Sidebar");
    ui.query_by_role_and_label(Role::TreeItem, PC)
        .expect("This PC")
        .click();
    ui.run_steps(4);
    assert_eq!(*app(&ui).pane().location(), Location::ThisPc);
    assert_eq!(tree(&ui), 0, "it goes away after a choice");
}

#[test]
fn segments_change_the_view() {
    use fx_core::view::ViewMode;
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    for (label, mode) in [
        ("Icons", ViewMode::Large),
        ("List", ViewMode::List),
        ("Details", ViewMode::Details),
    ] {
        ui.query_by_role_and_label(Role::RadioButton, label)
            .expect(label)
            .click();
        ui.run_steps(3);
        assert_eq!(app(&ui).pane().folder_view.mode, mode);
    }
}

#[test]
fn nothing_sticks_out_of_narrow_windows() {
    let dir = temp();
    for width in [560.0, 760.0, 820.0] {
        let ui = open_with(settings(), &[dir.path()], vec2(width, 500.0));
        for role in [Role::Button, Role::RadioButton, Role::ColumnHeader] {
            for node in ui.query_all_by_role(role) {
                let r = node.rect();
                assert!(
                    r.left() >= 0.0 && r.right() <= width && r.width() > 8.0,
                    "{width}: {node:?}"
                );
            }
        }
    }
}

/// Unlike in the harness, animations are on here (when Windows has them on).
#[test]
fn animations_come_to_an_end() {
    let dir = temp();
    let ctx = egui::Context::default();
    let args = vec![dir.path().as_os_str().to_owned()];
    let mut app = App::new(&ctx, settings(), None, 0, args);
    let mut time = 0.0;
    let mut frame = |app: &mut App, events: Vec<Event>| {
        time += 0.05;
        let input = egui::RawInput {
            time: Some(time),
            events,
            screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
            focused: true,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| app.frame(ui));
        out.textures_delta.clear();
        std::thread::sleep(Duration::from_millis(5));
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    };
    let mut calm = |app: &mut App, what: &str, events: Vec<Event>| {
        frame(app, events);
        let start = Instant::now();
        // Background work of the start has to end as well.
        while frame(app, Vec::new()) < Duration::from_millis(500) {
            assert!(start.elapsed() < Duration::from_secs(15), "{what}");
        }
    };
    calm(&mut app, "start", Vec::new());
    for x in [600.0, 610.0] {
        let over = Event::PointerMoved(Pos2::new(x, x - 400.0));
        calm(&mut app, "hover", vec![over]);
    }
    app.push(Action::ContextMenu {
        pos: Pos2::new(400.0, 300.0),
        background: true,
    });
    calm(&mut app, "menu", Vec::new());
    app.push(Action::ShowSettings);
    calm(&mut app, "dialog", Vec::new());
}

#[test]
fn a_long_press_on_back_opens_the_list_without_going_back() {
    let dir = temp();
    let deep = dir.path().join("alpha");
    let mut ui = open(&[dir.path()]);
    push(&mut ui, Action::Navigate(folder(&deep)));
    let at = ui.get_by_label("Back").rect().center();
    let button = |pressed| Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    ui.event(Event::PointerMoved(at));
    ui.step();
    ui.event(button(true));
    ui.step();
    // Longer than the wait for the list, shorter than what egui no longer takes for a click.
    let begin = ui.ctx.input(|i| i.time);
    while ui.ctx.input(|i| i.time) - begin < 0.6 {
        ui.step();
    }
    ui.event(button(false));
    ui.run_steps(3);
    assert_eq!(*app(&ui).pane().location(), folder(&deep));
    let name = folder(dir.path()).title();
    let entry = ui.get_by_role_and_label(Role::MenuItem, &name);
    entry.click();
    ui.run_steps(3);
    assert_eq!(*app(&ui).pane().location(), folder(dir.path()));
}

#[test]
fn every_entry_of_a_menu_can_be_reached_in_a_small_window() {
    let dir = temp();
    let size = vec2(560.0, 360.0);
    let mut ui = open_with(settings(), &[dir.path()], size);
    push(
        &mut ui,
        Action::ContextMenu {
            pos: Pos2::new(300.0, 200.0),
            background: true,
        },
    );
    // From the first entry upwards to the last one.
    press(&mut ui, Modifiers::NONE, Key::ArrowDown);
    press(&mut ui, Modifiers::NONE, Key::ArrowUp);
    ui.run_steps(5);
    let properties = ui.get_by_label("Properties");
    let last = if cfg!(windows) {
        ui.get_by_label("Show more options")
    } else {
        properties
    };
    assert!(last.is_focused());
    let r = last.rect();
    assert!(r.top() >= 0.0 && r.bottom() <= size.y, "{r:?}");
}

#[test]
fn a_file_on_the_command_line_is_selected() {
    let dir = temp();
    let ui = open(&[&dir.path().join("two.txt")]);
    let pane = app(&ui).pane();
    assert_eq!(*pane.location(), folder(dir.path()));
    let (_, entry) = pane.single_selected().expect("selected");
    assert_eq!(&*entry.name, "two.txt");
}

#[test]
fn the_session_comes_back_as_it_was_left() {
    let dir = temp();
    let file = dir.path().join("profile").join("settings.json");
    let size = vec2(1000.0, 700.0);
    let last = Settings {
        start_with: StartWith::LastSession,
        ..settings()
    };
    let mut ui = start(last, &[dir.path()], size, Some(file.clone()));
    loaded(&mut ui, 1);
    push(&mut ui, Action::NewTab);
    push(&mut ui, Action::NewTab);
    push(&mut ui, Action::ActivateTab(1));
    push(&mut ui, Action::Zoom(1.25));
    ui.state_mut().as_mut().unwrap().shutdown();
    drop(ui);

    let mut ui = start(Settings::load(&file), &[], size, Some(file.clone()));
    ui.run_steps(3);
    assert_eq!((app(&ui).tabs.len(), app(&ui).active_tab), (3, 1));
    assert_eq!(ui.ctx.zoom_factor(), 1.25);
    push(&mut ui, Action::Zoom(0.0));
    assert_eq!(app(&ui).settings.zoom, 1.0);
}

#[test]
fn the_side_pane_is_left_alone_where_there_is_none() {
    let mut ui = open(&[]);
    press(&mut ui, Modifiers::ALT, Key::P);
    assert_eq!(app(&ui).settings.side_pane, SidePane::None);
}

#[test]
fn a_session_with_two_panes_comes_back_with_both() {
    let dir = temp();
    let file = dir.path().join("profile").join("settings.json");
    let size = vec2(1000.0, 700.0);
    let last = Settings {
        start_with: StartWith::LastSession,
        ..settings()
    };
    let mut ui = start(last, &[dir.path()], size, Some(file.clone()));
    loaded(&mut ui, 1);
    push(&mut ui, Action::ToggleDualPane);
    push(&mut ui, Action::SwitchPane);
    push(&mut ui, Action::Navigate(folder(&dir.path().join("alpha"))));
    push(&mut ui, Action::NavigateNewTab(Location::ThisPc, false));
    let both = [folder(dir.path()), folder(&dir.path().join("alpha"))];
    ui.state_mut().as_mut().unwrap().shutdown();
    drop(ui);

    let mut ui = start(Settings::load(&file), &[], size, Some(file.clone()));
    loaded(&mut ui, 1);
    assert_eq!(app(&ui).tabs.len(), 2);
    let tab = &app(&ui).tabs[0];
    let shown: Vec<_> = tab.panes.iter().map(|p| p.location().clone()).collect();
    assert_eq!((shown.as_slice(), tab.active), (&both[..], 1));
    assert_eq!(app(&ui).tabs[1].panes.len(), 1);
}

#[test]
fn text_in_the_preview_can_be_selected_and_copied() {
    let dir = temp();
    let long = format!("\tthird {}", "x".repeat(1500));
    std::fs::write(
        dir.path().join("one.txt"),
        format!("first line\n\tsecond line\n{long}\nlast"),
    )
    .unwrap();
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
        ui.query_by_label_contains("4 lines").is_some()
    });
    let text = ui
        .query_by_role_and_label(Role::Document, "one.txt")
        .expect("the text can be used")
        .rect();
    let font = egui::TextStyle::Monospace.resolve(&ui.ctx.global_style());
    let row = ui.ctx.fonts_mut(|f| f.row_height(&font)) + 2.0;
    let line = |n: usize| text.left_top() + vec2(0.0, row * (n as f32 + 0.5));
    // From the start of the second line to the start of the last one.
    ui.hover_at(line(1) + vec2(4.0, 0.0));
    ui.drag_at(line(1) + vec2(4.0, 0.0));
    ui.run_steps(2);
    ui.hover_at(line(3) + vec2(4.0, 0.0));
    ui.run_steps(2);
    ui.drop_at(line(3) + vec2(4.0, 0.0));
    ui.run_steps(2);
    let want = format!("\tsecond line{LINE_END}{long}{LINE_END}");
    // Its menu can only copy text. The shortcut would put the file on the user's clipboard if nothing were marked, so it
    // comes after that.
    let by_menu = |ui: &mut Ui| {
        ui.get_by_role_and_label(Role::Document, "one.txt")
            .click_secondary();
        ui.run_steps(3);
        ui.get_by_role_and_label(Role::MenuItem, "Copy").click();
        let text = copied(ui);
        ui.run_steps(3);
        text
    };
    assert_eq!(by_menu(&mut ui), Some(want.clone()), "as in the file");
    assert!(ui.ctx.memory(|m| m.focused()).is_some());
    ui.event(Event::Copy);
    assert_eq!(copied(&mut ui), Some(want.clone()));
    // All of it.
    press(&mut ui, CTRL, Key::A);
    assert_eq!(app(&ui).pane().selection.len(), 1, "not all files");
    let all = format!("first line{LINE_END}{want}last");
    assert_eq!(by_menu(&mut ui), Some(all));
    // Marked text is not a file to be deleted.
    press(&mut ui, Modifiers::NONE, Key::Delete);
    ui.run_steps(4);
    assert!(dir.path().join("one.txt").exists());
    assert_eq!(fx_app::panes::working(app(&ui)), 0);
}

/// What the queued events put on the clipboard; in tests it does not get there.
fn copied(ui: &mut Ui) -> Option<String> {
    for _ in 0..3 {
        ui.step();
        let commands = &ui.output().platform_output.commands;
        let text = commands.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
        if text.is_some() {
            return text;
        }
    }
    None
}

#[cfg(windows)]
#[test]
fn the_address_bar_has_the_names_of_the_drives() {
    let dir = temp();
    // Wide enough for the whole path.
    let mut ui = open_with(settings(), &[dir.path()], vec2(1900.0, 700.0));
    let letter = dir.path().to_str().unwrap()[..2].to_owned();
    // "Windows (C:)" as in the sidebar; only "C:" while another test asks the same drive for its name.
    let named = |ui: &Ui, role: Role| {
        let fits = |l: String| l.contains(&letter) && !l.contains('\\');
        ui.query_all_by(|n| n.role() == role && n.label().is_some_and(fits))
            .count()
    };
    wait_ui(&mut ui, "name of the drive", |ui| {
        named(ui, Role::TreeItem) == 1 && named(ui, Role::Link) == 1
    });
    // The tab of the drive itself has its name, too.
    let root = format!("{letter}\\");
    push(&mut ui, Action::Navigate(Location::Folder(root.into())));
    wait_ui(&mut ui, "name of the tab", |ui| named(ui, Role::Tab) == 1);
    push(&mut ui, Action::Back);
    // To be typed, it is still the path.
    push(&mut ui, Action::FocusAddress);
    let field = ui.get_by_role(Role::TextInput).value().unwrap_or_default();
    assert!(field.starts_with(&format!("{letter}\\")), "{field}");
}

/// Opens the menu of a row of the sidebar.
fn side_menu(ui: &mut Ui, row: &str) {
    ui.get_by_role_and_label(Role::TreeItem, row)
        .click_secondary();
    ui.run_steps(4);
}

fn saved(ui: &Ui) -> Vec<(String, String)> {
    let all = app(ui).settings.saved_searches.iter();
    all.map(|s| (s.name.clone(), s.query.clone())).collect()
}

#[test]
fn a_search_is_saved_opened_renamed_and_removed() {
    let dir = temp();
    let mut ui = open_with(settings(), &[dir.path()], vec2(1300.0, 700.0));
    assert!(ui.query_by_label("Save this search").is_none());
    push(&mut ui, Action::Search("ext:log".into()));
    loaded(&mut ui, 1);

    click(&mut ui, "Save this search");
    // The proposal is selected, so that typing replaces it.
    let field = ui.get_by_role_and_label(Role::TextInput, "Name");
    assert_eq!(field.value().unwrap(), "ext:log");
    type_text(&mut ui, "Logs");
    press(&mut ui, Modifiers::NONE, Key::Enter);
    assert!(!fx_app::chrome::dialog_open(app(&ui)));
    assert_eq!(saved(&ui), [("Logs".into(), "ext:log".into())]);

    push(&mut ui, Action::Navigate(folder(dir.path())));
    loaded(&mut ui, 1);
    ui.get_by_role_and_label(Role::TreeItem, "Logs").click();
    wait(&mut ui, "search", |a| {
        let wanted = Location::Search {
            root: Some(dir.path().to_path_buf()),
            query: "ext:log".into(),
        };
        *a.pane().location() == wanted && a.pane().view.order.len() == 1
    });

    side_menu(&mut ui, "Logs");
    ui.get_by_role_and_label(Role::MenuItem, "Rename").click();
    ui.run_steps(3);
    type_text(&mut ui, "Protocols");
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert_eq!(saved(&ui)[0].0, "Logs", "given up");

    // The keyboard does the same.
    ui.get_by_role_and_label(Role::TreeItem, "Logs").focus();
    ui.run_steps(2);
    press(&mut ui, Modifiers::NONE, Key::F2);
    ui.run_steps(2);
    type_text(&mut ui, "Protocols");
    press(&mut ui, Modifiers::NONE, Key::Enter);
    assert_eq!(saved(&ui), [("Protocols".into(), "ext:log".into())]);

    side_menu(&mut ui, "Protocols");
    ui.get_by_role_and_label(Role::MenuItem, "Remove").click();
    ui.run_steps(3);
    assert!(saved(&ui).is_empty());
    let row = ui.query_by_role_and_label(Role::TreeItem, "Protocols");
    assert!(row.is_none());
}

#[test]
fn delete_on_a_saved_search_removes_it_and_no_file() {
    let dir = temp();
    let mut settings = settings();
    settings.save_search(fx_core::settings::SavedSearch {
        name: "Logs".into(),
        root: None,
        query: "ext:log".into(),
    });
    let mut ui = open(&[dir.path()]);
    ui.state_mut().as_mut().unwrap().settings = settings;
    press(&mut ui, CTRL, Key::A);
    ui.get_by_role_and_label(Role::TreeItem, "Logs").focus();
    ui.run_steps(2);
    press(&mut ui, Modifiers::NONE, Key::Delete);
    ui.run_steps(5);
    assert!(saved(&ui).is_empty());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 5);
}

#[test]
fn a_saved_search_on_a_missing_drive_says_so_and_runs_when_it_is_back() {
    let dir = temp();
    let root = dir.path().join("stick");
    let mut ui = open(&[dir.path()]);
    push(
        &mut ui,
        Action::Navigate(Location::Search {
            root: Some(root.clone()),
            query: "*.txt".into(),
        }),
    );
    wait(&mut ui, "message", |a| {
        matches!(a.pane().load, LoadState::Failed(_))
    });
    assert!(ui.query_by_label("Folder not found").is_some());
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("back.txt"), "x").unwrap();
    wait(&mut ui, "drive", |a| {
        a.pane().load == LoadState::Ready && a.pane().view.order.len() == 1
    });
}

/// A window with its own memory, which shares the settings and the tags with the others.
fn window(dir: &Path, settings_file: &Path) -> Ui {
    let file = Some(settings_file.to_path_buf());
    let mut ui = start(settings(), &[dir], vec2(1000.0, 700.0), file);
    loaded(&mut ui, 1);
    ui
}

#[test]
fn two_windows_share_the_tags() {
    use fx_core::tags::{Stored, Tag, Tags};
    let (dir, own) = (temp(), tempfile::tempdir().unwrap());
    let settings = own.path().join("settings.json");
    let (one, two) = (dir.path().join("one.txt"), dir.path().join("two.txt"));
    let on_disk = || match Tags::load(&own.path().join("tags.json")).unwrap() {
        Stored::Tags(tags) => *tags,
        _ => Tags::default(),
    };
    let mut a = window(dir.path(), &settings);
    let mut b = window(dir.path(), &settings);
    for (ui, path, tag) in [(&mut a, &one, Tag::Red), (&mut b, &two, Tag::Blue)] {
        push(ui, Action::Reveal(path.clone()));
        let file = path.clone();
        wait(ui, "selection", move |a| {
            a.pane().selected_paths() == [file.clone()]
        });
        push(ui, Action::ToggleTag(tag));
        let before = on_disk;
        wait_ui(ui, "saved", |_| before().of(path).contains(tag));
    }
    assert_eq!(on_disk().len(), 2);
    // The other one learns about it as soon as it is used again.
    a.event(Event::WindowFocused(false));
    a.input_mut().focused = false;
    a.run_steps(2);
    a.input_mut().focused = true;
    a.event(Event::WindowFocused(true));
    wait(&mut a, "tags of the other window", |a| {
        a.tags.now().of(&two).contains(Tag::Blue)
    });
    // What was done last before the end is saved as well.
    push(&mut a, Action::ToggleTag(Tag::Red));
    a.state_mut().as_mut().unwrap().shutdown();
    b.state_mut().as_mut().unwrap().shutdown();
    assert!(on_disk().of(&one).is_empty());
    assert!(on_disk().of(&two).contains(Tag::Blue));
}

#[test]
fn a_damaged_file_with_tags_is_kept_and_reported() {
    let (dir, own) = (temp(), tempfile::tempdir().unwrap());
    std::fs::write(own.path().join("tags.json"), "{ damaged").unwrap();
    // Not after waiting for the folder: by then a slow computer may have shown the message long enough.
    let file = Some(own.path().join("settings.json"));
    let ui = &mut start(settings(), &[dir.path()], vec2(1000.0, 700.0), file);
    wait_ui(ui, "message", |ui| {
        ui.query_all_by_label_contains("The file with your tags was damaged.")
            .next()
            .is_some()
    });
    let kept = own.path().join("tags.json.bad");
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "{ damaged");
}

/// Waits for a page of a dialog, which then moves to the middle of the window.
fn wait_page(ui: &mut Ui, label: &str) {
    wait_ui(ui, label, |ui| ui.query_by_label(label).is_some());
    ui.run_steps(4);
}

/// Not the button of the toolbar with the same name.
fn click_enabled(ui: &mut Ui, label: &str) {
    let button = ui
        .get_all_by_label(label)
        .find(|b| !b.accesskit_node().is_disabled());
    button.expect(label).click();
    ui.run_steps(4);
}

fn compared(left: &Path, right: &Path) -> Ui {
    let mut ui = open(&[left]);
    push(&mut ui, Action::ShowTool(fx_app::action::ToolKind::Compare));
    // The keyboard is where something is missing.
    type_text(&mut ui, &right.to_string_lossy());
    click(&mut ui, "Compare");
    wait_page(&mut ui, "Copy to the right");
    ui
}

/// `alpha` and `beta` with a difference of each kind.
fn different() -> tempfile::TempDir {
    let dir = temp();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        // Days, because the file system is not known here.
        let time = 1_700_000_000 + 5_000_000 * u64::from(text == "changed");
        let time = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(time);
        file.set_modified(time).unwrap();
    };
    write("alpha/inside.txt", "changed");
    write("beta/inside.txt", "old");
    write("alpha/same.txt", "same");
    write("beta/same.txt", "same");
    write("alpha/new/file.txt", "new");
    write("beta/surplus.txt", "surplus");
    dir
}

#[test]
fn folders_are_compared_and_copied() {
    let dir = different();
    let (alpha, beta) = (dir.path().join("alpha"), dir.path().join("beta"));
    let mut ui = compared(&alpha, &beta);
    for row in [
        "inside.txt, Newer on the left",
        "new, Only on the left",
        "surplus.txt, Only on the right",
    ] {
        assert!(ui.query_by_label(row).is_some(), "{row}");
    }
    assert!(ui.query_by_label("same.txt, The same").is_none());
    click(&mut ui, "The same (1)");
    assert!(ui.query_by_label("same.txt, The same").is_some());

    // Without what is not ticked.
    click(&mut ui, "inside.txt, Newer on the left");
    click(&mut ui, "Copy to the right");
    wait_page(&mut ui, "Copied:");
    assert!(ui.query_by_label("Replaced:").is_none());
    assert!(!beta.join("new").exists());
    click_enabled(&mut ui, "Back");
    click(&mut ui, "inside.txt, Newer on the left");
    click(&mut ui, "Copy to the right");
    wait_page(&mut ui, "Replaced:");
    click_enabled(&mut ui, "Copy");
    wait(&mut ui, "copying", |a| a.undo.undo_label().is_some());
    let read = |path: &Path| std::fs::read_to_string(path).unwrap();
    assert_eq!(read(&beta.join("inside.txt")), "changed");
    assert_eq!(read(&beta.join("new/file.txt")), "new");
    assert!(beta.join("surplus.txt").exists());
    assert!(!app(&ui).chrome.captures_keyboard(&ui.ctx), "closed");
}

#[test]
fn a_mirror_has_to_be_asked_for() {
    let dir = different();
    let (alpha, beta) = (dir.path().join("alpha"), dir.path().join("beta"));
    let mut ui = compared(&alpha, &beta);
    click(&mut ui, "Copy to the right");
    let mirror = format!("Also move to the {BIN} what is only in \"beta\" (1)");
    wait_page(&mut ui, "Copied:");
    if ui.query_by_label(&mirror).is_none() {
        println!("not tested: the drive with the test folders has no Recycle Bin");
        return;
    }
    click(&mut ui, &mirror);
    let button = format!("Copy and move to the {BIN}");
    wait_page(&mut ui, &button);
    // It says which.
    assert!(ui.query_by_label("surplus.txt").is_some());
    assert!(beta.join("surplus.txt").exists());
    click(&mut ui, &button);
    wait(&mut ui, "copying", |a| a.undo.undo_label().is_some());
    assert!(!beta.join("surplus.txt").exists());
    assert!(beta.join("new/file.txt").exists());
}

#[test]
fn folders_that_cannot_be_compared() {
    let dir = temp();
    let mut ui = open(&[dir.path()]);
    push(&mut ui, Action::ShowTool(fx_app::action::ToolKind::Compare));
    let inner = dir.path().join("alpha");
    type_text(&mut ui, &inner.to_string_lossy());
    press(&mut ui, Modifiers::NONE, Key::Enter);
    wait_ui(&mut ui, "refusal", |ui| {
        ui.query_by_label_contains("inside the other one").is_some()
    });
    ui.run_steps(4);
    click(&mut ui, "Swap left and right");
    let left = ui.get_by_role_and_label(Role::TextInput, "Left folder");
    assert_eq!(left.value().unwrap_or_default(), inner.to_string_lossy());
    press(&mut ui, Modifiers::NONE, Key::Escape);
    assert!(ui.query_by_label("Swap left and right").is_none());
}
