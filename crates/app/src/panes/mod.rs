//! Everything inside a file pane: loading, live refresh, views, selection, rename, drag & drop and the execution of file
//! and navigation actions. `state.rs`, `lib.rs` and `chrome` use only the functions of this file.
mod body;
mod columns;
mod details;
mod dnd;
mod entry;
mod exec;
mod grid;
mod input;
mod layout;
mod loader;
mod merge;
mod nav;
mod ops;
mod paint;
mod pool;
mod rename;
mod rows;
mod sizes;
mod sync;
pub(crate) mod tagged;
mod temps;
mod transfer;
mod undoing;
mod util;

#[cfg(test)]
#[path = "../../tests/panes_common/fake.rs"]
mod fake_files;
#[cfg(test)]
mod fake {
    pub fn engine() -> super::Engine {
        super::Engine {
            run: super::fake_files::runner(),
            open: std::sync::Arc::new(|_| Ok(())),
        }
    }
}
#[cfg(test)]
pub(crate) use fake_files::runner as stand_in;
#[cfg(test)]
mod races;

pub use entry::{menu_entry, set_menu_entry};
pub use ops::{Engine, OpInner, Report, cancel, is_pending, progress, recycle_copies};
pub(crate) use paint::thumbnail;
pub use sync::First;
pub(crate) use sync::set_tags;

use crate::state::{App, ImageCache, Pane};
use crate::{Action, chrome};
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui::{self, Rect, vec2};
use fx_core::i18n::tr;
use fx_core::settings::{FolderView, Settings};
use fx_core::tags::Tags;
use fx_core::view::{Column, ViewModel, ViewSpec};
use fx_core::{Entry, Location};
use fx_fs::watch::WatchEvent;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// How long the previous folder stays visible while the next one is being read.
const GRACE: Duration = Duration::from_millis(120);

/// The previous listing, painted (but not usable) until the new one arrives.
struct Ghost {
    entries: Arc<Vec<Entry>>,
    view: ViewModel,
    folder_view: FolderView,
    dir: Option<PathBuf>,
    archive: bool,
    offset: (f64, f64),
    until: Instant,
}

/// Items to select as soon as they show up in the listing.
struct SelectAfter {
    keys: HashSet<OsString>,
    rename: bool,
    until: Instant,
}

struct Kept {
    place: Place,
    /// Names of the selected items, or of the others if those are fewer.
    names: HashSet<OsString>,
    all_but: bool,
}

/// Where a location was left, to restore it on Back / Forward / Up.
#[derive(Clone)]
struct Place {
    offset: (f64, f64),
    focus: Option<OsString>,
}

#[derive(Default)]
pub struct PaneInner {
    // Loading and refreshing.
    load: Option<loader::Load>,
    job: Option<loader::Job>,
    pending: loader::Pending,
    spec: Option<ViewSpec>,
    /// Coloured tags of all items, as this window knows them.
    pub(crate) tags: Arc<Tags>,
    fail: Option<loader::Failure>,
    ghost: Option<Ghost>,
    /// Folder and kind of the listing in `entries` (which may lag behind the history for a moment).
    shown: Option<(Option<PathBuf>, bool)>,
    shown_view: Option<FolderView>,
    watcher: util::Watched,
    events: Option<Receiver<WatchEvent>>,
    visible: bool,
    /// Opposite of `visible`, shared with workers: they don't cause repaints for a pane nobody sees.
    hidden: Arc<AtomicBool>,
    hidden_since: Option<Instant>,
    /// Selection of a listing that was dropped to save memory while its tab was in the background.
    kept: Option<Kept>,
    /// The listing may be out of date because it was not watched.
    stale: bool,
    leaving: bool,
    /// Resume watching at this time.
    watch_again: Option<Instant>,
    /// While the folder can't be shown because it is not there.
    look: sync::Look,
    /// Renames in progress, so that selection and focus follow them.
    renames: Vec<rename::Expected>,
    /// Items that vanished under their old name and whose new name has not been listed yet.
    orphans: Vec<rename::Orphan>,
    /// New name of an item while the shell is still renaming it.
    renaming: Vec<(u32, String)>,
    select_after: Option<SelectAfter>,
    /// Counts what the user does to selection, focus, scroll position and location. A finishing operation selects its
    /// items only if nothing of that has happened since it was started.
    moves: u64,
    /// The focus has come from a deleted item: it is shown, although nothing is selected.
    handed_on: bool,
    /// "Select all" was chosen while the listing is still coming in: applies to what is yet to come as well.
    all: bool,
    places: Vec<(Location, Place)>,
    restore: Option<Place>,

    // Drawing.
    rows: rows::RowCache,
    layout: Option<layout::Layout>,
    /// Item area on screen in the last frame.
    body: Option<Rect>,
    offset: (f64, f64),
    /// Scroll to this position in the next frame.
    scroll_to: Option<(f64, f64)>,
    /// First visible item and its distance from the top edge, to keep the view still when items come and go.
    top: Option<(u32, f64)>,
    anchor: Option<(u32, f64)>,
    /// Scroll this entry into view.
    reveal: Option<u32>,
    collapsed: HashSet<String>,
    list_chars: Option<usize>,
    /// Room for the dots of tags beside the names in the List and Small views.
    dots: Option<f32>,
    /// Columns of the List view.
    columns: Option<columns::Columns>,
    marks: Option<(String, Vec<String>)>,
    drag_column: Option<(Column, f32)>,

    // Input.
    press: Option<input::Press>,
    /// Item of the last click, so that a double click can't end on another one that moved there in between.
    clicked: Option<u32>,
    marquee: Option<input::Marquee>,
    typed: input::TypeAhead,
    wheel: f32,
    rename: Option<rename::RenameBox>,
    rename_wait: Option<(u32, f64)>,
}

impl PaneInner {
    /// The user selects something else: nothing that is still on its way may change that.
    fn new_selection(&mut self) {
        self.user_moved();
        self.orphans.clear();
        self.all = false;
        self.handed_on = false;
        self.rename_wait = None;
    }
    /// The user is working with what is selected and visible now: leave it alone.
    fn user_moved(&mut self) {
        self.moves += 1;
        self.select_after = None;
    }
    fn source(&self) -> (Option<PathBuf>, bool) {
        self.shown.clone().unwrap_or_default()
    }
}

/// Continuation of background work, run on the UI thread.
type Then = Box<dyn FnOnce(&egui::Context, &mut App) + Send>;

/// App-wide state of the panes.
pub struct PanesState {
    tx: Sender<Then>,
    rx: Receiver<Then>,
    dnd: dnd::Dnd,
    cut: Option<transfer::Cut>,
    archive_clip: Option<transfer::ArchiveClip>,
    engine: ops::Engine,
    undoing: undoing::Undoing,
    temps: temps::Temps,
    sizes: sizes::Sizes,
    menu_entry: entry::State,
    /// The first listing, until its pane is made.
    pub(crate) first: Option<First>,
    /// Share of the left pane in dual-pane mode.
    split: f32,
    /// Columns that only exist in search results and the Recycle Bin.
    folder_width: f32,
    deleted_width: f32,
    /// An operation has reported errors since the user was last called.
    pub(crate) trouble: bool,
}

/// Remove what is left of earlier sessions, and tell the user about files of theirs among it.
fn tidy_temporary_files(ctx: &egui::Context, tx: Sender<Then>) {
    let ctx = ctx.clone();
    pool::run(move || {
        for dir in temps::clean_up(&temps::base()).into_iter().take(3) {
            let text =
                tr("Files you saved while looking at something from an archive are still in a temporary folder. Move them to a safe place.")
                    .to_owned();
            let action = Box::new(Action::ShowKept(dir));
            let offer = Action::Offer {
                text,
                button: tr("Open folder").into(),
                action,
            };
            let _ = tx.send(Box::new(move |_, app| app.push(offer)));
            ctx.request_repaint();
        }
    });
}

/// Number of file operations that have not ended, including those that are about to start.
pub fn working(app: &App) -> usize {
    app.ops.len() + undoing::held(app)
}

/// Stop all file operations; they still need a moment to end.
pub fn cancel_all(app: &mut App) {
    undoing::drop_held(app);
    for op in &app.ops {
        op.handle.control.cancel();
    }
}

impl PanesState {
    pub fn new(ctx: &egui::Context, hwnd: isize) -> Self {
        let (tx, rx) = unbounded();
        if hwnd != 0 {
            tidy_temporary_files(ctx, tx.clone());
            entry::repair_later();
        }
        Self {
            tx,
            rx,
            dnd: dnd::Dnd::new(ctx, hwnd),
            cut: None,
            archive_clip: None,
            engine: ops::Engine::default(),
            undoing: Default::default(),
            temps: Default::default(),
            sizes: sizes::Sizes::default(),
            menu_entry: Default::default(),
            first: None,
            split: 0.5,
            folder_width: 260.0,
            deleted_width: 150.0,
            trouble: false,
        }
    }
    /// Share of the left one of two panes.
    pub fn split(&self) -> f32 {
        self.split
    }
    pub fn set_split(&mut self, share: f32) {
        self.split = share;
    }
    /// Files being dragged inside the window (so tabs, sidebar and breadcrumbs can act as drop targets).
    pub fn dragging(&self) -> bool {
        self.dnd.dragging()
    }
}

/// Make `response` a drop target for `dest` (highlight, spring-open after ~700 ms hover via `Action::Navigate` when
/// `spring` is true, emits `Action::Drop`). Works for internal drags and for files dragged in from other programs.
pub fn drop_zone(app: &mut App, response: &egui::Response, dest: &Path, spring: bool) {
    if !app.panes.dragging() {
        return;
    }
    let zone = dnd::Zone {
        layer: response.layer_id,
        rect: response.interact_rect,
        dest,
        spring: spring.then_some(dnd::Spring::Active),
    };
    if app.panes.dnd.offer(&response.ctx, zone) {
        let p = response
            .ctx
            .layer_painter(response.layer_id)
            .with_clip_rect(response.interact_rect);
        dnd::highlight(&p, response.interact_rect, &app.chrome.theme);
    }
}

/// Make a widget start a file drag (used by sidebar/breadcrumbs if desired).
pub fn start_drag(app: &mut App, paths: Vec<PathBuf>) {
    let ctx = app.ctx.clone();
    app.panes.dnd.start(&ctx, paths);
}

/// Tests use this to stay away from the shell and the Recycle Bin.
pub fn set_engine(app: &mut App, engine: Engine) {
    app.panes.engine = engine;
}

/// Something that `Action::Paste` could paste: files on the clipboard, or items copied inside an archive.
pub fn can_paste(app: &App) -> bool {
    app.panes
        .archive_clip
        .as_ref()
        .is_some_and(transfer::ArchiveClip::is_current)
        || fx_shell::clipboard::has_files()
}

/// Close everything we keep open on a drive (folder watchers, listings, searches, size calculations). To be called before
/// ejecting it. If that fails, the panes go back to normal by themselves after some seconds.
pub fn release_drive(app: &mut App, root: &Path) {
    app.panes.sizes.forget_requests();
    let ctx = app.ctx.clone();
    for pane in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
        let on_drive = match pane.location() {
            Location::Folder(dir) => dnd::same_volume(dir, root),
            Location::Archive { zip, .. } => dnd::same_volume(zip, root),
            Location::Search { root: from, .. } => from
                .as_deref()
                .is_none_or(|from| dnd::same_volume(from, root)),
            _ => false,
        };
        if on_drive {
            sync::release(&ctx, pane);
        }
    }
}

pub fn initial_view(settings: &Settings, loc: &Location) -> FolderView {
    match loc {
        Location::Folder(dir) => settings.view_for(dir),
        _ => FolderView {
            mode: fx_core::view::ViewMode::Details,
            ..settings.default_view.clone()
        },
    }
}

/// For a new pane. The first one with that location takes over the listing that was begun before there was a window.
pub fn start_load(ctx: &egui::Context, settings: &Settings, st: &mut PanesState, pane: &mut Pane) {
    let ours = |f: &mut First| f.is_for(pane.location());
    let first = st.first.take_if(ours);
    sync::start_or_adopt(ctx, settings, pane, first);
}

/// Settings that influence every list changed (hidden files, extensions, folders first...): rebuild all views.
pub fn rebuild_all(app: &mut App) {
    for pane in app.tabs.iter_mut().flat_map(|t| &mut t.panes) {
        pane.inner.rows.clear();
        sync::refresh_view(&app.settings, pane);
    }
}

/// The user has just pressed something that may act on the selection. What it acts on is what was on screen at that moment,
/// so results of background work have to wait for the next frame.
fn acting(ctx: &egui::Context) -> bool {
    use egui::{Event, Key};
    let moves_only = |key: &Key| {
        matches!(
            key,
            Key::ArrowUp
                | Key::ArrowDown
                | Key::ArrowLeft
                | Key::ArrowRight
                | Key::PageUp
                | Key::PageDown
                | Key::Home
                | Key::End
        )
    };
    ctx.input(|i| {
        i.events.iter().any(|e| match e {
            Event::Key { key, pressed, .. } => *pressed && !moves_only(key),
            Event::Copy | Event::Cut | Event::Paste(_) | Event::PasteImage(_) => true,
            Event::PointerButton { .. } | Event::AccessKitActionRequest(_) => true,
            _ => false,
        })
    })
}

pub fn pump(ctx: &egui::Context, app: &mut App) {
    let hold = acting(ctx);
    if hold {
        ctx.request_repaint();
    } else {
        pump_operations(ctx, app);
    }
    dnd::begin_frame(ctx, app);
    transfer::pump(app);
    app.panes.sizes.poll();
    sync::pump(ctx, app, hold);
}

/// Also while the window is minimised, when nothing else of this module runs.
pub fn pump_operations(ctx: &egui::Context, app: &mut App) {
    run_continuations(ctx, app);
    ops::pump(ctx, app);
    undoing::pump(app);
}

fn run_continuations(ctx: &egui::Context, app: &mut App) {
    // Only what is there now: a continuation may queue another one.
    for _ in 0..app.panes.rx.len() {
        if let Ok(then) = app.panes.rx.try_recv() {
            then(ctx, app);
        }
    }
}

/// Everything needed to draw one pane, borrowed from different parts of the app.
struct View<'a> {
    pane: &'a mut Pane,
    images: &'a mut ImageCache,
    settings: &'a mut Settings,
    st: &'a mut PanesState,
    actions: &'a mut Vec<Action>,
    theme: chrome::Theme,
    /// The active pane of the tab.
    active: bool,
    /// Keyboard input belongs to this pane.
    keys: bool,
    /// False while the previous listing is shown for a moment: no input.
    live: bool,
    dir: Option<PathBuf>,
    archive: bool,
}

fn view(app: &mut App, index: usize, keys: bool) -> Option<View<'_>> {
    let tab_index = app.active_tab.min(app.tabs.len() - 1);
    let App {
        tabs,
        images,
        settings,
        panes,
        actions,
        chrome,
        ..
    } = app;
    let tab = &mut tabs[tab_index];
    let active = tab.active == index;
    let pane = tab.panes.get_mut(index)?;
    let (dir, archive) = nav::source_of(pane.location());
    Some(View {
        pane,
        images,
        settings,
        st: panes,
        actions,
        theme: chrome.theme,
        active,
        keys: keys && active,
        live: true,
        dir,
        archive,
    })
}

/// One pane, or two side by side with a draggable splitter; clicking a pane activates it.
pub fn show(ui: &mut egui::Ui, app: &mut App) {
    let area = ui.available_rect_before_wrap();
    ui.allocate_rect(area, egui::Sense::hover());
    let ctx = ui.ctx().clone();
    let keys = !app.chrome.captures_keyboard(&ctx)
        && ctx.memory(|m| m.focused()).is_none()
        && !egui::Popup::is_any_open(&ctx)
        && !app.panes.dragging();
    if app.tab().panes.len() < 2 {
        show_pane(ui, app, 0, area, keys);
    } else {
        const GAP: f32 = 7.0;
        let room = (area.width() - GAP).max(1.0);
        let min = (160.0 / room).min(0.5);
        let split = app.panes.split.clamp(min, 1.0 - min);
        let mid = area.left() + (room * split).round();
        let bar = Rect::from_x_y_ranges(mid..=mid + GAP, area.y_range());
        let left = area.with_max_x(bar.left());
        let right = area.with_min_x(bar.right());
        activate_on_press(ui, app, [left, right]);
        show_pane(ui, app, 0, left, keys);
        show_pane(ui, app, 1, right, keys);
        let r = ui.interact(
            bar,
            ui.scope_id().with("splitter"),
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        let theme = app.chrome.theme;
        ui.painter().rect_filled(bar, 0, theme.bg);
        if r.hovered() || r.dragged() {
            ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            ui.painter().rect_filled(
                bar.shrink2(vec2(2.0, 0.0)),
                2,
                theme.accent.gamma_multiply(0.6),
            );
        }
        if let Some(p) = r.interact_pointer_pos().filter(|_| r.dragged()) {
            app.panes.split = ((p.x - GAP / 2.0 - area.left()) / room).clamp(min, 1.0 - min);
        }
        if r.double_clicked() {
            app.panes.split = 0.5;
        }
    }
    if !acting(&ctx) {
        run_continuations(&ctx, app);
    }
}

/// Any button pressed over a pane makes it the active one before the click is processed.
fn activate_on_press(ui: &egui::Ui, app: &mut App, rects: [Rect; 2]) {
    let pressed = ui.input(|i| {
        i.pointer
            .any_pressed()
            .then(|| i.pointer.interact_pos())
            .flatten()
    });
    let Some(pos) = pressed.filter(|&p| ui.ctx().layer_id_at(p) == Some(ui.layer_id())) else {
        return;
    };
    if let Some(i) = rects.iter().position(|r| r.contains(pos)) {
        app.tab_mut().active = i;
    }
}

fn show_pane(ui: &mut egui::Ui, app: &mut App, index: usize, rect: Rect, keys: bool) {
    let theme = app.chrome.theme;
    let dual = app.tab().panes.len() > 1;
    let Some(pane) = app.tab().panes.get(index) else {
        return;
    };
    let (id, loc) = (pane.id, pane.location().clone());
    ui.painter().rect_filled(rect, 0, theme.bg);
    let mut rect = rect;
    if dual {
        let title = rect.with_max_y(rect.top() + 26.0);
        rect.min.y = title.bottom();
        pane_title(ui, app, index, title, &loc);
    }
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(("pane", id)).max_rect(rect));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    if chrome::is_start_location(&loc) {
        // Chrome draws the active pane; for the moment this is it.
        let active = std::mem::replace(&mut app.tab_mut().active, index);
        chrome::start_page(&mut child, app);
        app.tab_mut().active = active;
    } else if let Some(mut v) = view(app, index, keys) {
        body::show(&mut v, &mut child, rect);
    }
}

fn pane_title(ui: &egui::Ui, app: &App, index: usize, rect: Rect, loc: &Location) {
    let theme = &app.chrome.theme;
    let active = app.tab().active == index;
    let p = ui.painter().with_clip_rect(rect);
    p.rect_filled(rect, 0, theme.bg);
    let line = if active { theme.accent } else { theme.line };
    p.rect_filled(rect.with_max_y(rect.top() + 2.0), 0, line);
    let text = paint::Text {
        text: &loc.address(),
        font: egui::TextStyle::Small.resolve(ui.style()),
        color: if active { theme.text } else { theme.text_dim },
        width: rect.width() - 16.0,
        rows: 1,
        align: egui::Align::Min,
        mark: None,
    };
    // The end of a long path tells the panes apart.
    let (g, _) = paint::name(&p, text);
    paint::text_in(&p, rect.shrink2(vec2(8.0, 0.0)), g, theme.text);
}

pub fn drag_overlay(ui: &mut egui::Ui, app: &mut App) {
    dnd::overlay(ui, app);
}

/// Returns the action back when it is not one of ours.
pub fn handle(ctx: &egui::Context, app: &mut App, action: Action) -> Option<Action> {
    exec::handle(ctx, app, action)
}
