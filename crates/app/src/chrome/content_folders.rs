//! The folders whose contents are indexed, in the settings.
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, IconButton, plain_button};
use crate::state::App;
use eframe::egui::{Align, Layout, Ui};
use fx_core::Location;
use fx_core::format;
use fx_core::i18n::{tr, trf, trn};
use fx_core::location::same_path;
use fx_fs::content_index::{self, Status};
use std::path::Path;
use std::time::Duration;

pub(super) fn settings_section(ui: &mut Ui, app: &mut App, t: &Theme) {
    widgets::section(ui, t, tr("Search inside files"));
    let current = match app.pane().location() {
        Location::Folder(folder) => Some(folder.clone()),
        _ => None,
    };
    let s = &mut app.settings;
    widgets::check(
        ui,
        t,
        &mut s.content_index,
        tr("Index the contents of these folders"),
    );
    widgets::dim(
        ui,
        t,
        tr(
            "Searches for text inside the files of these folders get faster. The index is stored only on this computer. It does not hold the texts, but numbers made from groups of three letters. It lies in your user folder and is not encrypted; encrypted files are left out.",
        ),
    );
    let mut removed = None;
    for (at, folder) in s.content_folders.iter().enumerate() {
        ui.push_id(folder, |ui| {
            if row(ui, t, folder, s.content_index) {
                removed = Some(at);
            }
        });
    }
    if let Some(at) = removed {
        s.content_folders.remove(at);
    }
    // Not one that is in another one already.
    let can_add = |folder: &Path| {
        let is_covered = |f: &std::path::PathBuf| folder.ancestors().any(|a| same_path(a, f));
        !s.content_folders.iter().any(is_covered)
    };
    let new = current.filter(|folder| can_add(folder));
    if plain_button(ui, tr("Add the current folder"), new.is_some()).clicked()
        && let Some(new) = new
    {
        s.content_folders
            .retain(|f| !f.ancestors().any(|a| same_path(a, &new)));
        s.content_folders.push(new);
        s.content_index = true;
    }
    if s.content_index && !s.content_folders.is_empty() {
        // The numbers change by themselves.
        widgets::repaint_while_visible(ui.ctx(), Duration::from_millis(500));
    }
}

/// Returns whether the folder is to be taken from the list.
fn row(ui: &mut Ui, t: &Theme, folder: &Path, on: bool) -> bool {
    let path = folder.display().to_string();
    let mut remove = false;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let label = trf("Remove {folder} from the list", &[("folder", &path)]);
        remove = IconButton::new(Icon::Close, &label)
            .size(24.0)
            .show(ui, t)
            .clicked();
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let font = widgets::body(ui);
            let text = widgets::fitting_path(ui, &path, &font, ui.available_width());
            ui.label(text);
        });
    });
    if on && let Some(status) = content_index::status(folder) {
        widgets::dim(ui, t, describe(status));
    }
    remove
}

fn describe(status: Status) -> String {
    match status {
        Status::Waiting => tr("Waiting to be indexed").into(),
        Status::Working { files } => trn(
            files,
            "Being indexed: {n} file so far",
            "Being indexed: {n} files so far",
            &[],
        ),
        Status::Ready { files, bytes } => trn(
            files,
            "{n} file indexed, {size}",
            "{n} files indexed, {size}",
            &[("size", &format::size(bytes))],
        ),
        Status::Impossible => {
            tr("This folder cannot be indexed. It has to be on a drive inside this computer.")
                .into()
        }
    }
}
