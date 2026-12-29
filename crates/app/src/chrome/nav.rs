//! Navigation row: back / forward / up / refresh, breadcrumbs or address edit, search box.
use super::address;
use super::fonts::medium;
use super::icons::{self, Icon};
use super::search;
use super::theme::Theme;
use super::widgets::{self, IconButton, MenuItem};
use super::worker::{Job, take};
use crate::state::{App, LoadState};
use crate::{Action, panes};
use eframe::egui::{
    self, Id, Popup, Rect, Response, Sense, SetOpenCommand, Stroke, StrokeKind, Ui,
    accesskit::Role, pos2, vec2,
};
use fx_core::Location;
use fx_core::i18n::{tr, trf};
use fx_core::location::Crumb;
use std::path::PathBuf;

/// Sub-folders offered by the chevron behind a breadcrumb.
#[derive(Default)]
pub struct ChildMenu {
    of: Option<Location>,
    items: Option<Result<Vec<Crumb>, String>>,
    job: Option<Job<Result<Vec<Crumb>, String>>>,
}

pub fn show(ui: &mut Ui, app: &mut App) {
    let t = app.chrome.theme;
    let compact = app.settings.compact;
    let (height, size) = if compact { (42.0, 32.0) } else { (52.0, 36.0) };
    let frame = egui::Frame::new()
        .fill(t.bg)
        .inner_margin(egui::Margin::symmetric(14, 0));
    egui::Panel::top("chrome-nav")
        .exact_size(height)
        .resizable(false)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (back, forward, up) = {
                    let h = &app.pane().history;
                    (
                        h.can_back(),
                        h.can_forward(),
                        app.pane().location().parent().is_some(),
                    )
                };
                let round = size - 2.0;
                let resp = IconButton::new(Icon::ChevronLeft, tr("Back"))
                    .shortcut("Alt+Left")
                    .enabled(back)
                    .size(round)
                    .show(ui, &t);
                let menu = history_menu(ui, app, &t, &resp, true);
                if resp.clicked() && !menu {
                    app.push(Action::Back);
                }
                let resp = IconButton::new(Icon::ChevronRight, tr("Forward"))
                    .shortcut("Alt+Right")
                    .enabled(forward)
                    .size(round)
                    .show(ui, &t);
                let menu = history_menu(ui, app, &t, &resp, false);
                if resp.clicked() && !menu {
                    app.push(Action::Forward);
                }
                if IconButton::new(Icon::Up, tr("Up"))
                    .shortcut("Alt+Up")
                    .enabled(up)
                    .size(round)
                    .show(ui, &t)
                    .clicked()
                {
                    app.push(Action::Up);
                }
                ui.add_space(4.0);
                let room = ui.available_width();
                let search_w = (room * 0.32).clamp(96.0, 240.0);
                let address_w = (room - search_w - 10.0).max(60.0);
                let (rect, _) = ui.allocate_exact_size(vec2(address_w, size), Sense::hover());
                if app.chrome.address.is_editing() {
                    address::show(ui, app, rect);
                } else {
                    crumbs(ui, app, &t, rect);
                }
                ui.add_space(2.0);
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width().max(60.0), size),
                    Sense::hover(),
                );
                search::show(ui, app, rect);
            });
        });
}

/// Round field; the ring shows where the keyboard goes.
pub fn paint_field(ui: &Ui, t: &Theme, rect: Rect, focused: bool) {
    let radius = widgets::PILL;
    ui.painter().rect_filled(rect, radius, t.field);
    if focused {
        let ring = Stroke::new(1.5, t.accent_text);
        ui.painter()
            .rect_stroke(rect, radius, ring, StrokeKind::Inside);
    }
}

/// Right click or a long press on back/forward lists where it would lead. Returns whether the list is open: letting go of the
/// button after a long press must not go there as well.
fn history_menu(ui: &Ui, app: &mut App, t: &Theme, resp: &Response, back: bool) -> bool {
    let held = resp.is_pointer_button_down_on()
        && ui.input(|i| {
            i.pointer
                .press_start_time()
                .is_some_and(|t| i.time - t > 0.45)
                && i.pointer.primary_down()
        });
    if resp.is_pointer_button_down_on() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(100));
    }
    let open = (resp.secondary_clicked() || held).then_some(SetOpenCommand::Bool(true));
    let shown = Popup::menu(resp).open_memory(open).show(|ui| {
        let h = &app.pane().history;
        // Nearest first.
        let items: Vec<&Location> = if back {
            h.back_items().iter().rev().take(15).collect()
        } else {
            h.forward_items().iter().take(15).collect()
        };
        let named = |loc: &Location| (loc.clone(), app.chrome.places.name_of(loc));
        let items: Vec<(Location, String)> = items.into_iter().map(named).collect();
        widgets::menu_body(ui, |ui| {
            for (n, (loc, name)) in items.iter().enumerate() {
                let steps = n as isize + 1;
                if MenuItem::new(super::tabs::location_glyph(loc), name)
                    .show(ui, t)
                    .on_hover_text(loc.address())
                    .clicked()
                {
                    app.push(Action::HistoryJump(if back { -steps } else { steps }));
                }
            }
        })
    });
    shown.is_some()
}

/// How many leading crumbs must be hidden so that the rest fits; the last one always stays.
fn hidden_crumbs(widths: &[f32], room: f32) -> usize {
    let mut total: f32 = widths.iter().sum();
    let mut hidden = 0;
    while total > room && hidden + 1 < widths.len() {
        total -= widths[hidden];
        hidden += 1;
    }
    hidden
}

const CHEVRON: f32 = 18.0;

fn crumbs(ui: &mut Ui, app: &mut App, t: &Theme, rect: Rect) {
    let field = ui.interact(rect, Id::unique("address-field"), Sense::click());
    paint_field(ui, t, rect, field.has_focus());
    widgets::describe(&field, Role::Button, tr("Address, click to edit"));
    if field.clicked() {
        app.push(Action::FocusAddress);
    }
    let loc = app.pane().location().clone();
    address_menu(app, t, &field, &loc);

    // At the end of the field, like in a browser.
    let r = Rect::from_center_size(
        pos2(rect.right() - 19.0, rect.center().y),
        egui::Vec2::splat(rect.height() - 8.0),
    );
    let refresh = ui.interact(r, Id::unique("refresh"), Sense::click());
    widgets::paint_round(ui, t, r, &refresh, false);
    icons::paint(ui.painter(), r.center(), Icon::Refresh, 12.0, t.text_dim);
    widgets::describe(&refresh, Role::Button, tr("Refresh"));
    if refresh.clicked() {
        app.push(Action::Refresh);
    }
    widgets::tooltip(refresh, tr("Refresh"), "F5");
    let end = r.left();

    let icon = Rect::from_center_size(
        pos2(rect.left() + 21.0, rect.center().y),
        egui::Vec2::splat(16.0),
    );
    super::tabs::paint_location(ui, app, &loc, icon);
    let mut crumbs = loc.crumbs();
    for c in &mut crumbs {
        c.label = app.chrome.places.name_of(&c.location);
    }
    let body = widgets::body(ui);
    let font = |last: bool| if last { medium(13.5) } else { body.clone() };
    let last = crumbs.len().saturating_sub(1);
    let cap = 260.0_f32.min(rect.width() * 0.8);
    let labels: Vec<f32> = crumbs
        .iter()
        .enumerate()
        .map(|(n, c)| widgets::text_width(ui, &c.label, font(n == last)).min(cap) + 12.0)
        .collect();
    let leaf = |n: usize| {
        if n + 1 == crumbs.len() && !has_children(&crumbs[n].location) {
            0.0
        } else {
            CHEVRON
        }
    };
    let widths: Vec<f32> = labels
        .iter()
        .enumerate()
        .map(|(n, w)| w + leaf(n))
        .collect();
    // Always leave a strip that can be clicked to edit the address.
    let left = icon.right() + 6.0;
    let hidden = hidden_crumbs(&widths, end - left - 24.0 - 28.0);
    let mut x = left;
    let row = rect.shrink2(vec2(0.0, 5.0));
    if hidden > 0 {
        let r = Rect::from_min_size(pos2(x, row.top()), vec2(26.0, row.height()));
        let resp = ui.interact(r, Id::unique("crumb-hidden"), Sense::click());
        widgets::paint_state(ui, t, r, &resp, false);
        icons::paint(ui.painter(), r.center(), Icon::More, 12.0, t.text_dim);
        widgets::describe(&resp, Role::Button, tr("Hidden folders"));
        widgets::drop_down(&resp, |ui| {
            for c in crumbs[..hidden].iter().rev() {
                if MenuItem::new(super::tabs::location_glyph(&c.location), &c.label)
                    .show(ui, t)
                    .clicked()
                {
                    app.push(Action::Navigate(c.location.clone()));
                }
            }
        });
        x += 28.0;
    }
    for (n, c) in crumbs.iter().enumerate().skip(hidden) {
        let room = end - 4.0 - x;
        if room < 24.0 {
            break;
        }
        let r = Rect::from_min_size(pos2(x, row.top()), vec2(labels[n].min(room), row.height()));
        let resp = ui.interact(r, Id::unique(("crumb", n)), Sense::click());
        widgets::paint_state(ui, t, r, &resp, false);
        widgets::line(
            ui,
            pos2(r.left() + 6.0, r.center().y),
            &c.label,
            font(n == last),
            if n == last { t.text } else { t.text_dim },
            r.width() - 10.0,
        );
        widgets::describe(&resp, Role::Link, &c.label);
        if resp.clicked() {
            let new_tab = ui.input(|i| i.modifiers.command);
            app.push(if new_tab {
                Action::NavigateNewTab(c.location.clone(), false)
            } else {
                Action::Navigate(c.location.clone())
            });
        }
        if resp.middle_clicked() {
            app.push(Action::NavigateNewTab(c.location.clone(), false));
        }
        if let Location::Folder(p) = &c.location {
            panes::drop_zone(app, &resp, p, true);
        }
        address_menu(app, t, &resp, &c.location);
        x = r.right();
        if leaf(n) > 0.0 && x + CHEVRON <= end {
            let r = Rect::from_min_size(pos2(x, row.top()), vec2(CHEVRON, row.height()));
            children_button(ui, app, t, r, n, &c.location);
            x = r.right();
        }
    }
    let loading = app.pane().load == LoadState::Loading && !super::is_start_location(&loc);
    if loading || app.pane().searching {
        progress_line(ui, t, rect);
    }
}

/// Moving accent line at the bottom of the address bar.
fn progress_line(ui: &Ui, t: &Theme, rect: Rect) {
    let time = ui.input(|i| i.time) as f32;
    // Inside the straight part of the outline.
    let rect = rect.shrink2(vec2(rect.height() / 2.0, 0.0));
    let width = rect.width() * 0.25;
    let x = rect.left() + (rect.width() - width) * (0.5 - 0.5 * (time * 2.5).cos());
    let bar = Rect::from_min_size(pos2(x, rect.bottom() - 2.0), vec2(width, 2.0));
    ui.painter().rect_filled(bar, 1.0, t.accent_text);
    widgets::animate(ui.ctx());
}

fn has_children(loc: &Location) -> bool {
    matches!(loc, Location::ThisPc | Location::Folder(_) | Location::Home)
}

fn address_menu(app: &mut App, t: &Theme, resp: &Response, loc: &Location) {
    widgets::context_menu(resp, |ui| {
        if MenuItem::new(Icon::Copy, tr("Copy address"))
            .show(ui, t)
            .clicked()
        {
            ui.ctx().copy_text(loc.address());
        }
        if MenuItem::new(Icon::Rename, tr("Edit address"))
            .shortcut("Ctrl+L")
            .show(ui, t)
            .clicked()
        {
            app.push(Action::FocusAddress);
        }
        if MenuItem::new(Icon::Add, tr("Open in new tab"))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::NavigateNewTab(loc.clone(), false));
        }
        if let Location::Folder(p) = loc {
            let pinned = super::tabs::is_pinned(app, p);
            let (icon, text) = if pinned {
                (Icon::Unpin, tr("Unpin folder"))
            } else {
                (Icon::Pin, tr("Pin folder"))
            };
            if MenuItem::new(icon, text).show(ui, t).clicked() {
                app.push(Action::TogglePin(p.clone()));
            }
        }
    });
}

fn children_button(ui: &mut Ui, app: &mut App, t: &Theme, rect: Rect, n: usize, loc: &Location) {
    let resp = ui.interact(rect, Id::unique(("crumb-children", n)), Sense::click());
    widgets::paint_state(ui, t, rect, &resp, false);
    let name = app.chrome.places.name_of(loc);
    widgets::describe(
        &resp,
        Role::Button,
        &trf("Folders in {folder}", &[("folder", &name)]),
    );
    if resp.clicked() {
        load_children(ui.ctx(), app, loc);
    }
    let shown = Popup::menu(&resp)
        .show(|ui| children_menu(ui, app, t, loc))
        .is_some();
    let icon = if shown {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    icons::paint(ui.painter(), rect.center(), icon, 8.0, t.text_faint);
}

fn load_children(ctx: &egui::Context, app: &mut App, loc: &Location) {
    let hidden = app.settings.show_hidden;
    let system = app.settings.show_system;
    let known: Vec<Crumb> = match loc {
        Location::Home => [Location::ThisPc, Location::Network, Location::RecycleBin]
            .into_iter()
            .map(|l| Crumb {
                label: l.title(),
                location: l,
            })
            .collect(),
        Location::ThisPc => app
            .chrome
            .places
            .drives
            .iter()
            .map(|d| Crumb {
                label: d.name.clone(),
                location: Location::Folder(d.root.clone()),
            })
            .collect(),
        _ => Vec::new(),
    };
    let menu = &mut app.chrome.children;
    *menu = ChildMenu {
        of: Some(loc.clone()),
        items: None,
        job: None,
    };
    match loc {
        Location::Folder(dir) => {
            let dir = dir.clone();
            menu.job = Some(Job::spawn(ctx, "children", move |cancel| {
                let list = super::tree::sub_folders(&dir, hidden, system, cancel)?;
                Ok(list
                    .into_iter()
                    .map(|(label, path)| Crumb {
                        label,
                        location: Location::Folder(path),
                    })
                    .collect())
            }));
        }
        _ => menu.items = Some(Ok(known)),
    }
}

fn children_menu(ui: &mut Ui, app: &mut App, t: &Theme, loc: &Location) {
    if app.chrome.children.of.as_ref() != Some(loc) {
        load_children(ui.ctx(), app, loc);
    }
    let menu = &mut app.chrome.children;
    if let Some(r) = take(&mut menu.job) {
        menu.items = Some(r);
    }
    ui.set_min_width(180.0);
    let mut go: Option<PathBuf> = None;
    let mut other: Option<Location> = None;
    match &menu.items {
        None if menu.job.is_some() => {
            ui.horizontal(|ui| {
                widgets::spinner(ui, t);
                widgets::dim(ui, t, tr("Loading..."));
            });
        }
        None => {
            widgets::dim(ui, t, tr("This folder cannot be listed."));
        }
        Some(Err(e)) => {
            widgets::dim(ui, t, e.clone());
        }
        Some(Ok(items)) if items.is_empty() => {
            widgets::dim(ui, t, tr("No folders"));
        }
        Some(Ok(items)) => {
            let row = widgets::MENU_ROW;
            let room = (ui.ctx().content_rect().height() * 0.7).min(420.0);
            let widest = items
                .iter()
                .take(200)
                .map(|c| c.label.chars().count())
                .max()
                .unwrap_or(0) as f32
                * 7.5
                + 60.0;
            ui.set_min_width(widest.clamp(180.0, 420.0));
            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .max_height(room)
                .min_scrolled_height(room)
                .show_rows(ui, row, items.len(), |ui, range| {
                    for c in &items[range] {
                        let resp =
                            MenuItem::new(super::tabs::location_glyph(&c.location), &c.label)
                                .show(ui, t);
                        if resp.clicked() {
                            match &c.location {
                                Location::Folder(p) => go = Some(p.clone()),
                                l => other = Some(l.clone()),
                            }
                        }
                    }
                });
        }
    }
    if let Some(l) = go.map(Location::Folder).or(other) {
        app.push(Action::Navigate(l));
    }
}

#[cfg(test)]
mod tests {
    use super::hidden_crumbs;

    #[test]
    fn crumbs_are_hidden_from_the_left() {
        assert_eq!(hidden_crumbs(&[50.0, 60.0, 70.0], 200.0), 0);
        assert_eq!(hidden_crumbs(&[50.0, 60.0, 70.0], 135.0), 1);
        assert_eq!(hidden_crumbs(&[50.0, 60.0, 70.0], 10.0), 2);
        assert_eq!(hidden_crumbs(&[], 10.0), 0);
    }
}
