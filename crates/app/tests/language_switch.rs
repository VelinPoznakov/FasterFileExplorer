//! Changing the language while the program runs. Alone in its test binary, because the language belongs to the process.
use eframe::egui::accesskit::Role;
use eframe::egui::{Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fx_app::state::LoadState;
use fx_app::{Action, App};
use fx_core::settings::{Language, Settings};
use fx_core::view::GroupBy;
use std::time::{Duration, Instant};

type Ui = Harness<'static, Option<App>>;

fn groups(ui: &Ui) -> Vec<String> {
    let view = &ui.state().as_ref().unwrap().pane().view;
    view.groups.iter().map(|g| g.label.clone()).collect()
}

fn choose(ui: &mut Ui, language: &str) {
    ui.get_by_role_and_label(Role::RadioButton, language)
        .click();
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_millis(300) {
        ui.run_steps(2);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn everything_changes_at_once() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a.xlsx", "b.docx"] {
        std::fs::write(dir.path().join(name), "x").unwrap();
    }
    let settings = Settings {
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        language: Language::English,
        ..Default::default()
    };
    let mut start = Some((settings, vec![dir.path().as_os_str().to_owned()]));
    let mut ui: Ui = Harness::builder()
        .with_size(vec2(1180.0, 900.0))
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    let (settings, args) = start.take().unwrap();
                    App::new(ui.ctx(), settings, None, 0, args)
                })
                .frame(ui);
            },
            None,
        );
    let begin = Instant::now();
    while ui.state().as_ref().unwrap().pane().load != LoadState::Ready {
        ui.run_steps(2);
        assert!(begin.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    let app = |ui: &mut Ui, action| {
        ui.state_mut().as_mut().unwrap().push(action);
        ui.run_steps(4);
    };
    app(&mut ui, Action::SetGroup(GroupBy::Type));
    app(&mut ui, Action::ShowSettings);
    assert_eq!(groups(&ui), ["Document", "Spreadsheet"]);
    assert!(ui.query_by_label("Appearance").is_some());

    choose(&mut ui, "Български");
    assert_eq!(groups(&ui), ["Документ", "Електронна таблица"]);
    assert!(ui.query_by_label("Облик").is_some() && ui.query_by_label("Appearance").is_none());
    assert!(
        ui.query_by_role_and_label(Role::ColumnHeader, "Дата на промяна")
            .is_some()
    );

    choose(&mut ui, "English");
    assert_eq!(groups(&ui), ["Document", "Spreadsheet"]);
    ui.key_press_modifiers(Modifiers::NONE, Key::Escape);
    ui.run_steps(3);
    assert!(ui.query_by_label("Appearance").is_none());
    assert!(
        ui.query_by_role_and_label(Role::ColumnHeader, "Date modified")
            .is_some()
    );
}
