//! Our instant context menu and the hand-over to the native Windows menu.
use super::icons::Icon;
use super::tags;
use super::theme::Theme;
use super::toolbar::{self, Can};
use super::widgets::{IconButton, MenuItem, menu_body, menu_separator};
use crate::Action;
use crate::state::App;
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, Id, Popup, PopupKind, Pos2, Ui};
use fx_core::i18n::{tr, trf};
use fx_core::tags::TagSet;
use fx_core::{Entry, Location};
use fx_shell::context_menu::{MenuResult, MenuTarget};
use std::path::PathBuf;

pub struct OpenMenu {
    pos: Pos2,
    background: bool,
    /// Tags of the selected items.
    tags: (TagSet, TagSet),
    /// Every opening gets its own id, so nothing is left over from the previous menu.
    id: Id,
}

#[derive(Default)]
pub struct Menus {
    open: Option<OpenMenu>,
    count: u64,
    native: Option<Receiver<MenuResult>>,
}

impl Menus {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }
    /// `tags`: see `tags::of_selection`.
    pub fn open(&mut self, pos: Pos2, background: bool, tags: (TagSet, TagSet)) {
        self.count += 1;
        self.open = Some(OpenMenu {
            pos,
            background,
            tags,
            id: Id::unique(("chrome-context-menu", self.count)),
        });
    }
    pub fn close(&mut self) {
        self.open = None;
    }
}

/// The single selected entry with its path on disk.
struct Single {
    entry: Entry,
    path: PathBuf,
}

pub fn show(ui: &Ui, app: &mut App) {
    let Some(menu) = app.chrome.menus.open.take() else {
        return;
    };
    let t = app.chrome.theme;
    let mut open = true;
    Popup::new(menu.id, ui.ctx().clone(), menu.pos, ui.layer_id())
        .kind(PopupKind::Menu)
        .layout(egui::Layout::top_down_justified(egui::Align::Min))
        .style(egui::containers::menu::menu_style)
        .open_bool(&mut open)
        .show(|ui| {
            let c = toolbar::can(app);
            menu_body(ui, |ui| {
                if menu.background || c.items == 0 {
                    background(ui, app, &t, c, menu.pos)
                } else {
                    items(ui, app, &t, c, &menu)
                }
            });
        });
    // An action may have opened another menu meanwhile.
    if open && app.chrome.menus.open.is_none() {
        app.chrome.menus.open = Some(menu);
    }
}

fn entry(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    icon: impl Into<Option<Icon>>,
    text: &str,
    keys: &str,
    action: Action,
) {
    if MenuItem::new(icon, text)
        .shortcut(keys)
        .show(ui, t)
        .clicked()
    {
        app.push(action);
    }
}

fn icon_row(ui: &mut Ui, app: &mut App, t: &Theme, c: Can) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for (icon, label, keys, on, action) in [
            (Icon::Cut, tr("Cut"), "Ctrl+X", c.cut, Action::Cut),
            (Icon::Copy, tr("Copy"), "Ctrl+C", c.copy, Action::Copy),
            (Icon::Paste, tr("Paste"), "Ctrl+V", c.paste, Action::Paste),
            (Icon::Rename, tr("Rename"), "F2", c.rename, Action::Rename),
            (
                Icon::Delete,
                tr("Delete"),
                "Delete",
                c.delete,
                Action::Delete,
            ),
        ] {
            if IconButton::new(icon, label)
                .shortcut(keys)
                .enabled(on)
                .size(34.0)
                .show(ui, t)
                .clicked()
            {
                app.push(action);
                ui.close();
            }
        }
    });
    menu_separator(ui, t);
}

fn items(ui: &mut Ui, app: &mut App, t: &Theme, c: Can, menu: &OpenMenu) {
    if c.bin {
        entry(
            ui,
            app,
            t,
            Icon::Restore,
            tr("Restore"),
            "",
            Action::RestoreSelection,
        );
        if MenuItem::new(Icon::Delete, tr("Delete permanently"))
            .shortcut("Delete")
            .danger()
            .show(ui, t)
            .clicked()
        {
            app.push(Action::DeletePermanently);
        }
        menu_separator(ui, t);
        entry(
            ui,
            app,
            t,
            Icon::Info,
            tr("Properties"),
            "Alt+Enter",
            Action::Properties,
        );
        return;
    }
    if c.archive {
        entry(
            ui,
            app,
            t,
            Icon::Folder,
            tr("Open"),
            "Enter",
            Action::OpenSelection,
        );
        entry(
            ui,
            app,
            t,
            Icon::Zip,
            tr("Extract selected"),
            "",
            Action::ExtractAll,
        );
        entry(ui, app, t, Icon::Copy, tr("Copy"), "Ctrl+C", Action::Copy);
        entry(
            ui,
            app,
            t,
            Icon::Link,
            tr("Copy as path"),
            "Ctrl+Shift+C",
            Action::CopyPath,
        );
        return;
    }
    icon_row(ui, app, t, c);
    let pane = app.pane();
    let single = pane.single_selected().and_then(|(i, e)| {
        Some(Single {
            entry: e.clone(),
            path: pane.path_of(i)?,
        })
    });
    let search = matches!(pane.location(), Location::Search { .. });
    let folders_only = pane
        .selection
        .iter()
        .all(|i| pane.entries.get(i as usize).is_some_and(Entry::is_dir));

    entry(
        ui,
        app,
        t,
        if folders_only {
            Icon::Folder
        } else {
            Icon::Document
        },
        tr("Open"),
        "Enter",
        Action::OpenSelection,
    );
    if folders_only {
        entry(
            ui,
            app,
            t,
            Icon::Add,
            tr("Open in new tab"),
            "",
            Action::OpenSelectionNewTab,
        );
    }
    if let Some(s) = &single {
        single_entries(ui, app, t, s);
    }
    if search && let Some(s) = &single {
        entry(
            ui,
            app,
            t,
            Icon::Folder,
            tr("Open file location"),
            "",
            Action::Reveal(s.path.clone()),
        );
    }
    menu_separator(ui, t);
    if c.extract {
        entry(
            ui,
            app,
            t,
            Icon::Zip,
            tr("Extract all"),
            "",
            Action::ExtractAll,
        );
    }
    entry(
        ui,
        app,
        t,
        Icon::Zip,
        tr("Compress to ZIP file"),
        "",
        Action::CompressToZip,
    );
    entry(
        ui,
        app,
        t,
        Icon::Link,
        tr("Copy as path"),
        "Ctrl+Shift+C",
        Action::CopyPath,
    );
    if !search {
        entry(
            ui,
            app,
            t,
            Icon::Copy,
            tr("Duplicate"),
            "",
            Action::Duplicate,
        );
        entry(
            ui,
            app,
            t,
            Icon::Link,
            tr("Create shortcut"),
            "",
            Action::CreateShortcut,
        );
    }
    let hidden = single.as_ref().is_some_and(|s| s.entry.is_hidden());
    entry(
        ui,
        app,
        t,
        Icon::Hidden,
        if hidden {
            tr("Show again (remove hidden attribute)")
        } else if single.is_some() {
            tr("Hide")
        } else {
            tr("Toggle hidden attribute")
        },
        "",
        Action::ToggleHiddenAttribute,
    );
    tags::menu_row(ui, app, t, menu.tags);
    menu_separator(ui, t);
    entry(
        ui,
        app,
        t,
        Icon::Info,
        tr("Properties"),
        "Alt+Enter",
        Action::Properties,
    );
    more(ui, app, t, false, menu.pos);
}

fn single_entries(ui: &mut Ui, app: &mut App, t: &Theme, s: &Single) {
    if s.entry.is_dir() {
        let loc = Location::Folder(s.path.clone());
        if app.tab().panes.len() > 1
            && MenuItem::new(Icon::DualPane, tr("Open in other pane"))
                .show(ui, t)
                .clicked()
        {
            app.push(Action::SwitchPane);
            app.push(Action::Navigate(loc));
            app.push(Action::SwitchPane);
        }
        let pinned = super::tabs::is_pinned(app, &s.path);
        let (icon, text) = if pinned {
            (Icon::Unpin, tr("Unpin folder"))
        } else {
            (Icon::Pin, tr("Pin folder"))
        };
        entry(
            ui,
            app,
            t,
            icon,
            text,
            "",
            Action::TogglePin(s.path.clone()),
        );
        entry(
            ui,
            app,
            t,
            Icon::Terminal,
            tr("Open terminal here"),
            "",
            Action::OpenTerminal,
        );
        return;
    }
    // The rest is only there on Windows so far.
    if !cfg!(windows) {
        return;
    }
    entry(
        ui,
        app,
        t,
        Icon::OpenWith,
        tr("Open with..."),
        "",
        Action::OpenWith,
    );
    if toolbar::runs_elevated(s.entry.ext()) {
        entry(
            ui,
            app,
            t,
            Icon::Shield,
            tr("Run as administrator"),
            "",
            Action::RunAsAdmin,
        );
    }
}

fn background(ui: &mut Ui, app: &mut App, t: &Theme, c: Can, pos: Pos2) {
    if c.bin {
        let full = !app.pane().entries.is_empty();
        if MenuItem::new(Icon::Delete, tr("Empty Recycle Bin"))
            .enabled(full)
            .show(ui, t)
            .clicked()
        {
            app.push(Action::ConfirmEmptyRecycleBin);
        }
        if MenuItem::new(Icon::Restore, tr("Restore all items"))
            .enabled(full)
            .show(ui, t)
            .clicked()
        {
            app.push(Action::RestoreAll);
        }
        menu_separator(ui, t);
    }
    if c.archive {
        entry(
            ui,
            app,
            t,
            Icon::Zip,
            tr("Extract all"),
            "",
            Action::ExtractAll,
        );
        menu_separator(ui, t);
    }
    MenuItem::new(Icon::View, tr("View")).submenu(ui, t, |ui| toolbar::view_modes(ui, app, t));
    MenuItem::new(Icon::Sort, tr("Sort by")).submenu(ui, t, |ui| toolbar::sort_menu(ui, app, t));
    MenuItem::new(Icon::Group, tr("Group by")).submenu(ui, t, |ui| toolbar::group_menu(ui, app, t));
    entry(
        ui,
        app,
        t,
        Icon::Refresh,
        tr("Refresh"),
        "F5",
        Action::Refresh,
    );
    if matches!(app.pane().location(), Location::Search { .. }) {
        menu_separator(ui, t);
        entry(
            ui,
            app,
            t,
            Icon::Search,
            tr("Save this search"),
            "",
            Action::SaveSearch,
        );
    }
    if !c.create {
        return;
    }
    menu_separator(ui, t);
    if MenuItem::new(Icon::Paste, tr("Paste"))
        .shortcut("Ctrl+V")
        .enabled(c.paste)
        .show(ui, t)
        .clicked()
    {
        app.push(Action::Paste);
    }
    if MenuItem::new(Icon::Link, tr("Paste shortcut"))
        .enabled(c.paste)
        .show(ui, t)
        .clicked()
    {
        app.push(Action::PasteShortcut);
    }
    // Always there: it may become possible while the menu is open.
    let undo = app
        .undo
        .undo_label()
        .map(|l| trf("Undo {action}", &[("action", &l)]));
    if MenuItem::new(Icon::Undo, undo.as_deref().unwrap_or(tr("Undo")))
        .shortcut("Ctrl+Z")
        .enabled(undo.is_some())
        .show(ui, t)
        .clicked()
    {
        app.push(Action::Undo);
    }
    menu_separator(ui, t);
    MenuItem::new(Icon::Add, tr("New")).submenu(ui, t, |ui| toolbar::new_menu(ui, app, t));
    if let Some(dir) = app.pane().location().folder().map(PathBuf::from) {
        let pinned = super::tabs::is_pinned(app, &dir);
        let (icon, text) = if pinned {
            (Icon::Unpin, tr("Unpin this folder"))
        } else {
            (Icon::Pin, tr("Pin this folder"))
        };
        entry(ui, app, t, icon, text, "", Action::TogglePin(dir));
    }
    entry(
        ui,
        app,
        t,
        Icon::Terminal,
        tr("Open terminal here"),
        "",
        Action::OpenTerminal,
    );
    menu_separator(ui, t);
    entry(
        ui,
        app,
        t,
        Icon::Info,
        tr("Properties"),
        "Alt+Enter",
        Action::Properties,
    );
    more(ui, app, t, true, pos);
}

fn more(ui: &mut Ui, app: &mut App, t: &Theme, background: bool, pos: Pos2) {
    if !cfg!(windows) {
        return;
    }
    menu_separator(ui, t);
    if MenuItem::new(Icon::More, tr("Show more options"))
        .shortcut("Shift+F10")
        .show(ui, t)
        .clicked()
    {
        let extended = ui.input(|i| i.modifiers.shift);
        app.push(Action::NativeMenu {
            pos,
            background,
            extended,
        });
    }
}

/// Show the menu of Windows itself, with the entries of all installed programs.
pub fn native(ctx: &egui::Context, app: &mut App, pos: Pos2, background: bool, extended: bool) {
    app.chrome.menus.close();
    if app.chrome.menus.native.is_some() {
        return;
    }
    let pane = app.pane();
    let target = if background || pane.selection.is_empty() {
        pane.location()
            .folder()
            .map(|p| MenuTarget::Background(p.to_path_buf()))
    } else {
        Some(MenuTarget::Items(pane.selected_paths()))
            .filter(|t| !matches!(t, MenuTarget::Items(v) if v.is_empty()))
    };
    let Some(target) = target else { return };
    if let MenuTarget::Items(paths) = &target
        && paths.iter().any(|p| p.parent() != paths[0].parent())
    {
        let text = tr("Windows can show this menu only for items of one folder.").into();
        app.push(Action::Toast { text, error: false });
        return;
    }
    let (x, y) = screen_position(ctx, pos);
    app.chrome.menus.native = Some(fx_shell::context_menu::show(
        target,
        x,
        y,
        extended,
        app.wake(),
    ));
}

/// Physical screen pixels of a point in the window.
fn screen_position(ctx: &egui::Context, pos: Pos2) -> (i32, i32) {
    let origin = ctx
        .input(|i| i.viewport().inner_rect)
        .map_or(Pos2::ZERO, |r| r.min);
    let p = (origin + pos.to_vec2()) * ctx.pixels_per_point();
    (p.x.round() as i32, p.y.round() as i32)
}

/// Commands that leave files and folders alone (or start a program, which is another matter).
fn changes_nothing(verb: &str) -> bool {
    const HARMLESS: [&str; 30] = [
        "open",
        "openas",
        "opennew",
        "opennewtab",
        "opennewwindow",
        "opennewprocess",
        "opencontaining",
        "openinfiles",
        "explore",
        "edit",
        "print",
        "preview",
        "play",
        "find",
        "runas",
        "runasuser",
        "properties",
        "copy",
        "cut",
        "copyaspath",
        "windows.copyaspath",
        "share",
        "windows.share",
        "windows.modernshare",
        "pintohome",
        "unpinfromhome",
        "pintostartscreen",
        "taskbarpin",
        "taskbarunpin",
        "refresh",
    ];
    HARMLESS.iter().any(|h| verb.eq_ignore_ascii_case(h))
}

/// For the message that it can't be undone.
fn command_name(verb: Option<&str>) -> String {
    let name = match verb.map(str::to_ascii_lowercase).as_deref() {
        Some("delete") => tr("Delete"),
        Some("paste") => tr("Paste"),
        Some("pastelink") => tr("Paste shortcut"),
        Some("link") => tr("Create shortcut"),
        Some("rename") => tr("Rename"),
        _ => return tr("Command from Windows' menu").to_owned(),
    };
    trf("{command} (Windows' menu)", &[("command", &name)])
}

/// The result of Windows' menu is still to come.
pub fn waiting(app: &App) -> bool {
    app.chrome.menus.native.is_some()
}

/// A command of Windows' menu is at work in this process and would be cut off if it ended now.
pub fn busy(app: &App) -> bool {
    app.chrome.menus.native.is_some() || fx_shell::context_menu::busy()
}

pub fn pump(app: &mut App) {
    let Some(rx) = &app.chrome.menus.native else {
        return;
    };
    let result = match rx.try_recv() {
        Ok(r) => r,
        Err(TryRecvError::Empty) => return,
        // It went down in the middle of something.
        Err(TryRecvError::Disconnected) => MenuResult::Invoked(None),
    };
    app.chrome.menus.native = None;
    match result {
        MenuResult::Dismissed => {}
        MenuResult::Rename => app.push(Action::Rename),
        MenuResult::Invoked(verb) => {
            app.chrome.refresh_places = true;
            if !verb.as_deref().is_some_and(changes_nothing) {
                // Ctrl+Z must not reach for something older instead.
                app.undo.barrier(command_name(verb.as_deref()));
            }
        }
        MenuResult::Failed(text) => {
            // Perhaps half-way.
            app.undo.barrier(command_name(None));
            app.push(Action::Toast { text, error: true });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;
    use fx_core::ops::{OpOutcome, OpRecord};

    /// Ending the process would cut the command off.
    #[test]
    fn closing_waits_for_a_command_of_the_native_menu() {
        let mut ui = egui_kittest::Harness::builder().build_ui_state(
            |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    App::new(ui.ctx(), Default::default(), None, 0, Vec::new())
                })
                .frame(ui)
            },
            None,
        );
        let (tx, rx) = crossbeam_channel::bounded(1);
        ui.state_mut().as_mut().unwrap().chrome.menus.native = Some(rx);
        let root = |ui: &mut egui_kittest::Harness<'_, Option<App>>| {
            let input = ui.input_mut();
            std::mem::take(
                &mut input
                    .viewports
                    .entry(egui::ViewportId::ROOT)
                    .or_default()
                    .events,
            )
        };
        root(&mut ui);
        let viewports = &mut ui.input_mut().viewports;
        let window = viewports.entry(egui::ViewportId::ROOT).or_default();
        window.events.push(egui::ViewportEvent::Close);
        ui.step();
        let sent = &ui.output().viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(sent.contains(&egui::ViewportCommand::CancelClose));
        root(&mut ui);
        ui.run_steps(3);
        ui.get_by_label("A command from Windows' menu is still running");
        ui.get_by_label("Close when done").click();
        ui.run_steps(3);
        ui.get_by_label("Close right now");
        tx.send(MenuResult::Invoked(None)).unwrap();
        let mut closed = false;
        for _ in 0..3 {
            ui.step();
            let sent = &ui.output().viewport_output[&egui::ViewportId::ROOT].commands;
            closed |= sent.contains(&egui::ViewportCommand::Close);
        }
        assert!(closed, "as the user asked for");
    }

    #[test]
    fn commands_of_the_native_menu_stop_undo_from_reaching_further_back() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Default::default(), None, 0, Vec::new());
        let path = r"C:\x\older".into();
        let older = OpOutcome {
            records: vec![OpRecord::Created { path }],
            ..Default::default()
        };
        let mut check = |result: Option<MenuResult>, stopped: bool| {
            let id = app.undo.push("older".into(), &older);
            assert!(id.is_some());
            let (tx, rx) = crossbeam_channel::bounded(1);
            app.chrome.menus.native = Some(rx);
            if let Some(result) = result.clone() {
                tx.send(result).unwrap();
            }
            drop(tx);
            pump(&mut app);
            assert_eq!(app.undo.undo_id().is_none(), stopped, "{result:?}");
        };
        let invoked = |verb: &str| Some(MenuResult::Invoked(Some(verb.into())));
        check(invoked("delete"), true);
        check(invoked("Paste"), true);
        check(invoked("7-zip.extract"), true);
        check(Some(MenuResult::Invoked(None)), true);
        check(None, true);
        check(Some(MenuResult::Failed("x".into())), true);
        check(invoked("Open"), false);
        check(invoked("properties"), false);
        check(Some(MenuResult::Dismissed), false);
    }
}
