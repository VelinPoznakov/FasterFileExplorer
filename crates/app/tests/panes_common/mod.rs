//! The complete app in a headless window, driven by simulated input.
#![allow(dead_code)]
pub mod fake;
use eframe::egui::{self, Key, Modifiers, PointerButton, Pos2, Rect, accesskit::Role, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fx_app::panes::Engine;
use fx_app::state::{LoadState, Pane};
use fx_app::{Action, App};
use fx_core::Location;
use fx_core::settings::Settings;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Holder {
    settings: Option<Settings>,
    start: Location,
    pub app: Option<App>,
    /// Debug text of the actions that were waiting at the start of a frame or are run by it.
    pub seen: Vec<String>,
    /// Files that would have been opened with their program.
    pub opened: Arc<Mutex<Vec<PathBuf>>>,
}

pub struct T {
    pub h: Harness<'static, Holder>,
}

const TIMEOUT: Duration = Duration::from_secs(20);

impl T {
    pub fn open(dir: &Path) -> Self {
        Self::with(Location::Folder(dir.to_path_buf()), Settings::default())
    }

    pub fn with(start: Location, settings: Settings) -> Self {
        let holder = Holder {
            settings: Some(settings),
            start,
            app: None,
            seen: Vec::new(),
            opened: Arc::default(),
        };
        let h = Harness::builder()
            .with_size(vec2(1000.0, 700.0))
            .with_step_dt(1.0 / 60.0)
            .allow_missing_glyphs()
            .build_ui_state(
                |ui, s: &mut Holder| {
                    if let Some(settings) = s.settings.take() {
                        let mut app = App::new(ui.ctx(), settings, None, 0, Vec::new());
                        let opened = s.opened.clone();
                        let open = Arc::new(move |p: &Path| {
                            opened.lock().unwrap().push(p.to_path_buf());
                            Ok(())
                        });
                        let run = fake::runner();
                        fx_app::panes::set_engine(&mut app, Engine { run, open });
                        let tab = app.make_tab(s.start.clone());
                        app.tabs = vec![tab];
                        app.active_tab = 0;
                        s.app = Some(app);
                    }
                    let app = s.app.as_mut().unwrap();
                    s.seen.extend(app.actions.iter().map(|a| format!("{a:?}")));
                    app.frame(ui);
                },
                holder,
            );
        let mut t = Self { h };
        t.ready();
        if cfg!(target_os = "macos") {
            // The system reports late how the test has made the folder. It is read again then, at some moment.
            let begin = Instant::now();
            t.wait("quiet", |_| begin.elapsed() > Duration::from_millis(700));
            t.ready();
        }
        t
    }

    pub fn app(&mut self) -> &mut App {
        self.h.state_mut().app.as_mut().unwrap()
    }
    pub fn pane(&self) -> &Pane {
        self.h.state().app.as_ref().unwrap().pane()
    }
    pub fn act(&mut self, a: Action) {
        self.app().push(a);
        self.h.step();
        self.h.step();
    }
    pub fn steps(&mut self, n: usize) {
        self.h.run_steps(n);
    }
    #[track_caller]
    pub fn wait(&mut self, what: &str, mut ok: impl FnMut(&App) -> bool) {
        let begin = Instant::now();
        loop {
            self.h.step();
            if ok(self.h.state().app.as_ref().unwrap()) {
                return;
            }
            assert!(
                begin.elapsed() < TIMEOUT,
                "timed out waiting for: {what}; names: {:?}",
                self.names()
            );
            std::thread::sleep(Duration::from_millis(3));
        }
    }
    #[track_caller]
    pub fn ready(&mut self) {
        self.wait("listing", |a| a.pane().load != LoadState::Loading);
        self.h.step();
    }
    #[track_caller]
    pub fn idle(&mut self) {
        self.wait("operations", |a| {
            fx_app::panes::working(a) == 0 && a.actions.is_empty()
        });
        self.h.step();
    }

    pub fn names(&self) -> Vec<String> {
        names(self.pane())
    }
    pub fn selected(&self) -> Vec<String> {
        let p = self.pane();
        p.view
            .order
            .iter()
            .filter(|&&i| p.selection.contains(i))
            .map(|&i| p.entries[i as usize].name.to_string())
            .collect()
    }
    pub fn focus(&self) -> Option<String> {
        let p = self.pane();
        p.selection
            .focus
            .map(|i| p.entries[i as usize].name.to_string())
    }
    pub fn has(&self, name: &str) -> bool {
        self.h
            .query_all_by_role_and_label(Role::ListItem, name)
            .next()
            .is_some()
    }
    #[track_caller]
    pub fn rect(&self, name: &str) -> Rect {
        self.h
            .query_all_by_role_and_label(Role::ListItem, name)
            .next()
            .unwrap_or_else(|| panic!("{name} not shown"))
            .rect()
    }
    /// A point on the icon/name of an item (Details view).
    #[track_caller]
    pub fn at(&self, name: &str) -> Pos2 {
        let r = self.rect(name);
        egui::pos2(r.left() + 64.0, r.center().y)
    }

    pub fn button(
        &mut self,
        pos: Pos2,
        button: PointerButton,
        pressed: bool,
        modifiers: Modifiers,
    ) {
        self.h.event(egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers,
        });
        self.h.step();
    }
    pub fn move_to(&mut self, pos: Pos2) {
        self.h.event(egui::Event::PointerMoved(pos));
        self.h.step();
    }
    pub fn modifiers(&mut self, m: Modifiers) {
        self.h.event(egui::Event::ModifiersChanged(m));
        self.h.step();
    }
    pub fn click_at(&mut self, pos: Pos2, b: PointerButton, m: Modifiers) {
        self.modifiers(m);
        self.move_to(pos);
        self.button(pos, b, true, m);
        self.button(pos, b, false, m);
        self.modifiers(Modifiers::NONE);
    }
    /// A single click, long enough after the previous one not to count as a double click.
    #[track_caller]
    pub fn click(&mut self, name: &str, m: Modifiers) {
        self.steps(25);
        let at = self.at(name);
        self.click_at(at, PointerButton::Primary, m);
    }
    #[track_caller]
    pub fn double_click(&mut self, name: &str) {
        self.steps(25);
        let at = self.at(name);
        self.click_at(at, PointerButton::Primary, Modifiers::NONE);
        self.click_at(at, PointerButton::Primary, Modifiers::NONE);
        self.steps(2);
    }
    pub fn drag(&mut self, from: Pos2, to: Pos2, m: Modifiers) {
        self.drag_start(from, to, m);
        self.button(to, PointerButton::Primary, false, m);
        self.modifiers(Modifiers::NONE);
        self.steps(2);
    }
    /// Leaves the button down.
    pub fn drag_start(&mut self, from: Pos2, to: Pos2, m: Modifiers) {
        self.steps(25);
        self.modifiers(m);
        self.move_to(from);
        self.button(from, PointerButton::Primary, true, m);
        for i in 1..=5 {
            self.move_to(from + (to - from) * (i as f32 / 5.0));
        }
        self.steps(2);
    }
    pub fn key(&mut self, key: Key, m: Modifiers) {
        self.h.key_press_modifiers(m, key);
        self.h.step();
    }
    pub fn type_text(&mut self, text: &str) {
        self.h.event(egui::Event::Text(text.to_owned()));
        self.h.step();
    }
    pub fn saw(&self, text: &str) -> bool {
        self.h.state().seen.iter().any(|a| a.contains(text))
    }
    pub fn forget_actions(&mut self) {
        self.h.state_mut().seen.clear();
    }
}

pub fn names(p: &Pane) -> Vec<String> {
    p.view
        .order
        .iter()
        .map(|&i| p.entries[i as usize].name.to_string())
        .collect()
}

/// Temporary folder; names ending in '/' become sub-folders.
pub fn folder(items: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    add(dir.path(), items);
    dir
}
pub fn add(dir: &Path, items: &[&str]) {
    for name in items {
        match name.strip_suffix('/') {
            Some(d) => std::fs::create_dir_all(dir.join(d)).unwrap(),
            None => std::fs::write(dir.join(name), name.as_bytes()).unwrap(),
        }
    }
}
pub fn numbered(count: usize, name: impl Fn(usize) -> String) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..count {
        std::fs::write(dir.path().join(name(i)), "").unwrap();
    }
    dir
}
pub fn loc(p: impl Into<PathBuf>) -> Location {
    Location::Folder(p.into())
}
