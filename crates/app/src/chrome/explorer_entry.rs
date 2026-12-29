//! "Open in Faster File Explorer" in the menu of Windows Explorer.
use super::theme::Theme;
use super::widgets;
use crate::panes;
use crate::state::App;
use eframe::egui::{Button, Ui};
use fx_shell::register::Entry;

pub fn settings_section(ui: &mut Ui, app: &mut App, t: &Theme) {
    let entry = panes::menu_entry(app);
    widgets::section(ui, t, "Windows Explorer");
    let mut on = entry.as_ref().is_some_and(|e| *e != Entry::Off);
    let text = "Offer “Open in Faster File Explorer” in the menu of folders and drives";
    let box_ = ui.add_enabled_ui(entry.is_some(), |ui| widgets::check(ui, t, &mut on, text));
    if box_.inner.changed() {
        panes::set_menu_entry(app, on);
    }
    let hint = "On Windows 11 you find it under “Show more options”. Turn it off before you delete this program.";
    widgets::dim(ui, t, hint);
    if let Some(Entry::Other(path)) = entry {
        let path = widgets::short_path(&path.display().to_string(), 60);
        widgets::dim(
            ui,
            t,
            format!("At the moment it opens another copy of this program: {path}"),
        );
        if ui.add(Button::new("Open this copy instead")).clicked() {
            panes::set_menu_entry(app, true);
        }
    }
}
