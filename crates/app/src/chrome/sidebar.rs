//! Navigation pane: home, pinned folders, cloud folders, drives as a folder tree, network and Recycle Bin.
use super::icons::{self, Icon};
use super::places::used_share;
use super::theme::Theme;
use super::tree::{Line, Tree};
use super::widgets::{self, MenuItem, menu_separator};
use crate::state::App;
use crate::{Action, panes};
use eframe::egui::{
    self, Id, Popup, Rect, Response, Sense, Stroke, Ui, accesskit::Role, pos2, vec2,
};
use fx_core::Location;
use fx_core::location::same_path;
use fx_shell::images::ImageKey;
use fx_shell::places::DriveKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Drop destinations that are not folders (the last component is what the drag hint shows). `intercept_drops` turns them into the right action before anything runs.
const DROP_ON_BIN: &str = "shell:bin\\Recycle Bin";
const DROP_ON_PINS: &str = "shell:pins\\Pinned folders";

pub struct Sidebar {
    tree: Tree,
    this_pc_open: bool,
    network_open: bool,
    /// Pinned item being moved.
    dragged_pin: Option<usize>,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            tree: Tree::default(),
            this_pc_open: true,
            network_open: false,
            dragged_pin: None,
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
    Cloud,
    Drive(usize),
    Folder,
    NetPlace,
    Note,
    Gap,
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
    let gap = || Row::new(Kind::Gap, 0, "", None);
    // Dropping folders on Home pins them, as in Explorer.
    let home = if app.panes.dragging() {
        "Home (drop to pin)"
    } else {
        "Home"
    };
    let mut v = vec![Row::new(Kind::Virtual(Location::Home), 0, home, None)];
    for (i, p) in app.settings.pinned.iter().enumerate() {
        // Localised names for the known folders, plain names for everything else.
        let known = places.folders.known.iter().find(|k| same_path(&k.path, p));
        let label = known.map_or_else(|| folder_label(p), |k| k.name.clone());
        v.push(Row::new(Kind::Pin(i), 0, label, Some(p.as_path().into())));
    }
    if !places.settled() {
        return v;
    }
    v.push(gap());
    for c in &places.folders.cloud {
        v.push(Row::new(
            Kind::Cloud,
            0,
            c.name.as_str(),
            Some(c.path.as_path().into()),
        ));
    }
    // Above the parts that grow and shrink.
    v.push(Row::new(
        Kind::Virtual(Location::RecycleBin),
        0,
        "Recycle Bin",
        None,
    ));
    v.push(gap());
    let mut pc = Row::new(Kind::Virtual(Location::ThisPc), 0, "This PC", None);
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
    let mut net = Row::new(Kind::Virtual(Location::Network), 0, "Network", None);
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
                v.push(Row::new(Kind::Note, 1, "Nothing found", None))
            }
            _ => v.push(Row::new(Kind::Note, 1, "Searching...", None)),
        }
    }
    v
}

pub fn show(ui: &mut Ui, app: &mut App) {
    if !app.settings.sidebar_visible {
        return;
    }
    let t = app.chrome.theme;
    let window = ui.available_width();
    // Too narrow for a useful file list next to it.
    if window < 420.0 {
        return;
    }
    let frame = egui::Frame::new()
        .fill(t.surface)
        .inner_margin(egui::Margin {
            left: 4,
            right: 0,
            top: 6,
            bottom: 4,
        });
    egui::Panel::left("chrome-sidebar")
        .resizable(true)
        .default_size(228.0)
        .size_range(140.0..=(window * 0.5).clamp(150.0, 520.0))
        .frame(frame)
        .show(ui, |ui| {
            let rows = rows(app);
            let here = app.pane().location().clone();
            ui.spacing_mut().item_spacing = vec2(0.0, 1.0);
            let height = t.row_height + 2.0;
            let gap = 9.0;
            egui::ScrollArea::vertical()
                .id_salt("sidebar-scroll")
                .auto_shrink([false, false])
                .show_viewport(ui, |ui, view| {
                    let origin = ui.max_rect().min;
                    let width = ui.available_width() - 4.0;
                    let mut y = 0.0;
                    for row in &rows {
                        let h = if matches!(row.kind, Kind::Gap) {
                            gap
                        } else {
                            height
                        };
                        // Pinned rows are always built: a drag must survive scrolling.
                        let visible = y + h >= view.top() && y <= view.bottom();
                        if visible || matches!(row.kind, Kind::Pin(_)) {
                            let rect =
                                Rect::from_min_size(origin + vec2(0.0, y), vec2(width, h - 1.0));
                            show_row(ui, app, &t, row, rect, &here);
                        }
                        y += h;
                    }
                    ui.allocate_rect(Rect::from_min_size(origin, vec2(width, y)), Sense::hover());
                });
        });
}

fn is_current(row: &Row, here: &Location) -> bool {
    match (&row.kind, here) {
        (Kind::Virtual(l), h) => l == h,
        (_, Location::Folder(h)) => row.path.as_deref().is_some_and(|p| same_path(p, h)),
        _ => false,
    }
}

fn show_row(ui: &mut Ui, app: &mut App, t: &Theme, row: &Row, rect: Rect, here: &Location) {
    let indent = 14.0 * row.depth.min(12) as f32;
    let y = rect.center().y;
    match row.kind {
        Kind::Gap => {
            ui.painter().hline(
                rect.shrink2(vec2(8.0, 0.0)).x_range(),
                y,
                Stroke::new(1.0, t.border),
            );
            return;
        }
        Kind::Note => {
            widgets::line(
                ui,
                pos2(rect.left() + indent + 26.0, y),
                &row.label,
                widgets::small(ui),
                t.text_dim,
                rect.width() - indent - 30.0,
            );
            return;
        }
        _ => {}
    }
    let id = match (&row.kind, &row.path) {
        (Kind::Pin(_), Some(p)) => Id::unique(("side-pin", p.as_os_str())),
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
        widgets::paint_state(ui, t, rect, &resp, false);
        if current {
            ui.painter().rect_filled(
                rect,
                t.radius(),
                if t.dark { t.hover_strong() } else { t.hover },
            );
            let bar =
                Rect::from_center_size(pos2(rect.left() + 1.5, y), vec2(3.0, rect.height() * 0.55));
            ui.painter().rect_filled(bar, 1.5, t.accent);
        }
        let icon = Rect::from_center_size(
            pos2(rect.left() + indent + 30.0, y),
            egui::Vec2::splat(16.0),
        );
        row_icon(ui, app, t, row, icon);
        let mut right = rect.right() - 6.0;
        if eject_button(ui, app, t, row, rect) {
            right -= 24.0;
        }
        let left = icon.right() + 8.0;
        let usage = match row.kind {
            Kind::Drive(i) => app.chrome.places.drives.get(i).and_then(used_share),
            _ => None,
        };
        let text_y = if usage.is_some() { y - 3.0 } else { y };
        widgets::line(
            ui,
            pos2(left, text_y),
            &row.label,
            widgets::body(ui),
            t.text,
            right - left,
        );
        if let Some(used) = usage {
            let bar = Rect::from_min_size(
                pos2(left, rect.bottom() - 5.0),
                vec2((right - left).min(110.0), 3.0),
            );
            widgets::usage_bar(ui, t, bar, used);
        }
    }
    widgets::describe_selected(&resp, Role::TreeItem, current, &row.label);
    chevron(ui, app, t, row, rect, indent);
    clicks(ui, app, row, &resp);
    drops(app, row, &resp);
    if let Kind::Pin(i) = row.kind {
        reorder(ui, app, t, i, rect, &resp);
    }
    row_menu(app, t, row, &resp);
    tooltip(app, row, resp);
}

fn row_icon(ui: &Ui, app: &mut App, t: &Theme, row: &Row, rect: Rect) {
    let px = widgets::px(ui, rect.height());
    let (key, glyph) = match &row.kind {
        Kind::Virtual(Location::RecycleBin) => (
            Some(ImageKey::RecycleBin {
                px,
                full: app.chrome.places.bin.0 > 0,
            }),
            Icon::Delete,
        ),
        Kind::Virtual(l) => return super::tabs::paint_location(ui, app, l, rect),
        Kind::Cloud => (
            row.path.as_deref().map(|p| ImageKey::Item {
                path: p.to_path_buf(),
                px,
            }),
            Icon::Cloud,
        ),
        Kind::Drive(_) => (
            row.path.as_deref().map(|p| ImageKey::Item {
                path: p.to_path_buf(),
                px,
            }),
            Icon::Drive,
        ),
        // Asking a server for its icon could take very long.
        Kind::NetPlace => (None, Icon::ThisPc),
        _ => (
            row.path
                .as_deref()
                .map(|p| super::tabs::folder_image(app, p, px)),
            Icon::Folder,
        ),
    };
    // Another stick may get the same letter.
    let removable = row
        .path
        .as_deref()
        .is_some_and(|p| super::toolbar::ejectable(app, p));
    match key {
        Some(key) if removable => widgets::image(ui, &mut app.images, rect, &key, glyph, t.accent),
        Some(key) => widgets::lasting_image(ui, app, rect, &key, glyph, t.accent),
        None => icons::paint(ui.painter(), rect.center(), glyph, 15.0, t.text_dim),
    }
}

fn chevron(ui: &mut Ui, app: &mut App, t: &Theme, row: &Row, rect: Rect, indent: f32) {
    let Some(open) = row.expanded else { return };
    let r = Rect::from_center_size(
        pos2(rect.left() + indent + 12.0, rect.center().y),
        vec2(18.0, rect.height()),
    );
    let resp = ui.interact(
        r,
        Id::unique(("side-chevron", &row.label, row.path.as_deref())),
        Sense::click(),
    );
    let color = if resp.hovered() { t.text } else { t.text_dim };
    icons::paint(
        ui.painter(),
        r.center(),
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        8.0,
        color,
    );
    let verb = if open { "Collapse" } else { "Expand" };
    widgets::describe(&resp, Role::Button, &format!("{verb} {}", row.label));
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
    let step = rect.height() + 1.0;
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
                Stroke::new(2.0, t.accent),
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
    if !matches!(drive.kind, DriveKind::Removable | DriveKind::Optical) {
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
    widgets::paint_state(ui, t, r, &resp, false);
    icons::paint(ui.painter(), r.center(), Icon::Eject, 11.0, t.text_dim);
    widgets::describe(&resp, Role::Button, &format!("Eject {}", row.label));
    if resp.clicked() {
        app.push(Action::Eject(root));
    }
    resp.on_hover_text("Eject");
    true
}

fn row_menu(app: &mut App, t: &Theme, row: &Row, resp: &Response) {
    let Some(loc) = row.location() else { return };
    Popup::context_menu(resp).show(|ui| {
        if MenuItem::new(Icon::Folder, "Open").show(ui, t).clicked() {
            app.push(go(row, loc.clone()));
        }
        if !matches!(row.kind, Kind::NetPlace)
            && MenuItem::new(Icon::Add, "Open in new tab")
                .show(ui, t)
                .clicked()
        {
            app.push(Action::NavigateNewTab(loc.clone(), true));
        }
        if let Some(open) = row.expanded
            && MenuItem::new(None, if open { "Collapse" } else { "Expand" })
                .show(ui, t)
                .clicked()
        {
            set_expanded(app, row, !open);
        }
        if let Location::Folder(p) = &loc {
            folder_entries(ui, app, t, p, &row.kind);
        }
        if loc == Location::RecycleBin {
            menu_separator(ui, t);
            let full = app.chrome.places.bin.0 > 0;
            if MenuItem::new(Icon::Delete, "Empty Recycle Bin")
                .enabled(full)
                .show(ui, t)
                .clicked()
            {
                app.push(Action::ConfirmEmptyRecycleBin);
            }
        }
        if matches!(loc, Location::ThisPc | Location::Network) {
            menu_separator(ui, t);
            if MenuItem::new(Icon::MapDrive, "Map network drive")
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
        (Icon::Unpin, "Unpin")
    } else {
        (Icon::Pin, "Pin")
    };
    if MenuItem::new(icon, text).show(ui, t).clicked() {
        app.push(Action::TogglePin(p.to_path_buf()));
    }
    menu_separator(ui, t);
    if MenuItem::new(Icon::Copy, "Copy as path")
        .show(ui, t)
        .clicked()
    {
        ui.ctx().copy_text(format!("\"{}\"", p.display()));
    }
    if MenuItem::new(Icon::Terminal, "Open terminal here")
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
        && MenuItem::new(Icon::Eject, "Eject").show(ui, t).clicked()
    {
        app.push(Action::Eject(p.to_path_buf()));
    }
    if MenuItem::new(Icon::Info, "Properties")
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
            .map(|d| {
                format!(
                    "{}\n{} free of {}",
                    d.name,
                    fx_core::format::size(d.free),
                    fx_core::format::size(d.total)
                )
            }),
        Kind::Virtual(Location::RecycleBin) => {
            let (n, bytes) = app.chrome.places.bin;
            Some(if n == 0 {
                "Empty".into()
            } else {
                format!(
                    "{} items, {}",
                    fx_core::format::count(n),
                    fx_core::format::size(bytes)
                )
            })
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
        assert_eq!(folder_label(Path::new("C:\\a\\b")), "b");
        assert_eq!(folder_label(Path::new("C:\\")), "C:\\");
    }
}
