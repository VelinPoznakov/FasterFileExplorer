//! "Open in Faster File Explorer" in the menu of Windows Explorer.
use super::theme::Theme;
use super::widgets;
use crate::panes;
use crate::state::App;
use eframe::egui::Ui;
use fx_core::i18n::{tr, trf};
use fx_shell::register::Entry;

pub fn settings_section(ui: &mut Ui, app: &mut App, t: &Theme) {
    let entry = panes::menu_entry(app);
    widgets::section(ui, t, tr("Windows Explorer"));
    let mut on = entry.as_ref().is_some_and(|e| *e != Entry::Off);
    let text = tr("Offer “Open in Faster File Explorer” in the menu of folders and drives");
    let box_ = ui.add_enabled_ui(entry.is_some(), |ui| widgets::check(ui, t, &mut on, text));
    if box_.inner.changed() {
        panes::set_menu_entry(app, on);
    }
    let hint = tr(
        "On Windows 11 you find it under “Show more options”. Turn it off before you delete this program.",
    );
    widgets::dim(ui, t, hint);
    if let Some(Entry::Other(path)) = entry {
        let path = widgets::short_path(&path.display().to_string(), 60);
        widgets::dim(
            ui,
            t,
            trf(
                "At the moment it opens another copy of this program: {path}",
                &[("path", &path)],
            ),
        );
        if widgets::plain_button(ui, tr("Open this copy instead"), true).clicked() {
            panes::set_menu_entry(app, true);
        }
    }
}
