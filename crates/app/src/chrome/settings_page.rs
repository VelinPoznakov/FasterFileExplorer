//! The settings dialog.
use super::dialogs::{After, Dialog, buttons, focus_if, settings_changed, title};
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, plain_button};
use crate::state::App;
use eframe::egui::{self, Ui};
use fx_core::format;
use fx_core::i18n::tr;
use fx_core::settings::{StartWith, ThemeChoice};

pub(super) fn show(ui: &mut Ui, app: &mut App, t: &Theme, fresh: bool) -> After {
    title(ui, t, Icon::Settings, t.accent_text, tr("Settings"));
    let before = app.settings.clone();
    let height = (ui.ctx().content_rect().height() - 190.0).clamp(80.0, 560.0);
    egui::ScrollArea::vertical()
        .max_height(height)
        .min_scrolled_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let s = &mut app.settings;
            widgets::section(ui, t, tr("Appearance"));
            ui.horizontal(|ui| {
                ui.label(tr("Theme"));
                for (text, v) in [
                    (tr("System"), ThemeChoice::System),
                    (tr("Light"), ThemeChoice::Light),
                    (tr("Dark"), ThemeChoice::Dark),
                ] {
                    widgets::radio(ui, t, &mut s.theme, v, text);
                }
            });
            widgets::check(
                ui,
                t,
                &mut s.use_system_accent,
                tr("Use the Windows accent colour"),
            );
            widgets::check(ui, t, &mut s.compact, tr("Compact view"));
            widgets::check(ui, t, &mut s.sidebar_visible, tr("Sidebar"));
            super::language::settings_section(ui, app, t);
            let s = &mut app.settings;
            widgets::section(ui, t, tr("Start with"));
            ui.horizontal_wrapped(|ui| {
                for (text, v) in [
                    (tr("Home"), StartWith::Home),
                    (tr("This PC"), StartWith::ThisPc),
                    (tr("Tabs of the last session"), StartWith::LastSession),
                ] {
                    widgets::radio(ui, t, &mut s.start_with, v, text);
                }
            });
            widgets::section(ui, t, tr("Files and folders"));
            widgets::check(
                ui,
                t,
                &mut s.show_extensions,
                tr("Show file name extensions"),
            );
            widgets::check(ui, t, &mut s.show_hidden, tr("Show hidden items"));
            // macOS does not mark any files in this way.
            if cfg!(windows) {
                widgets::check(
                    ui,
                    t,
                    &mut s.show_system,
                    tr("Show protected operating system files"),
                );
            }
            widgets::check(ui, t, &mut s.folders_first, tr("List folders before files"));
            widgets::check(
                ui,
                t,
                &mut s.folder_sizes,
                tr("Calculate folder sizes in the background"),
            );
            if cfg!(windows) {
                widgets::check(
                    ui,
                    t,
                    &mut s.search_index,
                    tr("Keep a list of all files for fast searches"),
                );
            }
            widgets::check(ui, t, &mut s.show_checkboxes, tr("Item check boxes"));
            widgets::section(ui, t, tr("Behaviour"));
            widgets::check(
                ui,
                t,
                &mut s.single_click_open,
                tr("Open items with a single click"),
            );
            widgets::check(
                ui,
                t,
                &mut s.confirm_recycle,
                tr("Ask before moving items to the Recycle Bin"),
            );
            if cfg!(windows) {
                widgets::check(
                    ui,
                    t,
                    &mut s.check_copies,
                    tr("Compare every copy with the original (takes longer)"),
                );
            }
            widgets::section(ui, t, tr("Views"));
            ui.horizontal_wrapped(|ui| {
                ui.label(tr("Views remembered for single folders:"));
                ui.label(format::count(s.folder_views.len() as u64));
                if plain_button(ui, tr("Forget them"), !s.folder_views.is_empty()).clicked() {
                    s.folder_views.clear();
                    s.folder_view_order.clear();
                }
            });
            // Switched off when it would change nothing, which also shows that a click has worked.
            let view = &app.pane().folder_view;
            let differs =
                app.settings.default_view != *view || !app.settings.folder_views.is_empty();
            let all = differs && super::toolbar::can(app).list;
            if plain_button(ui, tr("Use the current view for all folders"), all).clicked() {
                app.settings.default_view = app.pane().folder_view.clone();
                app.settings.folder_views.clear();
                app.settings.folder_view_order.clear();
            }
            // Each of these belongs to its own module.
            super::content_folders::settings_section(ui, app, t);
            super::updates::settings_section(ui, app, t);
            if cfg!(windows) {
                super::explorer_entry::settings_section(ui, app, t);
            }
        });
    if app.settings != before {
        settings_changed(app, &before);
    }
    let (about, close) = buttons(ui, |ui| {
        let close = plain_button(ui, tr("Close"), true);
        (plain_button(ui, tr("About"), true), close)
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
