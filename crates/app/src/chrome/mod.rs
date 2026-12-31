//! Everything around the file lists. Signatures used by `state.rs` / `lib.rs` / `panes` are fixed; everything else is private
//! to this module tree:
//! * `tabs`, `nav` + `address` + `search`, `toolbar`, `statusbar`: the bars;
//! * `sidebar` + `tree`, `sidepane`, `start`: the areas around and instead of the file list;
//! * `menu`, `dialogs` + `bulk`, `palette`, `ops_panel`, `toasts`: what floats above it;
//! * `keys`: global shortcuts, `startup`: arguments, session and window geometry;
//! * `theme`, `icons` (glyphs), `widgets`, `motion`: the look; `places`, `worker`: background work.
mod address;
mod bulk;
mod combos;
mod compare;
mod conflicts;
mod connect;
mod content_folders;
mod dialogs;
mod drive_map;
mod duplicates;
mod empty_trash;
mod explorer_entry;
mod fonts;
mod icons;
pub mod indexing;
mod keys;
mod language;
mod menu;
mod motion;
mod nav;
mod open_with;
mod ops_panel;
mod palette;
mod places;
mod properties;
mod remember;
mod saved;
mod search;
mod settings_page;
mod sidebar;
mod sidepane;
mod start;
mod startup;
mod statusbar;
mod tabs;
mod tags;
pub mod taskbar;
mod text_view;
mod theme;
mod toasts;
mod toolbar;
mod tools;
mod tree;
mod updates;
mod widgets;
mod worker;

pub(crate) use empty_trash::in_finder as trash_in_finder;
pub use language::apply as set_language;
pub(crate) use sidebar::drop_name;
pub use startup::{
    before_exit, initial_locations, initial_second_panes, initial_selection, initial_tab,
    open_in_new_tab,
};
pub use tags::TagStore;
pub(crate) use tags::pump as pump_tags;
pub use theme::Theme;
// Also used by the file panes.
pub(crate) use fonts::medium;
pub(crate) use icons::{Icon, paint as paint_glyph};
pub(crate) use widgets::{Mark, MenuItem, menu_separator};

use crate::state::{App, LoadState};
use crate::{Action, panes};
use dialogs::Dialog;
use eframe::egui::{self, ViewportCommand};
use fx_core::Location;
use fx_core::i18n::{tr_msg, trf};
use fx_core::location::{is_same_or_inside, same_path};
use fx_core::settings::{Settings, SidePane, ZOOM};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use theme::SystemLook;
use worker::{Job, Poll, take};

/// How often unannounced changes of the settings are looked for.
const COMPARE_EVERY: Duration = Duration::from_secs(3);

/// A running shell call.
struct Call {
    job: Job<Result<(), String>>,
    /// Message for its success.
    success: Option<String>,
    /// Run afterwards in any case.
    then: Option<Action>,
}

pub struct ChromeState {
    pub theme: Theme,
    system: SystemLook,
    /// The native window still has to be told the colours of its title bar.
    color_title_bar: bool,
    /// Version of the places whose pictures are in the image cache.
    pictures_of: u32,
    window_title: String,
    tabs: tabs::TabStrip,
    address: address::Address,
    search: search::SearchBox,
    children: nav::ChildMenu,
    places: places::Places,
    monitor: places::Monitor,
    sidebar: sidebar::Sidebar,
    side: sidepane::SideState,
    menus: menu::Menus,
    dialogs: dialogs::Dialogs,
    /// Results of the search for equal files, put aside to look at one of them.
    duplicates: Option<Box<duplicates::Duplicates>>,
    /// What that tool has moved to the Recycle Bin since the start, in bytes, by drive.
    recycled: std::collections::HashMap<u64, u64>,
    palette: Option<palette::Palette>,
    toasts: toasts::Toasts,
    ops_panel: ops_panel::OpsPanel,
    taskbar: taskbar::Taskbar,
    keys: keys::Keys,
    geometry: startup::Geometry,
    updates: updates::Updates,
    /// There is something to paste (checked once per frame).
    can_paste: bool,
    /// Shell calls whose only result is an error or a short confirmation.
    calls: Vec<Call>,
    pin_job: Option<Job<Vec<PathBuf>>>,
    settings_dirty: bool,
    /// Settings as last written or read, to notice changes nobody announced (columns, views of folders).
    saved_settings: Settings,
    compared_at: Instant,
    /// Lists in the file for the next start.
    remembered: Option<remember::Remembered>,
    remember_job: Option<Job<()>>,
    save_job: Option<Job<Result<(), String>>>,
    /// Drives, Recycle Bin and folder tree may have changed.
    refresh_places: bool,
    /// Last place entered into the recent folders.
    noted: Option<(u64, Location)>,
    seed_pins: bool,
    open_folder_palette: bool,
    window_focused: bool,
    /// The keyboard belonged to the chrome at the end of the previous frame, so a key press of this frame may be meant for
    /// something that closes during the frame.
    captured: bool,
}

impl ChromeState {
    /// `settings_file` tells where the lists of the last run are.
    pub fn new(ctx: &egui::Context, settings: &Settings, settings_file: Option<&Path>) -> Self {
        fonts::install(ctx);
        let system = SystemLook::read();
        let theme = Theme::new(settings, system);
        theme::apply(ctx, &theme, settings.compact, system.animations);
        if settings.zoom != 1.0 {
            ctx.set_zoom_factor(settings.zoom);
        }
        // The window geometry is stored at the first exit, so without one this is the first start.
        let seed_pins =
            settings.pinned.is_empty() && settings.window.is_none() && !settings.origin.is_unread();
        let remembered = settings_file.and_then(remember::Remembered::load);
        let places = places::Places::new(remembered.clone(), seed_pins);
        Self {
            theme,
            system,
            color_title_bar: true,
            pictures_of: 0,
            window_title: String::new(),
            tabs: Default::default(),
            address: Default::default(),
            search: Default::default(),
            children: Default::default(),
            places,
            monitor: places::Monitor::start(ctx, system),
            sidebar: Default::default(),
            side: Default::default(),
            menus: Default::default(),
            dialogs: Default::default(),
            duplicates: None,
            recycled: Default::default(),
            palette: None,
            toasts: Default::default(),
            ops_panel: Default::default(),
            taskbar: Default::default(),
            keys: Default::default(),
            geometry: startup::Geometry::from_settings(settings),
            updates: Default::default(),
            can_paste: false,
            calls: Vec::new(),
            pin_job: None,
            settings_dirty: false,
            saved_settings: settings.clone(),
            compared_at: Instant::now(),
            remembered,
            remember_job: None,
            save_job: None,
            refresh_places: false,
            noted: None,
            seed_pins,
            open_folder_palette: false,
            window_focused: true,
            captured: false,
        }
    }

    /// A modal dialog, palette or text field owned by chrome is active: panes must ignore keyboard input.
    pub fn captures_keyboard(&self, ctx: &egui::Context) -> bool {
        self.captured || self.captures_now(ctx)
    }

    fn captures_now(&self, ctx: &egui::Context) -> bool {
        let focused = ctx.memory(|m| m.focused());
        self.dialogs.is_open()
            || self.palette.is_some()
            || self.menus.is_open()
            || self.address.is_editing()
            || focused == Some(search::field_id())
            || egui::Popup::is_any_open(ctx)
            || widgets::has_noted_focus(ctx)
    }

    /// Write the settings soon, on a worker.
    pub(crate) fn save_soon(&mut self) {
        self.settings_dirty = true;
    }

    fn finish_saving(&mut self) {
        self.settings_dirty = false;
        if let Some(job) = self.save_job.take() {
            job.wait();
        }
    }

    /// Run a shell call that might block; a failure becomes a toast.
    fn fire(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        self.calls.push(Call {
            job: Job::spawn(ctx, name, move |_| work()),
            success: None,
            then: None,
        });
    }

    /// Pin those of the dropped items that are folders.
    fn pin_when_folder(&mut self, paths: Vec<PathBuf>) {
        let ctx = self.ctx_for_jobs();
        self.pin_job = Some(Job::spawn(&ctx, "pin", move |_| {
            paths
                .into_iter()
                .filter(|p| std::fs::metadata(fx_fs::list::verbatim(p)).is_ok_and(|m| m.is_dir()))
                .collect()
        }));
    }

    fn ctx_for_jobs(&self) -> egui::Context {
        self.monitor.ctx.clone()
    }

    /// Recompute the theme after a change of the settings or of the system.
    fn apply_look(&mut self, ctx: &egui::Context, settings: &Settings) {
        self.theme = Theme::new(settings, self.system);
        theme::apply(ctx, &self.theme, settings.compact, self.system.animations);
        self.color_title_bar = true;
        ctx.request_repaint();
    }
}

pub fn pump(ctx: &egui::Context, app: &mut App) {
    if std::mem::take(&mut app.chrome.color_title_bar) && app.hwnd != 0 {
        let t = &app.chrome.theme;
        // Also decides the colour of the buttons.
        fx_shell::system::set_title_bar_dark(app.hwnd, t.dark);
        crate::native::color_title_bar(app.hwnd, t.sidebar, t.text, t.line);
    }
    app.chrome.geometry.update(ctx);
    // Also changed by egui itself (Ctrl and plus, minus or zero).
    app.settings.zoom = ctx.zoom_factor();
    updates::pump(ctx, app);
    system_changes(ctx, app);
    app.chrome.can_paste = panes::can_paste(app);
    if app.chrome.places.pump(ctx) {
        seed_pins(app);
    }
    let version = app.chrome.places.version();
    if app.chrome.pictures_of != version {
        app.chrome.pictures_of = version;
        app.images.specials = std::sync::Arc::new(app.chrome.places.pictures());
    }
    remember_places(ctx, app);
    app.chrome.sidebar.pump();
    address::pump(ctx, app);
    menu::pump(app);
    finished_calls(app);
    if let Some(folders) = take(&mut app.chrome.pin_job) {
        pin_new(app, folders);
    }
    if std::mem::take(&mut app.chrome.refresh_places) {
        app.chrome.places.refresh(ctx);
        sidebar::reload(app);
    }
    if std::mem::take(&mut app.chrome.open_folder_palette) {
        app.chrome.palette = Some(palette::Palette::new(app, true));
    }
    conflicts::pump(app);
    taskbar::pump(app);
    note_location(app);
    save_when_dirty(ctx, app);
    pump_tags(ctx, app);
    close_request(ctx, app);
    update_title(ctx, app);
}

fn system_changes(ctx: &egui::Context, app: &mut App) {
    while let Ok(change) = app.chrome.monitor.changes.try_recv() {
        match change {
            places::Change::Drives => app.chrome.places.refresh_drives(ctx),
            places::Change::Look(look) => {
                app.chrome.system = look;
                let settings = app.settings.clone();
                app.chrome.apply_look(ctx, &settings);
            }
        }
    }
    let focused = ctx.input(|i| i.focused);
    if focused && !std::mem::replace(&mut app.chrome.window_focused, focused) {
        // Other programs may have changed something meanwhile.
        app.chrome
            .places
            .refresh_if_old(ctx, Duration::from_secs(10));
    }
    app.chrome.window_focused = focused;
}

/// Keep the lists for the next start, when more than the free space has changed.
fn remember_places(ctx: &egui::Context, app: &mut App) {
    take(&mut app.chrome.remember_job);
    if app.chrome.remember_job.is_some() || !app.chrome.places.take_changed() {
        return;
    }
    let (Some(file), Some(now)) = (app.settings_file.clone(), app.chrome.places.remembered())
    else {
        return;
    };
    let old = app.chrome.remembered.as_ref();
    if old.is_none_or(|old| old.differs_notably(&now)) {
        app.chrome.remembered = Some(now.clone());
        app.chrome.remember_job = Some(Job::spawn(ctx, "remember", move |_| {
            // Only costs some speed at the next start.
            let _ = now.save(&file);
        }));
    }
}

/// At exit: the last numbers.
pub(crate) fn remember_at_exit(app: &mut App) {
    if let Some(job) = app.chrome.remember_job.take() {
        job.wait();
    }
    let Some(file) = app.settings_file.clone() else {
        return;
    };
    if let Some(now) = app.chrome.places.remembered()
        && app.chrome.remembered.as_ref() != Some(&now)
    {
        let _ = now.save(&file);
    }
}

/// Very first start: take over the folders pinned in Explorer.
fn seed_pins(app: &mut App) {
    if !std::mem::take(&mut app.chrome.seed_pins) || !app.settings.pinned.is_empty() {
        return;
    }
    let folders = &app.chrome.places.folders;
    let source = if folders.explorer_pins.is_empty() {
        &folders.known
    } else {
        &folders.explorer_pins
    };
    app.settings.pinned = source.iter().map(|p| p.path.clone()).collect();
    app.chrome.save_soon();
}

fn finished_calls(app: &mut App) {
    let mut messages = Vec::new();
    let mut then = Vec::new();
    app.chrome.calls.retain_mut(|call| {
        match call.job.poll() {
            Poll::Pending => return true,
            Poll::Ready(Ok(())) => messages.extend(call.success.take().map(|text| (text, false))),
            Poll::Ready(Err(e)) => messages.push((e, true)),
            Poll::Lost => {}
        }
        then.extend(call.then.take());
        false
    });
    app.actions.extend(then);
    for (text, error) in messages {
        app.chrome.toasts.add(text, error, None);
    }
}

fn pin_new(app: &mut App, folders: Vec<PathBuf>) {
    let before = app.settings.pinned.len();
    for f in folders {
        if !app.settings.pinned.iter().any(|p| same_path(p, &f)) {
            app.settings.pinned.push(f);
        }
    }
    if app.settings.pinned.len() > before {
        app.chrome.save_soon();
    }
}

/// Enter successfully opened folders into the recent ones.
fn note_location(app: &mut App) {
    let pane = app.pane();
    if pane.load != LoadState::Ready || !matches!(pane.location(), Location::Folder(_)) {
        return;
    }
    let now = (pane.id, pane.location().clone());
    if app.chrome.noted.as_ref() != Some(&now) {
        if let Location::Folder(dir) = &now.1 {
            app.settings.note_recent(dir);
        }
        app.chrome.noted = Some(now);
    }
}

fn save_when_dirty(ctx: &egui::Context, app: &mut App) {
    if let Some(Err(e)) = take(&mut app.chrome.save_job) {
        app.chrome.toasts.add(
            trf(
                "Could not save settings: {error}",
                &[("error", &tr_msg(&e))],
            ),
            true,
            None,
        );
    }
    notice_changes(app);
    if !app.chrome.settings_dirty || app.chrome.save_job.is_some() {
        return;
    }
    app.chrome.settings_dirty = false;
    app.chrome.saved_settings = app.settings.clone();
    if let Some(file) = app.settings_file.clone() {
        let settings = app.settings.clone();
        app.chrome.save_job = Some(Job::spawn(ctx, "save", move |_| {
            settings.save(&file).map_err(|e| e.to_string())
        }));
    }
}

/// Widths of columns and views of folders change without telling us; look every few seconds, but only in frames that are
/// drawn anyway.
fn notice_changes(app: &mut App) {
    if app.settings_file.is_none() || app.chrome.compared_at.elapsed() < COMPARE_EVERY {
        return;
    }
    app.chrome.compared_at = Instant::now();
    if app.settings != app.chrome.saved_settings {
        app.chrome.settings_dirty = true;
    }
}

/// Something is going on that must not simply be cut off by closing the window.
pub fn is_working(app: &App) -> bool {
    crate::panes::working(app) > 0 || menu::busy(app)
}

/// Closing the window while files are being processed asks first.
pub fn close_request(ctx: &egui::Context, app: &mut App) {
    if ctx.input(|i| i.viewport().close_requested())
        && is_working(app)
        && !app.chrome.dialogs.close_confirmed
    {
        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        app.chrome.palette = None;
        app.chrome.dialogs.open(Dialog::Busy { cancelling: false });
    }
}

fn update_title(ctx: &egui::Context, app: &mut App) {
    let place = app.chrome.places.name_of(app.pane().location());
    let title = format!("{place} - {}", crate::NAME);
    if app.chrome.window_title != title {
        ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
        app.chrome.window_title = title;
    }
}

/// Our own properties dialog for one or several items.
pub fn show_properties(app: &mut App, paths: Vec<PathBuf>) {
    if let Some(dialog) = properties::Properties::new(app, paths) {
        app.chrome
            .dialogs
            .open(Dialog::Properties(Box::new(dialog)));
        app.ctx.request_repaint();
    }
}

/// macOS: which program is to open this item?
pub fn show_open_with(app: &mut App, path: PathBuf) {
    let dialog = open_with::OpenWith::new(&app.ctx, path);
    app.chrome.dialogs.open(Dialog::Tool(Box::new(dialog)));
}

/// Global keyboard shortcuts -> actions.
pub fn shortcuts(ui: &mut egui::Ui, app: &mut App) {
    keys::handle(ui, app);
}

/// Tab strip, path row and command row.
pub fn top(ui: &mut egui::Ui, app: &mut App) {
    tabs::show(ui, app);
    nav::show(ui, app);
    toolbar::show(ui, app);
}

pub fn status_bar(ui: &mut egui::Ui, app: &mut App) {
    statusbar::show(ui, app);
}

/// Comes first: it takes the full height.
pub fn sidebar(ui: &mut egui::Ui, app: &mut App) {
    // Seams between the panels must not show the clear colour of the window.
    ui.painter()
        .rect_filled(ui.max_rect(), 0.0, app.chrome.theme.bg);
    sidebar::show(ui, app);
}

/// Preview or details pane on the right.
pub fn side_pane(ui: &mut egui::Ui, app: &mut App) {
    sidepane::show(ui, app);
}

/// Home / This PC / Network are drawn by chrome (cards, drive bars) instead of a file list, when the active tab has one pane.
pub fn is_start_page(app: &App) -> bool {
    app.tab().panes.len() == 1 && is_start_location(app.pane().location())
}
pub fn is_start_location(loc: &Location) -> bool {
    matches!(loc, Location::Home | Location::ThisPc | Location::Network)
}
/// Also called by `panes` for a pane of a dual-pane tab (inside its own `Ui`).
pub fn start_page(ui: &mut egui::Ui, app: &mut App) {
    let loc = app.pane().location().clone();
    start::show(ui, app, &loc);
}

/// A menu of Windows is open or its command has not returned yet.
pub fn native_command_running(app: &App) -> bool {
    menu::waiting(app)
}

/// Any dialog is on screen.
pub fn dialog_open(app: &App) -> bool {
    app.chrome.dialogs.is_open()
}

/// Ordinary button; returns true when it was clicked.
pub(crate) fn plain_button(ui: &mut egui::Ui, text: &str) -> bool {
    widgets::plain_button(ui, text, true).clicked()
}

/// Context menus, dialogs, palette, operations panel, toasts.
pub fn overlays(ui: &mut egui::Ui, app: &mut App) {
    sidebar::intercept_drops(app);
    sidebar::show_floating(ui, app);
    menu::show(ui, app);
    ops_panel::show(ui, app);
    toasts::show(ui, app);
    palette::show(ui, app);
    dialogs::show(ui, app);
    motion::slide_in(ui.ctx());
    refresh_places(ui.ctx(), app);
    app.chrome.captured = app.chrome.captures_now(ui.ctx());
}

/// The panes execute "Refresh" for their lists. What we show is read again as well.
fn refresh_places(ctx: &egui::Context, app: &mut App) {
    if !app.actions.iter().any(|a| matches!(a, Action::Refresh)) {
        return;
    }
    app.chrome.refresh_places = true;
    if *app.pane().location() == Location::Network {
        app.chrome.places.refresh_network(ctx);
    }
    ctx.request_repaint();
}

pub fn handle(ctx: &egui::Context, app: &mut App, action: Action) {
    match action {
        Action::NewTab => tabs::new_tab(app),
        Action::CloseTab(i) => tabs::close(ctx, app, i),
        Action::CloseOtherTabs(i) => tabs::close_others(ctx, app, i),
        Action::ReopenClosedTab => tabs::reopen(app),
        Action::ActivateTab(i) => tabs::activate(app, i),
        Action::NextTab => tabs::cycle(app, true),
        Action::PrevTab => tabs::cycle(app, false),
        Action::MoveTab { from, to } => tabs::move_tab(app, from, to),
        Action::DuplicateTab(i) => tabs::duplicate(app, i),
        Action::NewWindow => new_window(ctx, app),
        Action::CloseWindow => ctx.send_viewport_cmd(ViewportCommand::Close),
        Action::FocusAddress => address::begin(app),
        Action::FocusSearch => search::focus(app),
        Action::ShowPalette => app.chrome.palette = Some(palette::Palette::new(app, false)),
        Action::ShowSettings => app.chrome.dialogs.open(Dialog::Settings),
        Action::ShowShortcuts => app.chrome.dialogs.open(Dialog::Shortcuts),
        Action::ShowBulkRename => {
            if let Some(bulk) = bulk::BulkRename::new(app) {
                app.chrome.dialogs.open(Dialog::Bulk(Box::new(bulk)));
            }
        }
        Action::ShowTool(kind) => {
            if let Some(tool) = tools::open(app, kind) {
                app.chrome.dialogs.open(Dialog::Tool(tool));
            }
        }
        Action::ConfirmDelete { paths, permanent } if !paths.is_empty() => {
            app.chrome.dialogs.open(Dialog::Delete { paths, permanent })
        }
        Action::ConfirmPartial { verb, count, then } => {
            app.chrome
                .dialogs
                .open(Dialog::Partial { verb, count, then })
        }
        Action::Offer {
            text,
            button,
            action,
        } => app.chrome.toasts.offer(text, button, *action),
        Action::ConfirmUndo {
            label,
            redo,
            changed,
        } => app.chrome.dialogs.open(Dialog::UndoChanged {
            label,
            redo,
            changed,
        }),
        Action::ConfirmEmptyRecycleBin if !cfg!(windows) => {
            let dialog = empty_trash::EmptyTrash::new(ctx);
            app.chrome.dialogs.open(Dialog::Tool(Box::new(dialog)));
        }
        Action::ConfirmEmptyRecycleBin => {
            app.chrome.places.refresh_bin(ctx);
            app.chrome.dialogs.open(Dialog::EmptyBin);
        }
        Action::ContextMenu { pos, background } => {
            let tags = tags::of_selection(app);
            app.chrome.menus.open(pos, background, tags);
        }
        Action::NativeMenu {
            pos,
            background,
            extended,
        } => menu::native(ctx, app, pos, background, extended),
        Action::TogglePin(path) => toggle_pin(app, path),
        Action::SaveSearch => saved::ask(app),
        Action::RenameSavedSearch(search) => saved::ask_new_name(app, search),
        Action::RemoveSavedSearch(search) => saved::remove(app, &search),
        Action::ToggleTag(tag) => tags::toggle(app, tag),
        Action::RenameTag(tag) => saved::ask_tag_name(app, tag),
        Action::ForgetTags(gone) => tags::forget(app, gone),
        Action::MapNetworkDrive if !cfg!(windows) => {
            let dialog = connect::Connect::default();
            app.chrome.dialogs.open(Dialog::Tool(Box::new(dialog)));
        }
        Action::MapNetworkDrive => {
            let hwnd = app.hwnd;
            app.chrome.fire(ctx, "map-drive", move || {
                fx_shell::launch::map_network_drive(hwnd)
            });
        }
        Action::Eject(root) => eject(ctx, app, root),
        Action::OpenInExplorer(target) => {
            app.chrome.fire(ctx, "explorer", move || {
                fx_shell::launch::open_in_explorer(&target)
            });
        }
        Action::Zoom(factor) => {
            let zoom = if factor > 0.0 {
                ctx.zoom_factor() * factor
            } else {
                1.0
            };
            ctx.set_zoom_factor(zoom.clamp(*ZOOM.start(), *ZOOM.end()));
        }
        Action::Toast { text, error: true } => app.chrome.toasts.add(text, true, None),
        Action::Toast { text, error: false } => app.chrome.toasts.hint(text),
        Action::OpFinished {
            label,
            outcome,
            was_undo,
            undo,
        } => {
            app.chrome.refresh_places = true;
            app.chrome.dialogs.op_finished(&outcome);
            toasts::op_finished(app, &label, &outcome, was_undo, undo);
            ctx.request_repaint();
        }
        other => change_setting(app, other),
    }
}

/// Actions that change the settings.
fn change_setting(app: &mut App, action: Action) {
    let before = app.settings.clone();
    let s = &mut app.settings;
    match action {
        Action::SetSidePane(side) => s.side_pane = side,
        Action::ToggleSidebar => s.sidebar_visible = !s.sidebar_visible,
        Action::SetTheme(theme) => s.theme = theme,
        Action::ToggleShowHidden => s.show_hidden = !s.show_hidden,
        Action::ToggleShowExtensions => s.show_extensions = !s.show_extensions,
        Action::ToggleCheckboxes => s.show_checkboxes = !s.show_checkboxes,
        Action::ToggleFolderSizes => s.folder_sizes = !s.folder_sizes,
        Action::ToggleCompact => s.compact = !s.compact,
        _ => return,
    }
    // Side pane only: nothing else depends on it.
    if app.settings.side_pane == SidePane::None {
        app.chrome.side = Default::default();
    }
    dialogs::settings_changed(app, &before);
}

/// The system refuses to eject a drive while anything on it is open, including our own folder watchers.
fn eject(ctx: &egui::Context, app: &mut App, root: PathBuf) {
    if app
        .pane()
        .location()
        .folder()
        .is_some_and(|p| is_same_or_inside(p, &root))
    {
        app.push(Action::Navigate(Location::ThisPc));
    }
    app.chrome.side = Default::default();
    app.chrome.sidebar.collapse(&root);
    panes::release_drive(app, &root);
    let drive = app.chrome.places.drives.iter().find(|d| d.root == root);
    let on_server = drive.is_some_and(|d| d.kind == fx_shell::places::DriveKind::Network);
    // Everything on a Mac has a name, and "/Volumes/Stick" is not it.
    let name = match drive.filter(|_| !cfg!(windows)) {
        Some(d) => d.name.clone(),
        None => root.display().to_string(),
    };
    let done = if on_server {
        trf("{drive} is not connected any more", &[("drive", &name)])
    } else {
        trf("{drive} can be removed now", &[("drive", &name)])
    };
    let job = Job::spawn(ctx, "eject", move |_| {
        // The current directory of a process counts as an open folder as well.
        if std::env::current_dir().is_ok_and(|dir| is_same_or_inside(&dir, &root)) {
            let _ = std::env::set_current_dir(std::env::temp_dir());
        }
        // Let watchers and running listings close their handles.
        std::thread::sleep(Duration::from_millis(400));
        fx_shell::launch::eject(&root)
    });
    app.chrome.calls.push(Call {
        job,
        success: Some(done),
        then: None,
    });
}

fn toggle_pin(app: &mut App, path: PathBuf) {
    let before = app.settings.pinned.len();
    app.settings.pinned.retain(|p| !same_path(p, &path));
    if app.settings.pinned.len() == before {
        app.settings.pinned.push(path);
    }
    app.chrome.save_soon();
}

/// Another process with the current place; its own settings file is the same.
fn new_window(ctx: &egui::Context, app: &mut App) {
    let address = app.pane().location().address();
    app.chrome.fire(ctx, "new-window", move || {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        std::process::Command::new(exe)
            .arg(address)
            .spawn()
            .map(drop)
            .map_err(|e| trf("Could not open a new window: {error}", &[("error", &e)]))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_reads_drives_and_places_again() {
        let mut ui = egui_kittest::Harness::builder().build_ui_state(
            |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    App::new(ui.ctx(), Default::default(), None, 0, Vec::new())
                })
                .frame(ui)
            },
            None,
        );
        ui.run_steps(3);
        assert_eq!(
            *ui.state().as_ref().unwrap().pane().location(),
            Location::Home
        );
        let waiting = |app: &Option<App>| app.as_ref().unwrap().chrome.refresh_places;
        assert!(!waiting(ui.state()));
        ui.state_mut().as_mut().unwrap().push(Action::Refresh);
        ui.step();
        assert!(waiting(ui.state()));
        ui.step();
        assert!(!waiting(ui.state()), "done once");
    }
}
