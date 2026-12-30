//! Navigation pane with the sections Favorites (home, pinned folders), Saved searches, Tags, Cloud and Locations (drives as a folder tree, network,
//! Recycle Bin). In narrow windows it is hidden and slides over the file list when asked for.
use super::fonts::medium;
use super::icons::{self, Icon};
use super::places::used_share;
use super::theme::Theme;
use super::tree::{Line, Tree};
use super::widgets::{self, IconButton, MenuItem, menu_separator};
use crate::pictures::Pic;
use crate::state::App;
use crate::{Action, panes};
use eframe::egui::{self, Id, Rect, Response, Sense, Stroke, Ui, accesskit::Role, pos2, vec2};
use fx_core::Location;
use fx_core::i18n::{msg, tr, trf, trn};
use fx_core::location::same_path;
use fx_core::settings::SavedSearch;
use fx_core::tags::Tag;
use fx_shell::places::DriveKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Drop destinations that are not folders (the last component is what the drag hint shows). `intercept_drops` turns them into the right action before anything runs.
const DROP_ON_BIN: &str = "shell:bin\\Recycle Bin";
const DROP_ON_PINS: &str = "shell:pins\\Pinned folders";

/// What the drag hint says about these two.
pub fn drop_name(dest: &Path) -> Option<&'static str> {
    match dest.to_str()? {
        DROP_ON_BIN => Some(tr("Recycle Bin")),
        DROP_ON_PINS => Some(tr("Pinned folders")),
        _ => None,
    }
}

pub struct Sidebar {
    tree: Tree,
    this_pc_open: bool,
    network_open: bool,
    /// Pinned item being moved.
    dragged_pin: Option<usize>,
    /// Laid over the file list: open for the place it was opened at.
    floating: Option<Location>,
    docked: bool,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            tree: Tree::default(),
            this_pc_open: true,
            network_open: false,
            dragged_pin: None,
            floating: None,
            docked: true,
        }
    }
}

impl Sidebar {
    pub fn pump(&mut self) {
        self.tree.pump();
    }
    /// Forget the branches of a drive and stop reading them.
    pub fn collapse(&mut self, root: &Path) {
        self.tree.forget(root);
    }
}

#[derive(Clone, Debug)]
enum Kind {
    Virtual(Location),
    Pin(usize),
    Search(SavedSearch),
    Tag(Tag),
    Cloud,
    Drive(usize),
    Folder,
    NetPlace,
    Note,
    /// Title of a section.
    Section,
}

#[derive(Clone, Debug)]
struct Row {
    kind: Kind,
    depth: usize,
    label: Arc<str>,
    path: Option<Arc<Path>>,
    expanded: Option<bool>,
}

impl Row {
    fn new(kind: Kind, depth: usize, label: impl Into<Arc<str>>, path: Option<Arc<Path>>) -> Self {
        Self {
            kind,
            depth,
            label: label.into(),
            path,
            expanded: None,
        }
    }
    fn location(&self) -> Option<Location> {
        match &self.kind {
            Kind::Virtual(l) => Some(l.clone()),
            Kind::Search(s) => Some(s.location()),
            Kind::Tag(tag) => Some(tag.location()),
            _ => self
                .path
                .as_deref()
                .map(|p| Location::Folder(p.to_path_buf())),
        }
    }
}

/// Folder name for display; drive roots and shares have none.
pub fn folder_label(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn rows(app: &App) -> Vec<Row> {
    let side = &app.chrome.sidebar;
    let places = &app.chrome.places;
    let section = |title: &'static str| Row::new(Kind::Section, 0, title, None);
    // Dropping folders on Home pins them, as in Explorer.
    let home = if app.panes.dragging() {
        tr("Home (drop to pin)")
    } else {
        tr("Home")
    };
    let mut v = vec![
        section(tr("Favorites")),
        Row::new(Kind::Virtual(Location::Home), 0, home, None),
    ];
    for (i, p) in app.settings.pinned.iter().enumerate() {
        // Localised names for the known folders, plain names for everything else.
        let known = places.folders.known.iter().find(|k| same_path(&k.path, p));
        let label = known.map_or_else(|| folder_label(p), |k| k.name.clone());
        v.push(Row::new(Kind::Pin(i), 0, label, Some(p.as_path().into())));
    }
    if !app.settings.saved_searches.is_empty() {
        v.push(section(tr("Saved searches")));
    }
    for s in &app.settings.saved_searches {
        v.push(Row::new(Kind::Search(s.clone()), 0, s.name.as_str(), None));
    }
    let tags = app.tags.now();
    let used = tags.in_use();
    if !used.is_empty() {
        v.push(section(tr("Tags")));
    }
    for tag in used.iter() {
        v.push(Row::new(Kind::Tag(tag), 0, tags.name(tag), None));
    }
    if !places.settled() {
        return v;
    }
    if !places.folders.cloud.is_empty() {
        v.push(section(tr("Cloud")));
    }
    for c in &places.folders.cloud {
        v.push(Row::new(
            Kind::Cloud,
            0,
            c.name.as_str(),
            Some(c.path.as_path().into()),
        ));
    }
    v.push(section(tr("Locations")));
    let mut pc = Row::new(Kind::Virtual(Location::ThisPc), 0, tr("This PC"), None);
    pc.expanded = Some(side.this_pc_open);
    v.push(pc);
    if side.this_pc_open {
        for (i, d) in places.drives.iter().enumerate() {
            let mut row = Row::new(
                Kind::Drive(i),
                1,
                d.name.as_str(),
                Some(d.root.as_path().into()),
            );
            let open = side.tree.is_expanded(&d.root);
            row.expanded = (d.total > 0 || open).then_some(open);
            v.push(row);
            side.tree.walk(&d.root, 2, &mut |line| {
                v.push(match line {
                    Line::Folder {
                        depth,
                        child,
                        expanded,
                        expandable,
                    } => {
                        let mut row = Row::new(Kind::Folder, depth, child.name, Some(child.path));
                        row.expanded = expandable.then_some(expanded);
                        row
                    }
                    Line::Note { depth, text } => Row::new(Kind::Note, depth, text, None),
                });
            });
        }
    }
    let mut net = Row::new(Kind::Virtual(Location::Network), 0, tr("Network"), None);
    net.expanded = Some(side.network_open);
    v.push(net);
    if side.network_open {
        match &places.network {
            Some(list) if !list.is_empty() => {
                v.extend(list.iter().map(|p| {
                    Row::new(
                        Kind::NetPlace,
                        1,
                        p.name.as_str(),
                        Some(p.path.as_path().into()),
                    )
                }));
            }
            Some(_) if !places.network_loading() => {
                v.push(Row::new(Kind::Note, 1, tr("Nothing found"), None))
            }
            _ => v.push(Row::new(Kind::Note, 1, tr("Searching..."), None)),
        }
    }
    v.push(Row::new(
        Kind::Virtual(Location::RecycleBin),
        0,
        tr("Recycle Bin"),
        None,
    ));
    v
}

/// Windows narrower than this have no room for a permanent sidebar.
const DOCK_FROM: f32 = 760.0;
const WIDTH: f32 = 226.0;

/// Shows or hides the sidebar; there only while it is not docked.
pub fn toggle_button(ui: &mut Ui, app: &mut App, t: &Theme) {
    if app.chrome.sidebar.docked {
        return;
    }
    let open = app.chrome.sidebar.floating.is_some();
    let resp = IconButton::new(Icon::Menu, tr("Sidebar"))
        .selected(open)
        .size(30.0)
        .show(ui, t);
    if resp.clicked() {
        if ui.ctx().content_rect().width() >= DOCK_FROM {
            app.push(Action::ToggleSidebar);
        } else {
            let here = app.pane().location().clone();
            app.chrome.sidebar.floating = (!open).then_some(here);
        }
    }
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let window = ui.available_width();
    let docked = app.settings.sidebar_visible && window >= DOCK_FROM;
    app.chrome.sidebar.docked = docked;
    if !docked {
        return;
    }
    app.chrome.sidebar.floating = None;
    let frame = egui::Frame::new().fill(t.sidebar);
    egui::Panel::left("chrome-sidebar")
        .resizable(true)
        .default_size(WIDTH)
        .size_range(180.0..=(window * 0.4).clamp(190.0, 520.0))
        .frame(frame)
        .show(ui, |ui| content(ui, app, &t));
}

/// The sidebar of a narrow window, above everything but menus and dialogs. Closes after its work is done.
pub fn show_floating(ui: &Ui, app: &mut App) {
    if app.chrome.sidebar.floating.is_none() {
        return;
    }
    let t = app.chrome.theme;
    let ctx = ui.ctx().clone();
    let window = ctx.content_rect();
    let top = 42.0;
    let size = vec2(
        WIDTH.min(window.width() - 60.0),
        window.height() - top - 8.0,
    );
    let shown = egui::Area::new(Id::unique("floating-sidebar"))
        .order(egui::Order::Middle)
        .fixed_pos(window.min + vec2(8.0, top))
        .show(&ctx, |ui| {
            egui::Frame::new()
                .fill(t.sidebar)
                .stroke(Stroke::new(1.0, t.line))
                .corner_radius(super::theme::MENU_RADIUS)
                .shadow(t.shadow())
                .show(ui, |ui| {
                    ui.set_min_size(size);
                    ui.set_max_size(size);
                    content(ui, app, &t);
                });
        });
    let (pressed, escape) = ctx.input(|i| {
        let at = i.pointer.any_pressed().then(|| i.pointer.interact_pos());
        (at.flatten(), i.key_pressed(egui::Key::Escape))
    });
    let menu = egui::Popup::is_any_open(&ctx);
    // The toggle button above deals with clicks on itself.
    let outside = pressed
        .is_some_and(|p| p.y > window.top() + top && !shown.response.rect.contains(p) && !menu);
    let moved = app.chrome.sidebar.floating.as_ref() != Some(app.pane().location());
    if outside || moved || (escape && !menu) {
        app.chrome.sidebar.floating = None;
    }
}

const PAD: f32 = 10.0;

fn row_height(t: &Theme, compact: bool, row: &Row) -> f32 {
    let item = if compact { 26.0 } else { 32.0 };
    match row.kind {
        Kind::Section => item + 2.0,
        Kind::Note => t.row_height - 6.0,
        // Always the same, whether the drive has answered yet or not.
        Kind::Drive(_) => item + 12.0,
        _ => item,
    }
}

fn usage(app: &App, drive: usize) -> Option<f32> {
    app.chrome.places.drives.get(drive).and_then(used_share)
}

fn content(ui: &mut Ui, app: &mut App, t: &Theme) {
    let rows = rows(app);
    let here = app.pane().location().clone();
    let compact = app.settings.compact;
    egui::ScrollArea::vertical()
        .id_salt("sidebar-scroll")
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, view| {
            let origin = ui.max_rect().min;
            let width = ui.available_width();
            let mut y = 6.0;
            for row in &rows {
                let h = row_height(t, compact, row);
                // Pinned rows are always built: a drag must survive scrolling.
                let visible = y + h >= view.top() && y <= view.bottom();
                if visible || matches!(row.kind, Kind::Pin(_)) {
                    let rect =
                        Rect::from_min_size(origin + vec2(PAD, y), vec2(width - 2.0 * PAD, h));
                    show_row(ui, app, t, row, rect, &here);
                }
                y += h;
            }
            let all = Rect::from_min_size(origin, vec2(width, y + 8.0));
            ui.allocate_rect(all, Sense::hover());
        });
}

fn is_current(row: &Row, here: &Location) -> bool {
    match (&row.kind, here) {
        (Kind::Virtual(l), h) => l == h,
        (Kind::Search(s), h) => s.location() == *h,
        (Kind::Tag(tag), h) => Tag::of_location(h) == Some(*tag),
        (_, Location::Folder(h)) => row.path.as_deref().is_some_and(|p| same_path(p, h)),
        _ => false,
    }
}

fn show_row(ui: &mut Ui, app: &mut App, t: &Theme, row: &Row, rect: Rect, here: &Location) {
    // Drives stand right below "This PC", at the same level.
    let indent = 14.0 * row.depth.saturating_sub(1).min(12) as f32;
    let y = rect.center().y;
    match row.kind {
        Kind::Section => {
            let at = pos2(rect.left() + 14.0, rect.bottom() - 11.0);
            let room = rect.width() - 14.0;
            widgets::line(ui, at, &row.label, medium(11.5), t.text_faint, room);
            return;
        }
        Kind::Note => {
            widgets::line(
                ui,
                pos2(rect.left() + indent + 42.0, y),
                &row.label,
                widgets::small(ui),
                t.text_faint,
                rect.width() - indent - 46.0,
            );
            return;
        }
        _ => {}
    }
    let id = match (&row.kind, &row.path) {
        (Kind::Pin(_), Some(p)) => Id::unique(("side-pin", p.as_os_str())),
        (Kind::Search(s), _) => Id::unique(("side-search", &s.query, s.root.as_deref())),
        (Kind::Tag(tag), _) => Id::unique(("side-tag", tag)),
        (kind, path) => Id::unique((
            "side",
            std::mem::discriminant(kind),
            &row.label,
            path.as_deref(),
        )),
    };
    let sense = if matches!(row.kind, Kind::Pin(_)) {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let resp = ui.interact(rect, id, sense);
    let current = is_current(row, here);
    if ui.is_rect_visible(rect) {
        widgets::paint_state(ui, t, rect, &resp, current);
        let used = match row.kind {
            Kind::Drive(i) => usage(app, i),
            _ => None,
        };
        let icon = Rect::from_center_size(
            pos2(rect.left() + indent + 23.0, y),
            egui::Vec2::splat(18.0),
        );
        row_icon(ui, app, row, icon, current);
        let mut right = rect.right() - 10.0;
        if eject_button(ui, app, t, row, rect) {
            right -= 22.0;
        }
        let left = icon.right() + 10.0;
        let text_y = if used.is_some() { y - 5.0 } else { y };
        let (font, color) = if current {
            (medium(widgets::body(ui).size), t.on_accent)
        } else {
            (widgets::body(ui), t.text)
        };
        let at = pos2(left, text_y);
        widgets::line(ui, at, &row.label, font, color, right - left);
        if let Some(used) = used {
            let bar = Rect::from_min_size(
                pos2(left, y + 7.0),
                vec2((right - left).clamp(4.0, 126.0), 4.0),
            );
            widgets::usage_bar(ui, t, bar, used, current);
        }
    }
    widgets::describe_selected(&resp, Role::TreeItem, current, &row.label);
    chevron(ui, app, t, row, rect, indent, current);
    clicks(ui, app, row, &resp);
    drops(app, row, &resp);
    if let Kind::Pin(i) = row.kind {
        reorder(ui, app, t, i, rect, &resp);
    }
    row_menu(app, t, row, &resp);
    tooltip(app, row, resp);
}

fn row_icon(ui: &Ui, app: &mut App, row: &Row, rect: Rect, current: bool) {
    if matches!(row.kind, Kind::Search(_)) {
        let t = app.chrome.theme;
        let color = if current { t.on_accent } else { t.accent_text };
        icons::paint(ui.painter(), rect.center(), Icon::Search, 15.0, color);
        return;
    }
    if let Kind::Tag(tag) = row.kind {
        let t = app.chrome.theme;
        let p = ui.painter();
        p.circle_filled(rect.center(), 6.0, t.tag(tag));
        if current {
            p.circle_stroke(rect.center(), 6.0, Stroke::new(1.0, t.on_accent));
        }
        return;
    }
    let pic = match (&row.kind, &row.path) {
        (Kind::Virtual(l), _) => super::tabs::location_pic(app, l),
        (Kind::NetPlace, _) => Some(Pic::Server),
        (_, Some(p)) => Some(super::tabs::folder_pic(app, p)),
        _ => None,
    };
    let pic = pic.unwrap_or(Pic::Folder);
    if current {
        widgets::picture_on_selection(ui, &mut app.images, rect, pic);
    } else {
        widgets::picture(ui, &mut app.images, rect, pic);
    }
}

fn chevron(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    row: &Row,
    rect: Rect,
    indent: f32,
    current: bool,
) {
    let Some(open) = row.expanded else { return };
    let r = Rect::from_center_size(
        pos2(rect.left() + indent + 6.0, rect.center().y),
        vec2(16.0, rect.height()),
    );
    let resp = ui.interact(
        r,
        Id::unique(("side-chevron", &row.label, row.path.as_deref())),
        Sense::click(),
    );
    let color = match (current, resp.hovered()) {
        (true, _) => t.on_accent,
        (_, true) => t.text,
        _ => t.text_faint,
    };
    icons::paint(
        ui.painter(),
        r.center(),
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        7.0,
        color,
    );
    let label = if open {
        msg("Collapse {name}")
    } else {
        msg("Expand {name}")
    };
    widgets::describe(&resp, Role::Button, &trf(label, &[("name", &row.label)]));
    if resp.clicked() {
        set_expanded(app, row, !open);
    }
}

fn set_expanded(app: &mut App, row: &Row, on: bool) {
    let ctx = app.ctx.clone();
    match &row.kind {
        Kind::Virtual(Location::ThisPc) => app.chrome.sidebar.this_pc_open = on,
        Kind::Virtual(Location::Network) => {
            app.chrome.sidebar.network_open = on;
            if on {
                app.chrome.places.refresh_network(&ctx);
            }
        }
        _ => {
            if let Some(p) = &row.path {
                let (hidden, system) = (app.settings.show_hidden, app.settings.show_system);
                app.chrome
                    .sidebar
                    .tree
                    .set_expanded(&ctx, p, on, hidden, system);
            }
        }
    }
}

fn clicks(ui: &Ui, app: &mut App, row: &Row, resp: &Response) {
    let Some(loc) = row.location() else { return };
    let focus = resp.has_focus();
    let (new_tab, left, right) = ui.input(|i| {
        (
            i.modifiers.command,
            focus && i.key_pressed(egui::Key::ArrowLeft),
            focus && i.key_pressed(egui::Key::ArrowRight),
        )
    });
    if resp.middle_clicked() || (resp.clicked() && new_tab) {
        app.push(Action::NavigateNewTab(loc, false));
    } else if resp.clicked() {
        app.push(go(row, loc));
    }
    if resp.double_clicked()
        && let Some(open) = row.expanded
    {
        set_expanded(app, row, !open);
    }
    if let (true, Kind::Search(s)) = (focus, &row.kind) {
        let key = |k| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k));
        if key(egui::Key::F2) {
            app.push(Action::RenameSavedSearch(s.clone()));
        }
        if key(egui::Key::Delete) {
            app.push(Action::RemoveSavedSearch(s.clone()));
        }
    }
    if let (true, Kind::Tag(tag)) = (focus, &row.kind)
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F2))
    {
        app.push(Action::RenameTag(*tag));
    }
    match row.expanded {
        Some(true) if left => set_expanded(app, row, false),
        Some(false) if right => set_expanded(app, row, true),
        _ => {}
    }
}

/// Computers in the network are not folders; the classic Explorer (or a deeper share) handles them.
fn go(row: &Row, loc: Location) -> Action {
    if let (Kind::NetPlace, Some(p)) = (&row.kind, &row.path) {
        return open_network_place(p);
    }
    Action::Navigate(loc)
}

pub fn open_network_place(path: &Path) -> Action {
    let text = path.to_string_lossy();
    let depth = text
        .trim_start_matches('\\')
        .trim_end_matches('\\')
        .split('\\')
        .count();
    if text.starts_with("\\\\") && depth >= 2 {
        Action::Navigate(Location::Folder(path.to_path_buf()))
    } else {
        Action::OpenInExplorer(text.into_owned())
    }
}

fn drops(app: &mut App, row: &Row, resp: &Response) {
    match &row.kind {
        Kind::Virtual(Location::RecycleBin) => {
            panes::drop_zone(app, resp, Path::new(DROP_ON_BIN), false)
        }
        Kind::Virtual(Location::Home) => {
            panes::drop_zone(app, resp, Path::new(DROP_ON_PINS), false)
        }
        Kind::Pin(_) | Kind::Cloud | Kind::Drive(_) | Kind::Folder => {
            if let Some(p) = row.path.clone() {
                panes::drop_zone(app, resp, &p, true);
            }
        }
        _ => {}
    }
}

/// Give drops on the Recycle Bin and on Home their meaning, and let files held over a tab bring it to the front. Runs after all drop zones, before actions are executed.
pub fn intercept_drops(app: &mut App) {
    let special = |dest: &Path| dest == Path::new(DROP_ON_BIN) || dest == Path::new(DROP_ON_PINS);
    let dragging = app.panes.dragging();
    if !app.actions.iter().any(|a| match a {
        Action::Drop { dest, .. } => special(dest),
        Action::Navigate(_) => dragging,
        _ => false,
    }) {
        return;
    }
    for action in std::mem::take(&mut app.actions) {
        match action {
            Action::Drop { paths, dest, .. } if dest == Path::new(DROP_ON_BIN) => {
                app.push(if app.settings.confirm_recycle {
                    Action::ConfirmDelete {
                        paths,
                        permanent: false,
                    }
                } else {
                    Action::DeleteConfirmed {
                        paths,
                        permanent: false,
                    }
                })
            }
            Action::Drop { paths, dest, .. } if dest == Path::new(DROP_ON_PINS) => {
                app.chrome.pin_when_folder(paths)
            }
            // The drag has opened a folder that another tab shows already (usually the one under the pointer).
            Action::Navigate(loc) if dragging => {
                let shown = app.tabs.iter().position(|t| *t.pane().location() == loc);
                app.push(shown.map_or(Action::Navigate(loc), Action::ActivateTab));
            }
            other => app.push(other),
        }
    }
}

/// Position in the list after moving `from` so that it lands on `to`.
fn move_item<T>(list: &mut Vec<T>, from: usize, to: usize) {
    if from < list.len() && to < list.len() && from != to {
        let item = list.remove(from);
        list.insert(to, item);
    }
}

fn reorder(ui: &Ui, app: &mut App, t: &Theme, i: usize, rect: Rect, resp: &Response) {
    if resp.drag_started_by(egui::PointerButton::Primary) {
        app.chrome.sidebar.dragged_pin = Some(i);
    }
    let Some(from) = app.chrome.sidebar.dragged_pin else {
        return;
    };
    let pointer = ui.input(|input| input.pointer.latest_pos());
    let step = rect.height();
    // The dragged row computes the target from its own position, so it works wherever the pointer is.
    if from == i
        && let Some(p) = pointer
    {
        let rows = ((p.y - rect.center().y) / step).round() as isize;
        let to = (from as isize + rows).clamp(0, app.settings.pinned.len() as isize - 1) as usize;
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        if to != from {
            let shift = (to as f32 - from as f32 + if to > from { 0.5 } else { -0.5 }) * step;
            ui.painter().hline(
                rect.x_range(),
                rect.center().y + shift,
                Stroke::new(2.0, t.accent_text),
            );
        }
        if resp.drag_stopped() {
            app.chrome.sidebar.dragged_pin = None;
            if to != from {
                move_item(&mut app.settings.pinned, from, to);
                app.chrome.save_soon();
            }
        } else if !resp.dragged() {
            app.chrome.sidebar.dragged_pin = None;
        }
    }
}

/// Returns true when the button takes up space.
fn eject_button(ui: &Ui, app: &mut App, t: &Theme, row: &Row, rect: Rect) -> bool {
    let Kind::Drive(i) = row.kind else {
        return false;
    };
    let Some(drive) = app.chrome.places.drives.get(i) else {
        return false;
    };
    if !cfg!(windows) || !matches!(drive.kind, DriveKind::Removable | DriveKind::Optical) {
        return false;
    }
    let root = drive.root.clone();
    let r = Rect::from_center_size(
        pos2(rect.right() - 14.0, rect.center().y),
        egui::Vec2::splat(20.0),
    );
    let resp = ui.interact(
        r,
        Id::unique(("side-eject", root.as_os_str())),
        Sense::click(),
    );
    widgets::paint_round(ui, t, r, &resp, false);
    icons::paint(ui.painter(), r.center(), Icon::Eject, 11.0, t.text_faint);
    widgets::describe(
        &resp,
        Role::Button,
        &trf("Eject {name}", &[("name", &row.label)]),
    );
    if resp.clicked() {
        app.push(Action::Eject(root));
    }
    resp.on_hover_text(tr("Eject"));
    true
}

fn row_menu(app: &mut App, t: &Theme, row: &Row, resp: &Response) {
    let Some(loc) = row.location() else { return };
    widgets::context_menu(resp, |ui| {
        if MenuItem::new(Icon::Folder, tr("Open"))
            .show(ui, t)
            .clicked()
        {
            app.push(go(row, loc.clone()));
        }
        if !matches!(row.kind, Kind::NetPlace)
            && MenuItem::new(Icon::Add, tr("Open in new tab"))
                .show(ui, t)
                .clicked()
        {
            app.push(Action::NavigateNewTab(loc.clone(), true));
        }
        if let Some(open) = row.expanded
            && MenuItem::new(None, if open { tr("Collapse") } else { tr("Expand") })
                .show(ui, t)
                .clicked()
        {
            set_expanded(app, row, !open);
        }
        if let Location::Folder(p) = &loc {
            folder_entries(ui, app, t, p, &row.kind);
        }
        if let Kind::Tag(tag) = row.kind {
            menu_separator(ui, t);
            if MenuItem::new(Icon::Rename, tr("Rename"))
                .shortcut("F2")
                .show(ui, t)
                .clicked()
            {
                app.push(Action::RenameTag(tag));
            }
        }
        if let Kind::Search(s) = &row.kind {
            menu_separator(ui, t);
            if MenuItem::new(Icon::Rename, tr("Rename"))
                .shortcut("F2")
                .show(ui, t)
                .clicked()
            {
                app.push(Action::RenameSavedSearch(s.clone()));
            }
            if MenuItem::new(Icon::Close, tr("Remove"))
                .shortcut("Delete")
                .show(ui, t)
                .clicked()
            {
                app.push(Action::RemoveSavedSearch(s.clone()));
            }
        }
        if loc == Location::RecycleBin {
            menu_separator(ui, t);
            let full = app.chrome.places.bin.0 > 0;
            if MenuItem::new(Icon::Delete, tr("Empty Recycle Bin"))
                .enabled(full)
                .show(ui, t)
                .clicked()
            {
                app.push(Action::ConfirmEmptyRecycleBin);
            }
        }
        if cfg!(windows) && matches!(loc, Location::ThisPc | Location::Network) {
            menu_separator(ui, t);
            if MenuItem::new(Icon::MapDrive, tr("Map network drive"))
                .show(ui, t)
                .clicked()
            {
                app.push(Action::MapNetworkDrive);
            }
        }
    });
}

fn folder_entries(ui: &mut Ui, app: &mut App, t: &Theme, p: &Path, kind: &Kind) {
    let pinned = super::tabs::is_pinned(app, p);
    let (icon, text) = if pinned {
        (Icon::Unpin, tr("Unpin"))
    } else {
        (Icon::Pin, tr("Pin"))
    };
    if MenuItem::new(icon, text).show(ui, t).clicked() {
        app.push(Action::TogglePin(p.to_path_buf()));
    }
    menu_separator(ui, t);
    if MenuItem::new(Icon::Copy, tr("Copy as path"))
        .show(ui, t)
        .clicked()
    {
        ui.ctx().copy_text(format!("\"{}\"", p.display()));
    }
    if MenuItem::new(Icon::Terminal, tr("Open terminal here"))
        .show(ui, t)
        .clicked()
    {
        let dir = p.to_path_buf();
        app.chrome.fire(ui.ctx(), "terminal", move || {
            fx_shell::launch::open_terminal(&dir)
        });
    }
    if matches!(kind, Kind::Drive(_))
        && super::toolbar::ejectable(app, p)
        && MenuItem::new(Icon::Eject, tr("Eject"))
            .show(ui, t)
            .clicked()
    {
        app.push(Action::Eject(p.to_path_buf()));
    }
    if MenuItem::new(Icon::Info, tr("Properties"))
        .show(ui, t)
        .clicked()
    {
        let paths = vec![p.to_path_buf()];
        super::show_properties(app, paths);
    }
}

fn tooltip(app: &App, row: &Row, resp: Response) {
    if app.panes.dragging() || app.chrome.sidebar.dragged_pin.is_some() {
        return;
    }
    let text = match &row.kind {
        Kind::Drive(i) => app
            .chrome
            .places
            .drives
            .get(*i)
            .filter(|d| d.total > 0)
            .map(|d| format!("{}\n{}", d.name, super::start::free_text(d))),
        Kind::Virtual(Location::RecycleBin) => {
            let (n, bytes) = app.chrome.places.bin;
            Some(if n == 0 {
                tr("Empty").into()
            } else {
                trn(
                    n,
                    "{n} item, {size}",
                    "{n} items, {size}",
                    &[("size", &fx_core::format::size(bytes))],
                )
            })
        }
        Kind::Search(s) => {
            let place = match &s.root {
                Some(root) => root.display().to_string(),
                None => tr("All drives").into(),
            };
            Some(format!("{}\n{place}", s.query))
        }
        _ => row.path.as_deref().map(|p| p.display().to_string()),
    };
    if let Some(text) = text {
        resp.on_hover_text(text);
    }
}

/// Re-read all open branches of the tree.
pub fn reload(app: &mut App) {
    let roots: Vec<PathBuf> = app
        .chrome
        .places
        .drives
        .iter()
        .map(|d| d.root.clone())
        .collect();
    let (hidden, system) = (app.settings.show_hidden, app.settings.show_system);
    let ctx = app.ctx.clone();
    app.chrome.sidebar.tree.reload(&ctx, &roots, hidden, system);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_items() {
        let mut v = vec!['a', 'b', 'c', 'd'];
        move_item(&mut v, 0, 2);
        assert_eq!(v, ['b', 'c', 'a', 'd']);
        move_item(&mut v, 3, 0);
        assert_eq!(v, ['d', 'b', 'c', 'a']);
        move_item(&mut v, 9, 0);
        assert_eq!(v, ['d', 'b', 'c', 'a']);
    }

    #[test]
    fn network_places() {
        assert!(matches!(
            open_network_place(Path::new("\\\\pc")),
            Action::OpenInExplorer(_)
        ));
        assert!(matches!(
            open_network_place(Path::new("\\\\pc\\share")),
            Action::Navigate(_)
        ));
    }

    #[test]
    fn labels() {
        assert_eq!(folder_label(Path::new("C:/a/b")), "b");
        assert_eq!(folder_label(Path::new("C:\\")), "C:\\");
    }
}
