//! Choice of the language.
use super::theme::Theme;
use super::widgets;
use crate::native;
use crate::state::App;
use eframe::egui::Ui;
use fx_core::i18n::{Lang, set_language, set_separators, tr, trc};
use fx_core::settings::{Language, Settings};

/// At the start of the program, and whenever the setting changes.
pub fn apply(settings: &Settings) {
    let (decimal, thousands) = native::separators();
    set_separators(decimal, thousands);
    set_language(match settings.language {
        Language::English => Lang::English,
        Language::Bulgarian => Lang::Bulgarian,
        Language::System if native::speaks_bulgarian() => Lang::Bulgarian,
        Language::System => Lang::English,
    });
}

/// The names of the languages are written in the languages themselves.
pub fn settings_section(ui: &mut Ui, app: &mut App, t: &Theme) {
    widgets::section(ui, t, tr("Language"));
    ui.horizontal_wrapped(|ui| {
        for (text, language) in [
            (trc("System", "language"), Language::System),
            ("English", Language::English),
            ("Български", Language::Bulgarian),
        ] {
            widgets::radio(ui, t, &mut app.settings.language, language, text);
        }
    });
}
