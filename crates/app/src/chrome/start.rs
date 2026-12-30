//! Start pages: Home, This PC and Network.
use super::icons::Icon;
use super::places::used_share;
use super::sidebar::folder_label;
use super::theme::Theme;
use super::widgets::{self, MenuItem, menu_separator};
use crate::kinds;
use crate::pictures::Pic;
use crate::state::App;
use crate::{Action, panes};
use eframe::egui::{
    self, Rect, Response, Sense, Stroke, StrokeKind, Ui, accesskit::Role, pos2, vec2,
};
use fx_core::Location;
use fx_core::format;
use fx_core::i18n::{tr, trf};
use fx_shell::images::ImageKey;
use fx_shell::places::Drive;
use std::path::{Path, PathBuf};

pub fn show(ui: &mut Ui, app: &mut App, loc: &Location) {
    let t = app.chrome.theme;
    let rect = ui.available_rect_before_wrap();
    ui.painter().rect_filled(rect, 0.0, t.bg);
    egui::ScrollArea::vertical()
        .id_salt(("start", loc.title()))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin::symmetric(22, 14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    let title = egui::RichText::new(loc.title()).heading().color(t.text);
                    ui.label(title);
                    match loc {
                        Location::ThisPc => this_pc(ui, app, &t),
                        Location::Network => network(ui, app, &t),
                        _ => home(ui, app, &t),
                    }
                });
        });
}

/// Lay out `n` cards of about `wish` points in as many equal columns as fit.
fn grid(ui: &mut Ui, n: usize, wish: f32, height: f32, mut card: impl FnMut(&mut Ui, usize, Rect)) {
    if n == 0 {
        return;
    }
    let gap = 12.0;
    let width = ui.available_width().max(80.0);
    let columns = ((width + gap) / (wish + gap)).floor().max(1.0) as usize;
    let w = (width - gap * (columns - 1) as f32) / columns as f32;
    let rows = n.div_ceil(columns);
    let (area, _) = ui.allocate_exact_size(
        vec2(width, rows as f32 * (height + gap) - gap),
        Sense::hover(),
    );
    for i in 0..n {
        let at = area.min
            + vec2(
                (i % columns) as f32 * (w + gap),
                (i / columns) as f32 * (height + gap),
            );
        let rect = Rect::from_min_size(at, vec2(w, height));
        if ui.is_rect_visible(rect) {
            card(ui, i, rect);
        }
    }
}

fn card(
    ui: &Ui,
    t: &Theme,
    rect: Rect,
    salt: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
) -> Response {
    let resp = ui.interact(rect, ui.make_persistent_id(salt), Sense::click());
    let radius = egui::CornerRadius::same(super::theme::CARD_RADIUS);
    ui.painter().rect_filled(rect, radius, t.field);
    let hover = widgets::fade(ui, resp.id, resp.hovered());
    ui.painter()
        .rect_filled(rect, radius, t.tint().gamma_multiply(hover));
    if resp.has_focus() {
        let ring = Stroke::new(1.5, t.accent_text);
        ui.painter()
            .rect_stroke(rect, radius, ring, StrokeKind::Inside);
    }
    widgets::describe(&resp, Role::Button, label);
    resp
}

/// Left click opens, middle or Ctrl click opens a tab.
fn open_folder(ui: &Ui, app: &mut App, resp: &Response, path: &Path) {
    let loc = Location::Folder(path.to_path_buf());
    if resp.middle_clicked() || (resp.clicked() && ui.input(|i| i.modifiers.command)) {
        app.push(Action::NavigateNewTab(loc, false));
    } else if resp.clicked() {
        app.push(Action::Navigate(loc));
    }
}

fn folder_menu(app: &mut App, t: &Theme, resp: &Response, path: &Path) {
    widgets::context_menu(resp, |ui| {
        let loc = Location::Folder(path.to_path_buf());
        if MenuItem::new(Icon::Folder, tr("Open"))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::Navigate(loc.clone()));
        }
        if MenuItem::new(Icon::Add, tr("Open in new tab"))
            .show(ui, t)
            .clicked()
        {
            app.push(Action::NavigateNewTab(loc, true));
        }
        let pinned = super::tabs::is_pinned(app, path);
        let (icon, text) = if pinned {
            (Icon::Unpin, tr("Unpin"))
        } else {
            (Icon::Pin, tr("Pin"))
        };
        if MenuItem::new(icon, text).show(ui, t).clicked() {
            app.push(Action::TogglePin(path.to_path_buf()));
        }
        if app.settings.recent_folders.iter().any(|p| p == path)
            && MenuItem::new(Icon::Close, tr("Remove from recent folders"))
                .show(ui, t)
                .clicked()
        {
            app.settings.recent_folders.retain(|p| p != path);
            app.chrome.save_soon();
        }
        menu_separator(ui, t);
        if MenuItem::new(Icon::Info, tr("Properties"))
            .show(ui, t)
            .clicked()
        {
            let paths = vec![path.to_path_buf()];
            super::show_properties(app, paths);
        }
    });
}

fn folder_cards(ui: &mut Ui, app: &mut App, t: &Theme, salt: &str, folders: &[(String, PathBuf)]) {
    grid(ui, folders.len(), 200.0, 64.0, |ui, i, rect| {
        let (name, path) = &folders[i];
        let resp = card(ui, t, rect, (salt, i), name);
        let icon = Rect::from_center_size(
            pos2(rect.left() + 34.0, rect.center().y),
            egui::Vec2::splat(40.0),
        );
        let pic = super::tabs::folder_pic(app, path);
        widgets::picture(ui, &mut app.images, icon, pic);
        let left = icon.right() + 12.0;
        let room = rect.right() - left - 8.0;
        widgets::line(
            ui,
            pos2(left, rect.center().y - 9.0),
            name,
            super::fonts::medium(13.5),
            t.text,
            room,
        );
        let parent = path.parent().unwrap_or(path).to_string_lossy().into_owned();
        let sub = widgets::fitting_path(ui, &parent, &widgets::small(ui), room);
        widgets::line(
            ui,
            pos2(left, rect.center().y + 9.0),
            &sub,
            widgets::small(ui),
            t.text_dim,
            room,
        );
        open_folder(ui, app, &resp, path);
        panes::drop_zone(app, &resp, path, true);
        folder_menu(app, t, &resp, path);
        if !app.panes.dragging() {
            resp.on_hover_text(path.display().to_string());
        }
    });
}

/// "559 GB free of 931 GB"
pub fn free_text(d: &Drive) -> String {
    trf(
        "{free} free of {total}",
        &[
            ("free", &format::size(d.free)),
            ("total", &format::size(d.total)),
        ],
    )
}

fn drive_cards(ui: &mut Ui, app: &mut App, t: &Theme) {
    let drives = app.chrome.places.drives.clone();
    if drives.is_empty() && !app.chrome.places.drives_loaded {
        // As high as a row of drives.
        let size = vec2(ui.available_width(), 84.0);
        ui.allocate_ui(size, |ui| {
            ui.set_min_height(84.0);
            widgets::spinner(ui, t);
        });
    }
    grid(ui, drives.len(), 250.0, 84.0, |ui, i, rect| {
        let d = &drives[i];
        let resp = card(ui, t, rect, ("drive", i), &d.name);
        let icon = Rect::from_center_size(
            pos2(rect.left() + 38.0, rect.center().y),
            egui::Vec2::splat(44.0),
        );
        let pic = super::tabs::folder_pic(app, &d.root);
        widgets::picture(ui, &mut app.images, icon, pic);
        let left = icon.right() + 12.0;
        let room = rect.right() - left - 12.0;
        widgets::line(
            ui,
            pos2(left, rect.top() + 22.0),
            &d.name,
            super::fonts::medium(13.5),
            t.text,
            room,
        );
        if let Some(used) = used_share(d) {
            widgets::usage_bar(
                ui,
                t,
                Rect::from_min_size(pos2(left, rect.top() + 39.0), vec2(room, 6.0)),
                used,
                false,
            );
            let text = free_text(d);
            widgets::line(
                ui,
                pos2(left, rect.top() + 61.0),
                &text,
                widgets::small(ui),
                t.text_dim,
                room,
            );
        } else {
            widgets::line(
                ui,
                pos2(left, rect.top() + 46.0),
                tr("Not ready"),
                widgets::small(ui),
                t.text_dim,
                room,
            );
        }
        open_folder(ui, app, &resp, &d.root);
        panes::drop_zone(app, &resp, &d.root, true);
        folder_menu(app, t, &resp, &d.root);
    });
}

fn home(ui: &mut Ui, app: &mut App, t: &Theme) {
    let name = |app: &App, p: &Path| {
        let known = app
            .chrome
            .places
            .folders
            .known
            .iter()
            .find(|k| fx_core::location::same_path(&k.path, p));
        known.map_or_else(|| folder_label(p), |k| k.name.clone())
    };
    widgets::section(ui, t, tr("Pinned"));
    let pinned: Vec<_> = app
        .settings
        .pinned
        .iter()
        .map(|p| (name(app, p), p.clone()))
        .collect();
    if pinned.is_empty() {
        widgets::dim(
            ui,
            t,
            tr("Right-click a folder and choose Pin to keep it here."),
        );
    }
    folder_cards(ui, app, t, "home-pin", &pinned);

    // Everything below would move when the drives arrive a moment later.
    if !app.chrome.places.settled() {
        return;
    }
    widgets::section(ui, t, tr("Drives"));
    drive_cards(ui, app, t);

    let recent: Vec<_> = app
        .settings
        .recent_folders
        .iter()
        .filter(|r| {
            !app.settings
                .pinned
                .iter()
                .any(|p| fx_core::location::same_path(p, r))
        })
        .take(12)
        .map(|p| (name(app, p), p.clone()))
        .collect();
    if !recent.is_empty() {
        widgets::section(ui, t, tr("Recent folders"));
        folder_cards(ui, app, t, "home-recent", &recent);
    }
    recent_files(ui, app, t);
}

fn recent_files(ui: &mut Ui, app: &mut App, t: &Theme) {
    app.chrome.places.show_recent(ui.ctx());
    let files = app.chrome.places.recent_files.clone();
    if files.is_empty() {
        return;
    }
    widgets::section(ui, t, tr("Recent files"));
    ui.spacing_mut().item_spacing.y = 1.0;
    for (i, path) in files.iter().enumerate() {
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), t.row_height), Sense::hover());
        if !ui.is_rect_visible(rect) {
            continue;
        }
        let name = folder_label(path);
        let resp = ui.interact(
            rect,
            ui.make_persistent_id(("recent-file", i)),
            Sense::click(),
        );
        widgets::paint_state(ui, t, rect, &resp, false);
        widgets::describe(&resp, Role::Button, &name);
        let icon = Rect::from_center_size(
            pos2(rect.left() + 23.0, rect.center().y),
            egui::Vec2::splat(22.0),
        );
        let ext = path.extension().unwrap_or_default().to_string_lossy();
        let ours = kinds::picture(&ext);
        if kinds::has_own_icon(&ext) {
            let key = ImageKey::Item {
                path: path.clone(),
                px: widgets::px(ui, 22.0),
            };
            widgets::file_image(ui, &mut app.images, icon, &key, ours);
        } else {
            widgets::picture(ui, &mut app.images, icon, ours);
        }
        let split = rect.left() + rect.width() * 0.45;
        widgets::line(
            ui,
            pos2(icon.right() + 12.0, rect.center().y),
            &name,
            widgets::body(ui),
            t.text,
            split - icon.right() - 20.0,
        );
        let dir = path.parent().unwrap_or(path);
        widgets::line(
            ui,
            pos2(split, rect.center().y),
            &dir.to_string_lossy(),
            widgets::small(ui),
            t.text_dim,
            rect.right() - split - 8.0,
        );
        if resp.clicked() {
            app.push(Action::OpenPath(path.clone()));
        }
        widgets::context_menu(&resp, |ui| {
            if MenuItem::new(Icon::Document, tr("Open"))
                .show(ui, t)
                .clicked()
            {
                app.push(Action::OpenPath(path.clone()));
            }
            if MenuItem::new(Icon::Folder, tr("Open file location"))
                .show(ui, t)
                .clicked()
            {
                app.push(Action::Reveal(path.clone()));
            }
            if MenuItem::new(Icon::Copy, tr("Copy as path"))
                .show(ui, t)
                .clicked()
            {
                ui.ctx().copy_text(format!("\"{}\"", path.display()));
            }
        });
    }
}

fn this_pc(ui: &mut Ui, app: &mut App, t: &Theme) {
    if !app.chrome.places.settled() {
        return;
    }
    widgets::section(ui, t, tr("Folders"));
    let known: Vec<_> = app
        .chrome
        .places
        .folders
        .known
        .iter()
        .map(|k| (k.name.clone(), k.path.clone()))
        .collect();
    folder_cards(ui, app, t, "pc-folder", &known);
    widgets::section(ui, t, tr("Devices and drives"));
    drive_cards(ui, app, t);
    if cfg!(windows) && widgets::plain_button(ui, tr("Map network drive..."), true).clicked() {
        app.push(Action::MapNetworkDrive);
    }
}

fn network(ui: &mut Ui, app: &mut App, t: &Theme) {
    let ctx = ui.ctx().clone();
    if app.chrome.places.network.is_none() {
        app.chrome.places.refresh_network(&ctx);
    }
    let loading = app.chrome.places.network_loading();
    // Above the results, which arrive after seconds.
    ui.horizontal(|ui| {
        if widgets::plain_button(ui, tr("Search again"), !loading).clicked() {
            app.chrome.places.refresh_network(&ctx);
        }
        if cfg!(windows) && widgets::plain_button(ui, tr("Map network drive..."), true).clicked() {
            app.push(Action::MapNetworkDrive);
        }
        if loading {
            widgets::spinner(ui, t);
            widgets::dim(ui, t, tr("Looking for computers and shares..."));
        }
    });
    let found = app.chrome.places.network.clone().unwrap_or_default();
    if found.is_empty() && !loading {
        widgets::dim(
            ui,
            t,
            tr(
                "Nothing found. Network discovery may be switched off. You can type \\\\server\\share in the address bar.",
            ),
        );
    }
    grid(ui, found.len(), 220.0, 56.0, |ui, i, rect| {
        let p = &found[i];
        let resp = card(ui, t, rect, ("net", i), &p.name);
        let icon = Rect::from_center_size(
            pos2(rect.left() + 31.0, rect.center().y),
            egui::Vec2::splat(34.0),
        );
        widgets::picture(ui, &mut app.images, icon, Pic::Server);
        widgets::line(
            ui,
            pos2(rect.left() + 58.0, rect.center().y),
            &p.name,
            widgets::body(ui),
            t.text,
            rect.width() - 68.0,
        );
        if resp.clicked() {
            app.push(super::sidebar::open_network_place(&p.path));
        }
        resp.on_hover_text(p.path.display().to_string());
    });
}
