//! The settings dialog.
use super::dialogs::{After, Dialog, buttons, focus_if, settings_changed, title};
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, plain_button};
use crate::state::App;
use eframe::egui::{self, Ui};
use fx_core::format;
use fx_core::settings::{StartWith, ThemeChoice};

pub(super) fn show(ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> After {
    title(ui, t, Icon::Settings, t.accent_text, "Settings");
    let before = app.settings.clone();
    let height = (ui.ctx().content_rect().height() - 190.0).clamp(80.0, 560.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let s = &mut app.settings;
            widgets::section(ui, t, "Appearance");
            ui.horizontal(|ui| {
                ui.label("Theme");
                for (text, v) in [
                    ("System", ThemeChoice::System),
                    ("Light", ThemeChoice::Light),
                    ("Dark", ThemeChoice::Dark),
                ] {
                    widgets::radio(ui, t, &mut s.theme, v, text);
                }
            });
            widgets::check(
                ui,
                t,
                &mut s.use_system_accent,
                "Use the Windows accent colour",
            );
            widgets::check(ui, t, &mut s.compact, "Compact view");
            widgets::check(ui, t, &mut s.sidebar_visible, "Sidebar");
            widgets::section(ui, t, "Start with");
            ui.horizontal_wrapped(|ui| {
                for (text, v) in [
                    ("Home", StartWith::Home),
                    ("This PC", StartWith::ThisPc),
                    ("Tabs of the last session", StartWith::LastSession),
                ] {
                    widgets::radio(ui, t, &mut s.start_with, v, text);
                }
            });
            widgets::section(ui, t, "Files and folders");
            widgets::check(ui, t, &mut s.show_extensions, "Show file name extensions");
            widgets::check(ui, t, &mut s.show_hidden, "Show hidden items");
            widgets::check(
                ui,
                t,
                &mut s.show_system,
                "Show protected operating system files",
            );
            widgets::check(ui, t, &mut s.folders_first, "List folders before files");
            widgets::check(
                ui,
                t,
                &mut s.folder_sizes,
                "Calculate folder sizes in the background",
            );
            widgets::check(ui, t, &mut s.show_checkboxes, "Item check boxes");
            widgets::section(ui, t, "Behaviour");
            widgets::check(
                ui,
                t,
                &mut s.single_click_open,
                "Open items with a single click",
            );
            widgets::check(
                ui,
                t,
                &mut s.confirm_recycle,
                "Ask before moving items to the Recycle Bin",
            );
            widgets::section(ui, t, "Views");
            ui.horizontal_wrapped(|ui| {
                ui.label("Views remembered for single folders:");
                ui.label(format::count(s.folder_views.len() as u64));
                if plain_button(ui, "Forget them", !s.folder_views.is_empty()).clicked() {
                    s.folder_views.clear();
                    s.folder_view_order.clear();
                }
            });
            if plain_button(ui, "Use the current view for all folders", true).clicked() {
                app.settings.default_view = app.pane().folder_view.clone();
                app.settings.folder_views.clear();
                app.settings.folder_view_order.clear();
            }
            // Each of these belongs to its own module.
            super::language::settings_section(ui, app, t);
            super::updates::settings_section(ui, app, t);
            super::explorer_entry::settings_section(ui, app, t);
        });
    if app.settings != before {
        settings_changed(app, &before);
    }
    let (about, close) = buttons(ui, |ui| {
        let close = plain_button(ui, "Close", true);
        (plain_button(ui, "About", true), close)
    });
    focus_if(fresh, &close);
    if about.clicked() {
        app.chrome.dialogs.open(Dialog::About);
        return After::Close;
    }
    if close.clicked() {
        After::Close
    } else {
        After::Keep
    }
}
