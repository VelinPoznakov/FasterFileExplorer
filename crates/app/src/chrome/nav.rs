//! Navigation row: back / forward / up / refresh, breadcrumbs or address edit, search box.
use super::address;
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
    let height = if app.settings.compact { 36.0 } else { 44.0 };
    let frame = egui::Frame::new()
        .fill(t.panel)
        .inner_margin(egui::Margin::symmetric(8, 0));
    egui::Panel::top("chrome-nav")
        .exact_size(height)
        .resizable(false)
        .show_separator_line(false)
        .frame(frame)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let size = height - 12.0;
                let (back, forward, up) = {
                    let h = &app.pane().history;
                    (
                        h.can_back(),
                        h.can_forward(),
                        app.pane().location().parent().is_some(),
                    )
                };
                let resp = IconButton::new(Icon::Back, "Back")
                    .shortcut("Alt+Left")
                    .enabled(back)
                    .size(size)
                    .show(ui, &t);
                history_menu(ui, app, &t, &resp, true);
                if resp.clicked() {
                    app.push(Action::Back);
                }
                let resp = IconButton::new(Icon::Forward, "Forward")
                    .shortcut("Alt+Right")
                    .enabled(forward)
                    .size(size)
                    .show(ui, &t);
                history_menu(ui, app, &t, &resp, false);
                if resp.clicked() {
                    app.push(Action::Forward);
                }
                if IconButton::new(Icon::Up, "Up")
                    .shortcut("Alt+Up")
                    .enabled(up)
                    .size(size)
                    .show(ui, &t)
                    .clicked()
                {
                    app.push(Action::Up);
                }
                if IconButton::new(Icon::Refresh, "Refresh")
                    .shortcut("F5")
                    .size(size)
                    .show(ui, &t)
                    .clicked()
                {
                    app.push(Action::Refresh);
                }
                let room = ui.available_width();
                let search_w = (room * 0.3).clamp(90.0, 300.0);
                let address_w = (room - search_w - 8.0).max(60.0);
                let (rect, _) = ui.allocate_exact_size(vec2(address_w, size), Sense::hover());
                if app.chrome.address.is_editing() {
                    address::show(ui, app, rect);
                } else {
                    crumbs(ui, app, &t, rect);
                }
                ui.add_space(5.0);
                let (rect, _) = ui.allocate_exact_size(
                    vec2(ui.available_width().max(60.0), size),
                    Sense::hover(),
                );
                search::show(ui, app, rect);
            });
        });
}

/// Right click or a long press on back/forward lists where it would lead.
fn history_menu(ui: &Ui, app: &mut App, t: &Theme, resp: &Response, back: bool) {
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
    Popup::menu(resp).open_memory(open).show(|ui| {
        let h = &app.pane().history;
        // Nearest first.
        let items: Vec<Location> = if back {
            h.back_items().iter().rev().take(15).cloned().collect()
        } else {
            h.forward_items().iter().take(15).cloned().collect()
        };
        for (n, loc) in items.iter().enumerate() {
            let steps = n as isize + 1;
            if MenuItem::new(super::tabs::location_glyph(loc), &loc.title())
                .show(ui, t)
                .on_hover_text(loc.address())
                .clicked()
            {
                app.push(Action::HistoryJump(if back { -steps } else { steps }));
            }
        }
    });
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
    let border = if field.hovered() {
        t.text_dim
    } else {
        t.border
    };
    ui.painter().rect(
        rect,
        t.radius(),
        t.field,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    widgets::describe(&field, Role::Button, "Address, click to edit");
    if field.clicked() {
        app.push(Action::FocusAddress);
    }
    let loc = app.pane().location().clone();
    address_menu(app, t, &field, &loc);

    let icon = Rect::from_center_size(
        pos2(rect.left() + 18.0, rect.center().y),
        egui::Vec2::splat(16.0),
    );
    super::tabs::paint_location(ui, app, &loc, icon);
    let crumbs = loc.crumbs();
    let font = widgets::body(ui);
    let cap = 260.0_f32.min(rect.width() * 0.8);
    let labels: Vec<f32> = crumbs
        .iter()
        .map(|c| widgets::text_width(ui, &c.label, font.clone()).min(cap) + 12.0)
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
    let hidden = hidden_crumbs(&widths, rect.right() - left - 34.0 - 28.0);
    let mut x = left;
    let row = rect.shrink2(vec2(0.0, 3.0));
    if hidden > 0 {
        let r = Rect::from_min_size(pos2(x, row.top()), vec2(26.0, row.height()));
        let resp = ui.interact(r, Id::unique("crumb-hidden"), Sense::click());
        widgets::paint_state(ui, t, r, &resp, false);
        icons::paint(ui.painter(), r.center(), Icon::More, 12.0, t.text);
        widgets::describe(&resp, Role::Button, "Hidden folders");
        Popup::menu(&resp).show(|ui| {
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
        let room = rect.right() - 8.0 - x;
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
            font.clone(),
            t.text,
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
        if leaf(n) > 0.0 && x + CHEVRON <= rect.right() - 4.0 {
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
    let width = rect.width() * 0.25;
    let x = rect.left() + (rect.width() - width) * (0.5 - 0.5 * (time * 2.5).cos());
    let bar = Rect::from_min_size(pos2(x, rect.bottom() - 2.0), vec2(width, 2.0));
    ui.painter().rect_filled(bar, 1.0, t.accent);
    widgets::animate(ui.ctx());
}

fn has_children(loc: &Location) -> bool {
    matches!(loc, Location::ThisPc | Location::Folder(_) | Location::Home)
}

fn address_menu(app: &mut App, t: &Theme, resp: &Response, loc: &Location) {
    Popup::context_menu(resp).show(|ui| {
        if MenuItem::new(Icon::Copy, "Copy address")
            .show(ui, t)
            .clicked()
        {
            ui.ctx().copy_text(loc.address());
        }
        if MenuItem::new(Icon::Rename, "Edit address")
            .shortcut("Ctrl+L")
            .show(ui, t)
            .clicked()
        {
            app.push(Action::FocusAddress);
        }
        if MenuItem::new(Icon::Add, "Open in new tab")
            .show(ui, t)
            .clicked()
        {
            app.push(Action::NavigateNewTab(loc.clone(), false));
        }
        if let Location::Folder(p) = loc {
            let pinned = super::tabs::is_pinned(app, p);
            let (icon, text) = if pinned {
                (Icon::Unpin, "Unpin folder")
            } else {
                (Icon::Pin, "Pin folder")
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
    widgets::describe(&resp, Role::Button, &format!("Folders in {}", loc.title()));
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
    icons::paint(ui.painter(), rect.center(), icon, 8.0, t.text_dim);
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
                widgets::dim(ui, t, "Loading...");
            });
        }
        None => {
            widgets::dim(ui, t, "This folder cannot be listed.");
        }
        Some(Err(e)) => {
            widgets::dim(ui, t, e.clone());
        }
        Some(Ok(items)) if items.is_empty() => {
            widgets::dim(ui, t, "No folders");
        }
        Some(Ok(items)) => {
            let row = t.row_height.max(24.0) + 2.0;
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
