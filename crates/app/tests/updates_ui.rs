//! What the window says about updates. No window, no network, no files of the user.
use eframe::egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fx_app::App;
use fx_core::settings::Settings;
use fx_update::Notice;

type Ui = Harness<'static, Option<App>>;

fn start(notice: Option<Notice>) -> Ui {
    let mut notice = Some(notice);
    let mut ui = Harness::builder()
        .with_size(vec2(1000.0, 700.0))
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    // A stored window means "not the first start": pins of the real user are not taken over.
                    let settings = Settings {
                        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
                        ..Default::default()
                    };
                    let mut app = App::new(ui.ctx(), settings, None, 0, Vec::new());
                    app.update_notice = notice.take().flatten();
                    app
                })
                .frame(ui);
            },
            None,
        );
    ui.run_steps(4);
    ui
}

#[test]
fn updated() {
    let ui = start(Some(Notice::Updated {
        version: "0.3.0".into(),
        notes: vec!["Faster copying".into()],
    }));
    assert!(
        ui.query_by_label_contains("Updated to version 0.3.0")
            .is_some()
    );
    assert!(ui.query_by_label_contains("Faster copying").is_some());
    assert!(ui.query_by_label("What's new").is_some());
}

#[test]
fn went_back() {
    let ui = start(Some(Notice::RolledBack {
        failed: "0.3.0".into(),
    }));
    let text = "Version 0.3.0 did not work properly. The previous version is back.";
    assert!(ui.query_by_label(text).is_some());
}

#[test]
fn a_normal_start_is_silent() {
    let ui = start(None);
    assert!(ui.query_by_label_contains("Updated to").is_none());
    assert!(ui.query_by_label_contains("did not work").is_none());
}

#[cfg(windows)]
#[test]
fn switching_off_in_the_settings() {
    let mut ui = start(None);
    let app = |ui: &mut Ui| ui.state_mut().as_mut().unwrap().settings.auto_update;
    assert!(app(&mut ui));
    ui.state_mut()
        .as_mut()
        .unwrap()
        .push(fx_app::Action::ShowSettings);
    ui.run_steps(4);
    let label = "Download new versions and install them at the next start";
    ui.get_by_label(label).scroll_to_me();
    ui.run_steps(6);
    ui.get_by_label(label).click();
    ui.run_steps(4);
    assert!(!app(&mut ui));
}
