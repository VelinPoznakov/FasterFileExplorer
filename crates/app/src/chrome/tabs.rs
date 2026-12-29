//! Tab strip and everything that opens, closes and moves tabs.
use super::fonts::medium;
use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets::{self, IconButton, MenuItem, menu_separator};
use crate::pictures::Pic;
use crate::state::{App, Tab, special_key};
use crate::{Action, panes};
use eframe::egui::{
    self, Id, Rect, Sense, Stroke, Ui, ViewportCommand, accesskit::Role, pos2, vec2,
};
use fx_core::Location;
use fx_core::history::History;
use fx_core::i18n::{tr, trf};
use fx_core::settings::StartWith;
use std::time::Duration;

const MAX_CLOSED: usize = 25;
const MIN_WIDTH: f32 = 120.0;
const MAX_WIDTH: f32 = 190.0;
const GAP: f32 = 6.0;
/// Files dragged over a tab for this long bring it to the front.
const DRAG_SWITCH: Duration = Duration::from_millis(500);

struct ClosedTab {
    histories: Vec<History>,
    active: usize,
    index: usize,
}

#[derive(Default)]
pub struct TabStrip {
    closed: Vec<ClosedTab>,
    /// Tab the strip was last scrolled to.
    shown: Option<u64>,
    /// Tab under a file drag and since when (egui time).
    drag_over: Option<(u64, f64)>,
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let height = if app.settings.compact { 36.0 } else { 42.0 };
    let frame = egui::Frame::new().fill(t.bg).inner_margin(egui::Margin {
        left: 12,
        right: 12,
        top: 6,
        bottom: 0,
    });
    egui::Panel::top("chrome-tabs")
        .exact_size(height)
        .resizable(false)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            let bar = ui.max_rect();
            let empty = ui.interact(bar, Id::unique("tab-strip-empty"), Sense::click());
            if empty.double_clicked() {
                app.push(Action::NewTab);
            }
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = GAP;
                super::sidebar::toggle_button(ui, app, &t);
                let count = app.tabs.len() as f32;
                let gaps = (count - 1.0) * GAP;
                let room = (ui.available_width() - 30.0 - GAP).max(40.0);
                let width = ((room - gaps) / count).clamp(MIN_WIDTH, MAX_WIDTH);
                let total = width * count + gaps;
                let mut style = (**ui.style()).clone();
                style.always_scroll_the_only_direction = true;
                ui.set_style(style);
                egui::ScrollArea::horizontal()
                    .id_salt("tab-scroll")
                    .max_width(room.min(total))
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            for i in 0..app.tabs.len() {
                                tab(ui, app, &t, i, width);
                            }
                        });
                    });
                let add = IconButton::new(Icon::Add, tr("New tab"))
                    .shortcut("Ctrl+T")
                    .size(30.0)
                    .show(ui, &t);
                if add.clicked() {
                    app.push(Action::NewTab);
                }
            });
        });
}

/// Picture of a location; a search has none.
pub fn location_pic(app: &App, loc: &Location) -> Option<Pic> {
    Some(match loc {
        Location::Home => Pic::Home,
        Location::ThisPc => Pic::Computer,
        Location::RecycleBin if app.chrome.places.bin.0 > 0 => Pic::RecycleFull,
        Location::RecycleBin => Pic::RecycleEmpty,
        Location::Network => Pic::Network,
        Location::Folder(p) => folder_pic(app, p),
        Location::Archive { .. } => Pic::Archive,
        Location::Search { .. } => return None,
    })
}

pub fn folder_pic(app: &App, path: &std::path::Path) -> Pic {
    let special = app.images.specials.get(&special_key(path));
    special.copied().unwrap_or(Pic::Folder)
}

pub fn location_glyph(loc: &Location) -> Icon {
    match loc {
        Location::Home => Icon::Home,
        Location::ThisPc => Icon::ThisPc,
        Location::RecycleBin => Icon::Delete,
        Location::Network => Icon::Network,
        Location::Folder(_) => Icon::Folder,
        Location::Archive { .. } => Icon::Zip,
        Location::Search { .. } => Icon::Search,
    }
}

pub fn paint_location(ui: &Ui, app: &mut App, loc: &Location, rect: Rect) {
    match location_pic(app, loc) {
        Some(pic) => widgets::picture(ui, &mut app.images, rect, pic),
        None => {
            let color = app.chrome.theme.accent_text;
            let glyph = location_glyph(loc);
            icons::paint(
                ui.painter(),
                rect.center(),
                glyph,
                rect.height() * 0.9,
                color,
            );
        }
    }
}

fn tab(ui: &mut Ui, app: &mut App, t: &Theme, i: usize, width: f32) {
    let id = app.tabs[i].id;
    let active = i == app.active_tab;
    let loc = app.tabs[i].pane().location().clone();
    let title = if app.tabs[i].panes.len() > 1 {
        app.tabs[i]
            .panes
            .iter()
            .map(|p| p.location().title())
            .collect::<Vec<_>>()
            .join(" | ")
    } else {
        loc.title()
    };
    let (rect, _) = ui.allocate_exact_size(vec2(width, ui.available_height()), Sense::hover());
    let resp = ui.interact(rect, Id::unique(("tab", id)), Sense::click_and_drag());
    let rect = Rect::from_center_size(rect.center(), vec2(rect.width(), rect.height().min(30.0)));
    let close_rect = Rect::from_center_size(
        pos2(rect.right() - 16.0, rect.center().y),
        egui::Vec2::splat(20.0),
    );

    let closable = active || resp.contains_pointer();

    if ui.is_rect_visible(rect) {
        let hover = widgets::fade(ui, resp.id, resp.contains_pointer() && !active);
        ui.painter()
            .rect_filled(rect, t.radius(), t.tint().gamma_multiply(hover));
        let on = widgets::fade(ui, resp.id.with("on"), active);
        let fill = if t.dark { t.raised } else { t.field };
        ui.painter()
            .rect_filled(rect, t.radius(), fill.gamma_multiply(on));
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect,
                t.radius(),
                Stroke::new(1.5, t.accent_text),
                egui::StrokeKind::Inside,
            );
        }
        let icon = Rect::from_center_size(
            pos2(rect.left() + 21.0, rect.center().y),
            egui::Vec2::splat(16.0),
        );
        paint_location(ui, app, &loc, icon);
        let (font, color) = if active {
            (medium(widgets::body(ui).size), t.text)
        } else {
            (widgets::body(ui), t.text_dim)
        };
        let left = icon.right() + 8.0;
        let end = if closable {
            close_rect.left() - 4.0
        } else {
            rect.right() - 10.0
        };
        let room = end - left;
        widgets::line(ui, pos2(left, rect.center().y), &title, font, color, room);
    }
    widgets::describe_selected(
        &resp,
        Role::Tab,
        active,
        &trf("Tab {title}", &[("title", &title)]),
    );

    if closable {
        let close = ui.interact(close_rect, Id::unique(("tab-close", id)), Sense::click());
        if close.hovered() {
            ui.painter()
                .rect_filled(close_rect, widgets::PILL, t.tint());
        }
        icons::paint(
            ui.painter(),
            close_rect.center(),
            Icon::Close,
            9.0,
            if close.hovered() { t.text } else { t.text_dim },
        );
        widgets::describe(
            &close,
            Role::Button,
            &trf("Close tab {title}", &[("title", &title)]),
        );
        if close.clicked() {
            app.push(Action::CloseTab(i));
        }
        close.on_hover_text(tr("Close tab (Ctrl+W)"));
    }

    if active && app.chrome.tabs.shown != Some(id) {
        resp.scroll_to_me(None);
        app.chrome.tabs.shown = Some(id);
    }
    if resp.clicked() || resp.drag_started_by(egui::PointerButton::Primary) {
        app.push(Action::ActivateTab(i));
    }
    if resp.middle_clicked() {
        app.push(Action::CloseTab(i));
    }
    if resp.dragged_by(egui::PointerButton::Primary)
        && let Some(p) = resp.interact_pointer_pos()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        // Swap as soon as the pointer is inside a neighbour's place; the id moves along with the tab.
        if p.x < rect.left() && i > 0 {
            app.push(Action::MoveTab { from: i, to: i - 1 });
        } else if p.x > rect.right() + GAP && i + 1 < app.tabs.len() {
            app.push(Action::MoveTab { from: i, to: i + 1 });
        }
    }

    if let Location::Folder(dir) = &loc {
        panes::drop_zone(app, &resp, dir, true);
    }
    switch_while_dragging(ui, app, i, rect);
    tab_menu(app, t, &resp, i, &loc);
    if !resp.dragged() && !app.panes.dragging() {
        resp.on_hover_text(loc.address());
    }
}

fn switch_while_dragging(ui: &Ui, app: &mut App, i: usize, rect: Rect) {
    let id = app.tabs[i].id;
    let over = app.panes.dragging() && ui.rect_contains_pointer(rect);
    let now = ui.input(|input| input.time);
    match app.chrome.tabs.drag_over {
        Some((tab, since)) if tab == id => {
            if !over {
                app.chrome.tabs.drag_over = None;
            } else if now - since >= DRAG_SWITCH.as_secs_f64() {
                if i != app.active_tab {
                    app.push(Action::ActivateTab(i));
                }
            } else {
                ui.ctx().request_repaint_after(DRAG_SWITCH);
            }
        }
        _ if over => {
            app.chrome.tabs.drag_over = Some((id, now));
            ui.ctx().request_repaint_after(DRAG_SWITCH);
        }
        _ => {}
    }
}

fn tab_menu(app: &mut App, t: &Theme, resp: &egui::Response, i: usize, loc: &Location) {
    widgets::context_menu(resp, |ui| {
        if MenuItem::new(Icon::Add, tr("New tab"))
            .shortcut("Ctrl+T")
            .show(ui, t)
            .clicked()
        {
            app.push(Action::NewTab);
        }
        if MenuItem::new(Icon::Copy, tr("Duplicate tab"))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::DuplicateTab(i));
        }
        if let Location::Folder(dir) = loc {
            let pinned = is_pinned(app, dir);
            let (icon, text) = if pinned {
                (Icon::Unpin, tr("Unpin folder"))
            } else {
                (Icon::Pin, tr("Pin folder"))
            };
            if MenuItem::new(icon, text).show(ui, t).clicked() {
                app.push(Action::TogglePin(dir.clone()));
            }
        }
        menu_separator(ui, t);
        if MenuItem::new(Icon::Close, tr("Close tab"))
            .shortcut("Ctrl+W")
            .show(ui, t)
            .clicked()
        {
            app.push(Action::CloseTab(i));
        }
        let several = app.tabs.len() > 1;
        if MenuItem::new(None, tr("Close other tabs"))
            .enabled(several)
            .show(ui, t)
            .clicked()
        {
            app.push(Action::CloseOtherTabs(i));
        }
        if MenuItem::new(None, tr("Close tabs to the right"))
            .enabled(i + 1 < app.tabs.len())
            .show(ui, t)
            .clicked()
        {
            for n in (i + 1..app.tabs.len()).rev() {
                app.push(Action::CloseTab(n));
            }
        }
        menu_separator(ui, t);
        let can = !app.chrome.tabs.closed.is_empty();
        if MenuItem::new(Icon::Undo, tr("Reopen closed tab"))
            .shortcut("Ctrl+Shift+T")
            .enabled(can)
            .show(ui, t)
            .clicked()
        {
            app.push(Action::ReopenClosedTab);
        }
    });
}

pub fn is_pinned(app: &App, dir: &std::path::Path) -> bool {
    app.settings
        .pinned
        .iter()
        .any(|p| fx_core::location::same_path(p, dir))
}

fn start_location(app: &App) -> Location {
    match app.settings.start_with {
        StartWith::ThisPc => Location::ThisPc,
        StartWith::Home | StartWith::LastSession => Location::Home,
    }
}

fn insert(app: &mut App, at: usize, tab: Tab) {
    let at = at.min(app.tabs.len());
    app.tabs.insert(at, tab);
    app.active_tab = at;
}

pub fn new_tab(app: &mut App) {
    let loc = start_location(app);
    let tab = app.make_tab(loc);
    insert(app, app.tabs.len(), tab);
}

/// Build a tab that shows the current place of every history and keeps the histories.
fn tab_from(app: &mut App, histories: Vec<History>, active: usize) -> Option<Tab> {
    let mut made = Vec::with_capacity(histories.len());
    for h in histories {
        let mut pane = app.make_pane(h.current().clone());
        pane.history = h;
        made.push(pane);
    }
    if made.is_empty() {
        return None;
    }
    let active = active.min(made.len() - 1);
    Some(Tab {
        id: app.new_id(),
        panes: made,
        active,
    })
}

pub fn duplicate(app: &mut App, i: usize) {
    let Some(tab) = app.tabs.get(i) else { return };
    let histories = tab.panes.iter().map(|p| p.history.clone()).collect();
    let active = tab.active;
    if let Some(tab) = tab_from(app, histories, active) {
        insert(app, i + 1, tab);
    }
}

pub fn close(ctx: &egui::Context, app: &mut App, i: usize) {
    if i >= app.tabs.len() {
        return;
    }
    if app.tabs.len() == 1 {
        ctx.send_viewport_cmd(ViewportCommand::Close);
        return;
    }
    let tab = app.tabs.remove(i);
    let closed = &mut app.chrome.tabs.closed;
    closed.push(ClosedTab {
        histories: tab.panes.into_iter().map(|p| p.history).collect(),
        active: tab.active,
        index: i,
    });
    if closed.len() > MAX_CLOSED {
        closed.remove(0);
    }
    if app.active_tab > i || app.active_tab >= app.tabs.len() {
        app.active_tab = app.active_tab.saturating_sub(1);
    }
}

pub fn close_others(ctx: &egui::Context, app: &mut App, keep: usize) {
    if keep >= app.tabs.len() {
        return;
    }
    let id = app.tabs[keep].id;
    for i in (0..app.tabs.len()).rev() {
        if app.tabs[i].id != id {
            close(ctx, app, i);
        }
    }
    app.active_tab = 0;
}

pub fn reopen(app: &mut App) {
    let Some(c) = app.chrome.tabs.closed.pop() else {
        return;
    };
    if let Some(tab) = tab_from(app, c.histories, c.active) {
        insert(app, c.index, tab);
    }
}

pub fn activate(app: &mut App, i: usize) {
    if i < app.tabs.len() {
        app.active_tab = i;
    }
}

pub fn cycle(app: &mut App, forward: bool) {
    let n = app.tabs.len();
    app.active_tab = (app.active_tab + if forward { 1 } else { n - 1 }) % n;
}

pub fn move_tab(app: &mut App, from: usize, to: usize) {
    if from >= app.tabs.len() || to >= app.tabs.len() || from == to {
        return;
    }
    let active = app.tab().id;
    let tab = app.tabs.remove(from);
    app.tabs.insert(to, tab);
    app.active_tab = app.tabs.iter().position(|t| t.id == active).unwrap_or(0);
}
