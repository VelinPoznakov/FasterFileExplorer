//! The program in Bulgarian. A process has one language, hence a test binary of its own. All pages, menus and dialogs are
//! drawn in the smallest and in the usual window; no text of the program may be cut off, no control may be covered by another
//! or stick out of the window.
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect, Vec2, epaint, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fx_app::action::ToolKind;
use fx_app::state::{LoadState, RunningOp};
use fx_app::{Action, App};
use fx_core::Location;
use fx_core::i18n::{self, Lang};
use fx_core::ops::{
    Conflict, ConflictSide, OpControl, OpError, OpHandle, OpOutcome, OpProgress, OpRecord, Wake,
};
use fx_core::settings::{Settings, SidePane, StartWith, ThemeChoice};
use fx_core::view::{GroupBy, ViewMode};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "panes_common/fake.rs"]
mod fake;

type Ui = Harness<'static, Option<App>>;

const SMALL: Vec2 = vec2(560.0, 360.0);
const USUAL: Vec2 = vec2(1180.0, 740.0);

fn bulgarian() {
    i18n::set_language(Lang::Bulgarian);
    i18n::set_separators(',', Some('\u{a0}'));
}

fn temp() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for d in ["Договори", "Снимки"] {
        std::fs::create_dir(dir.path().join(d)).unwrap();
    }
    for (f, size) in [
        ("отчет.docx", 2_000),
        ("бюджет.xlsx", 45_000),
        ("main.rs", 30),
        ("архив.zip", 100),
    ] {
        std::fs::write(dir.path().join(f), vec![b'a'; size]).unwrap();
    }
    dir
}

fn settings() -> Settings {
    Settings {
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        theme: ThemeChoice::Dark,
        ..Default::default()
    }
}

fn open(settings: Settings, folder: Option<&Path>, size: Vec2) -> Ui {
    bulgarian();
    let mut settings = Some(settings);
    let args: Vec<OsString> = folder.into_iter().map(Into::into).collect();
    let mut ui = Harness::builder()
        .with_size(size)
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    let mut app = App::new(
                        ui.ctx(),
                        settings.take().unwrap_or_default(),
                        None,
                        0,
                        args.clone(),
                    );
                    let engine = fx_app::panes::Engine {
                        run: fake::runner(),
                        open: Arc::new(|_| Ok(())),
                    };
                    fx_app::panes::set_engine(&mut app, engine);
                    app
                })
                .frame(ui);
            },
            None,
        );
    let start = Instant::now();
    loop {
        ui.run_steps(2);
        let a = app(&ui);
        let ready = folder.is_none()
            || (a.pane().load == LoadState::Ready && !a.pane().view.order.is_empty());
        // The start pages wait for drives and special folders.
        let places = folder.is_some() || start.elapsed() > Duration::from_millis(3300);
        if ready && places {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "folder does not load"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    ui
}

fn app(ui: &Ui) -> &App {
    ui.state().as_ref().unwrap()
}

fn app_mut(ui: &mut Ui) -> &mut App {
    ui.state_mut().as_mut().unwrap()
}

fn push(ui: &mut Ui, action: Action) {
    app_mut(ui).push(action);
    ui.run_steps(4);
}

/// Background work needs real time, on a busy machine a lot of it.
fn wait(ui: &mut Ui, what: &str, done: impl Fn(&Ui) -> bool) {
    let start = Instant::now();
    while !done(ui) {
        assert!(start.elapsed() < Duration::from_secs(20), "timeout: {what}");
        ui.run_steps(1);
        std::thread::sleep(Duration::from_millis(8));
    }
    ui.run_steps(2);
}

fn reveal(ui: &mut Ui, path: &Path) {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    push(ui, Action::Reveal(path.to_path_buf()));
    wait(ui, "revealed item", |ui| {
        app(ui)
            .pane()
            .single_selected()
            .is_some_and(|(_, e)| *e.name == *name)
    });
}

fn press(ui: &mut Ui, at: Pos2, button: PointerButton) {
    ui.event(Event::PointerMoved(at));
    for pressed in [true, false] {
        ui.event(Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        });
        ui.run_steps(3);
    }
}

/// Lets pictures and numbers that arrive later be part of the check; nothing depends on it.
fn settle(ui: &mut Ui) {
    for _ in 0..12 {
        ui.run_steps(1);
        std::thread::sleep(Duration::from_millis(12));
    }
}

/// Values in the Kind column of a narrow list end with an ellipsis like any other value.
fn is_kind(text: &str) -> bool {
    ["docx", "xlsx", "rs", "zip"]
        .iter()
        .any(|e| fx_app::kinds::name(e, false) == text)
}

/// Also the name of a key.
const KEY: &str = "Delete";

fn each_text(shape: &egui::Shape, f: &mut impl FnMut(&epaint::TextShape)) {
    match shape {
        egui::Shape::Vec(all) => all.iter().for_each(|s| each_text(s, f)),
        egui::Shape::Text(t) => f(t),
        _ => {}
    }
}

/// Everything wrong with the current frame.
fn check(ui: &Ui, what: &str) {
    let window = Rect::from_min_size(Pos2::ZERO, ui.ctx.content_rect().size());
    let records = i18n::parse(i18n::BULGARIAN).unwrap();
    let ours: HashSet<&str> = records
        .iter()
        .flat_map(|r| [Some(r.text.as_str()), r.one.as_deref()])
        .flatten()
        .collect();
    let english: HashSet<&str> = records
        .iter()
        .filter(|r| r.text != r.english && r.english.len() > 3)
        .map(|r| r.english.as_str())
        .collect();
    let mut bad = Vec::new();
    for clipped in &ui.output().shapes {
        let clip = clipped.clip_rect;
        each_text(&clipped.shape, &mut |t| {
            let text = t.galley.job.text.as_str();
            let r = t.galley.rect.translate(t.pos.to_vec2());
            if !clip.intersects(r) || text.trim().is_empty() {
                return;
            }
            if english.contains(text) && text != KEY {
                bad.push(format!("still English: {text:?}"));
            }
            let known = ours.contains(text);
            if known && t.galley.elided && !is_kind(text) {
                bad.push(format!("cut off: {text:?}"));
            }
            // Lists scroll up and down; nothing of ours may be cut at the sides, except the columns of a list that is too narrow for them and scrolls sideways.
            let column = ["Дата на промяна", "Вид", "Размер"].contains(&text);
            if known && !column && (r.left() < clip.left() - 1.0 || r.right() > clip.right() + 1.0)
            {
                bad.push(format!("sticks out: {text:?} {r:?} of {clip:?}"));
            }
        });
    }
    let roles = [
        Role::Button,
        Role::CheckBox,
        Role::RadioButton,
        Role::ColumnHeader,
    ];
    let mut controls: Vec<(Rect, String, egui::LayerId)> = Vec::new();
    for role in roles {
        for node in ui.query_all_by_role(role) {
            let access = node.accesskit_node();
            // SAFETY: the number is the hash of an existing id.
            let id = unsafe { egui::Id::from_high_entropy_bits(access.locate().0.0) };
            let Some(r) = ui.ctx.read_response(id) else {
                continue;
            };
            // Without what is scrolled out of sight.
            let seen = r.interact_rect.intersect(node.rect());
            if seen.is_positive() {
                controls.push((seen, access.label().unwrap_or_default(), r.layer_id));
            }
        }
    }
    for (r, label, _) in &controls {
        if r.left() < -0.5 || r.right() > window.right() + 0.5 {
            bad.push(format!("outside the window: {label:?} {r:?}"));
        }
    }
    for (i, (a, la, layer_a)) in controls.iter().enumerate() {
        for (b, lb, layer_b) in &controls[i + 1..] {
            let both = a.shrink(1.5).intersect(b.shrink(1.5));
            let inside = a.expand(1.0).contains_rect(*b) || b.expand(1.0).contains_rect(*a);
            // A small button may lie inside a large one (close button of a tab), and dialogs lie above everything.
            if both.is_positive() && !inside && layer_a == layer_b {
                bad.push(format!("overlap: {la:?} {a:?} and {lb:?} {b:?}"));
            }
        }
    }
    bad.sort();
    bad.dedup();
    assert!(bad.is_empty(), "{what}:\n{}", bad.join("\n"));
}

fn sizes() -> [(Vec2, &'static str); 2] {
    [(SMALL, "small"), (USUAL, "usual")]
}

fn labels(ui: &Ui) -> Vec<String> {
    let groups = &app(ui).pane().view.groups;
    groups.iter().map(|g| g.label.clone()).collect()
}

#[test]
fn pages_and_views() {
    let dir = temp();
    for (size, name) in sizes() {
        for start_with in [StartWith::Home, StartWith::ThisPc] {
            let s = Settings {
                start_with,
                pinned: vec![dir.path().join("Договори")],
                ..settings()
            };
            check(
                &open(s, None, size),
                &format!("start {start_with:?} {name}"),
            );
        }
        let mut ui = open(settings(), Some(dir.path()), size);
        for mode in [
            ViewMode::Details,
            ViewMode::List,
            ViewMode::Large,
            ViewMode::Small,
            ViewMode::Tiles,
            ViewMode::Content,
        ] {
            push(&mut ui, Action::SetViewMode(mode));
            push(&mut ui, Action::SelectAll);
            check(&ui, &format!("{mode:?} {name}"));
        }
        push(&mut ui, Action::SetViewMode(ViewMode::Details));
        for group in [
            GroupBy::Type,
            GroupBy::Modified,
            GroupBy::Size,
            GroupBy::Name,
        ] {
            let before = labels(&ui);
            push(&mut ui, Action::SetGroup(group));
            wait(&mut ui, "groups", |ui| {
                !labels(ui).is_empty() && labels(ui) != before
            });
            check(&ui, &format!("group {group:?} {name}"));
        }
        push(&mut ui, Action::SetFilter("няма такова".into()));
        wait(&mut ui, "filter", |ui| app(ui).pane().view.order.is_empty());
        assert!(ui.query_by_label("Показване на всички елементи").is_some());
        check(&ui, &format!("filter {name}"));
        push(&mut ui, Action::ToggleDualPane);
        check(&ui, &format!("dual {name}"));
    }
}

#[test]
fn side_panes_and_search() {
    let dir = temp();
    for (size, name) in sizes() {
        for side_pane in [SidePane::Preview, SidePane::Details] {
            let mut ui = open(
                Settings {
                    side_pane,
                    ..settings()
                },
                Some(dir.path()),
                size,
            );
            check(&ui, &format!("side {side_pane:?} empty {name}"));
            push(&mut ui, Action::SelectAll);
            check(&ui, &format!("side {side_pane:?} many {name}"));
            reveal(&mut ui, &dir.path().join("main.rs"));
            settle(&mut ui);
            check(&ui, &format!("side {side_pane:?} one {name}"));
        }
        let mut ui = open(settings(), Some(dir.path()), size);
        push(&mut ui, Action::FocusSearch);
        check(&ui, &format!("search {name}"));
        push(&mut ui, Action::FocusAddress);
        check(&ui, &format!("address {name}"));
    }
}

#[test]
fn menus() {
    let dir = temp();
    for (size, name) in sizes() {
        for background in [true, false] {
            let mut ui = open(settings(), Some(dir.path()), size);
            reveal(&mut ui, &dir.path().join("main.rs"));
            settle(&mut ui);
            let pos = Pos2::new(size.x * 0.4, 150.0);
            push(&mut ui, Action::ContextMenu { pos, background });
            check(&ui, &format!("context {background} {name}"));
        }
        for button in ["Ново", "Сортиране", "Още опции"] {
            let mut ui = open(settings(), Some(dir.path()), size);
            let at = ui
                .get_by_role_and_label(Role::Button, button)
                .rect()
                .center();
            press(&mut ui, at, PointerButton::Primary);
            check(&ui, &format!("menu {button} {name}"));
            // Entries that open another menu.
            for (sub, inside) in [("Изглед", "Големи икони"), ("Групиране по", "(Без)")]
            {
                if ui.query_all_by_label(sub).next().is_none() {
                    continue;
                }
                // It may have to be scrolled into view first.
                ui.query_all_by_label(sub).next().unwrap().scroll_to_me();
                ui.run_steps(4);
                let at = ui.query_all_by_label(sub).next().unwrap().rect().center();
                // Pointing at it is enough; the new menu may then cover the pointer.
                ui.event(Event::PointerMoved(at));
                wait(&mut ui, sub, |ui| ui.query_by_label(inside).is_some());
                check(&ui, &format!("submenu {sub} {name}"));
            }
        }
    }
}

#[test]
fn menus_of_tabs_and_places() {
    let dir = temp();
    for (size, name) in sizes() {
        let mut ui = open(settings(), Some(dir.path()), size);
        let at = ui
            .query_all_by_role(Role::Tab)
            .next()
            .unwrap()
            .rect()
            .center();
        press(&mut ui, at, PointerButton::Secondary);
        assert!(ui.query_by_label("Дублиране на раздела").is_some());
        check(&ui, &format!("tab {name}"));
    }
    for place in ["Кошче", "Този компютър", "Начало"] {
        let mut ui = open(settings(), Some(dir.path()), USUAL);
        let item = |ui: &Ui| {
            ui.query_by_role_and_label(Role::TreeItem, place)
                .map(|n| n.rect().center())
        };
        wait(&mut ui, "places", |ui| item(ui).is_some());
        let at = item(&ui).unwrap();
        press(&mut ui, at, PointerButton::Secondary);
        assert!(ui.query_by_label("Отваряне в нов раздел").is_some());
        check(&ui, &format!("place {place}"));
    }
}

#[test]
fn about() {
    let dir = temp();
    for (size, name) in sizes() {
        let mut ui = open(settings(), Some(dir.path()), size);
        push(&mut ui, Action::ShowSettings);
        ui.get_by_label("За програмата").click();
        wait(&mut ui, "about", |ui| {
            ui.query_by_label("Отворен код с лиценз MIT.").is_some()
        });
        check(&ui, &format!("about {name}"));
    }
}

#[test]
fn dialogs() {
    let dir = temp();
    let at = |n: &str| dir.path().join(n);
    let all = || vec![at("main.rs"), at("отчет.docx"), at("бюджет.xlsx")];
    let undo = |redo, changed| Action::ConfirmUndo {
        label: "Копиране на 3 елемента".into(),
        redo,
        changed,
    };
    for (size, name) in sizes() {
        let partial = |verb: &str| Action::ConfirmPartial {
            verb: verb.into(),
            count: 21,
            then: Box::new(Action::SelectNone),
        };
        for (what, action) in [
            ("settings", Action::ShowSettings),
            ("shortcuts", Action::ShowShortcuts),
            ("palette", Action::ShowPalette),
            (
                "recycle",
                Action::ConfirmDelete {
                    paths: vec![at("main.rs")],
                    permanent: false,
                },
            ),
            (
                "recycle many",
                Action::ConfirmDelete {
                    paths: all(),
                    permanent: false,
                },
            ),
            (
                "delete",
                Action::ConfirmDelete {
                    paths: vec![at("main.rs")],
                    permanent: true,
                },
            ),
            (
                "delete many",
                Action::ConfirmDelete {
                    paths: all(),
                    permanent: true,
                },
            ),
            ("bin", Action::ConfirmEmptyRecycleBin),
            ("undo", undo(false, vec![at("main.rs")])),
            ("redo", undo(true, all())),
            ("partial delete", partial("Delete")),
            ("partial cut", partial("Cut")),
            ("partial move", partial("Move")),
        ] {
            let mut ui = open(settings(), Some(dir.path()), size);
            push(&mut ui, action);
            settle(&mut ui);
            check(&ui, &format!("{what} {name}"));
        }
        for (what, folder) in [("map", Some(dir.path())), ("map of a drive", None)] {
            let mut ui = open(settings(), folder, size);
            push(&mut ui, Action::ShowTool(ToolKind::DriveMap));
            wait(&mut ui, "sizes", |ui| {
                ui.query_by_label_contains("Събиране").is_none()
                    && ui.query_by_label_contains("досега").is_none()
            });
            settle(&mut ui);
            check(&ui, &format!("{what} {name}"));
        }
        let mut ui = open(settings(), Some(dir.path()), size);
        push(&mut ui, Action::SelectAll);
        push(&mut ui, Action::ShowBulkRename);
        for tab in [
            "Име и номер",
            "Търсене и замяна",
            "Шаблон",
            "Главни/малки букви",
        ] {
            ui.get_all_by_label(tab).next().unwrap().click();
            settle(&mut ui);
            check(&ui, &format!("bulk {tab} {name}"));
        }
        for paths in [vec![at("main.rs")], all(), vec![at("Договори")]] {
            let n = paths.len();
            let mut ui = open(settings(), Some(dir.path()), size);
            fx_app::chrome::show_properties(app_mut(&mut ui), paths);
            settle(&mut ui);
            check(&ui, &format!("properties {n} {name}"));
        }
    }
}

fn operation(
    ui: &mut Ui,
    label: &str,
    total: u64,
) -> (Arc<OpControl>, crossbeam_channel::Sender<OpOutcome>) {
    let (tx, outcome) = crossbeam_channel::bounded(1);
    let progress = OpProgress {
        current: "отчет.docx".into(),
        done: total / 3,
        total,
        in_bytes: true,
    };
    let control: Arc<OpControl> = Default::default();
    let handle = OpHandle {
        progress: Arc::new(parking_lot::Mutex::new(progress)),
        control: control.clone(),
        outcome,
    };
    let started = Instant::now().checked_sub(Duration::from_secs(5)).unwrap();
    app_mut(ui).ops.push(RunningOp {
        label: label.into(),
        handle,
        started,
        inner: Default::default(),
    });
    (control, tx)
}

#[test]
fn operations_conflicts_and_messages() {
    let dir = temp();
    for (size, name) in sizes() {
        let mut ui = open(settings(), Some(dir.path()), size);
        let (control, _tx) = operation(&mut ui, "Копиране на 12 елемента", 1 << 30);
        let (_, _tx2) = operation(&mut ui, "Преместване на 3 елемента", 0);
        settle(&mut ui);
        check(&ui, &format!("operations {name}"));
        control.set_paused(true);
        settle(&mut ui);
        check(&ui, &format!("paused {name}"));
        for (records, errors, aborted) in [
            (1, 0, false),
            (0, 1, false),
            (2, 3, false),
            (1, 2, true),
            (1, 0, true),
        ] {
            let mut ui = open(settings(), Some(dir.path()), size);
            let path = dir.path().join("main.rs");
            let record = OpRecord::Copied {
                from: path.clone(),
                to: path.clone(),
                replaced: false,
            };
            let error = OpError {
                path,
                message: "Access is denied.".into(),
            };
            let outcome = OpOutcome {
                records: vec![record; records],
                errors: vec![error; errors],
                aborted,
                ..Default::default()
            };
            push(
                &mut ui,
                Action::OpFinished {
                    label: "Копиране на 3 елемента".into(),
                    outcome,
                    was_undo: false,
                    undo: None,
                },
            );
            check(
                &ui,
                &format!("finished {records} {errors} {aborted} {name}"),
            );
        }

        let mut ui = open(settings(), Some(dir.path()), size);
        let (control, _tx) = operation(&mut ui, "Копиране на 12 елемента", 1 << 30);
        let side = |n: &str, size, age: u64, is_dir| ConflictSide {
            path: dir.path().join(n),
            is_dir,
            size,
            modified: fx_core::format::now_filetime() - age * 36_000_000_000,
        };
        let list = vec![
            Conflict {
                source: side("бюджет.xlsx", 45_000, 1, false),
                target: side("бюджет.xlsx", 41_000, 40, false),
            },
            Conflict {
                source: side("Снимки", 1000, 50, false),
                target: side("Снимки", 0, 4, true),
            },
        ];
        let asking = control.clone();
        let thread = std::thread::spawn(move || {
            let wake: Wake = Arc::new(|| {});
            asking.ask(list, &wake)
        });
        wait(&mut ui, "conflicts", |ui| {
            ui.query_by_label("Пропусни всички").is_some()
        });
        check(&ui, &format!("conflicts {name}"));
        control.cancel();
        thread.join().unwrap();
    }
}

#[test]
fn words() {
    bulgarian();
    let files = |n| i18n::trn(n, "{n} file", "{n} files", &[]);
    assert_eq!(
        [1, 2, 5, 21].map(files),
        ["1 файл", "2 файла", "5 файла", "21 файла"]
    );
    assert_eq!(fx_core::format::size(1_500_000), "1,43 МБ");
    assert_eq!(fx_core::format::size(1), "1 байт");
    assert_eq!(fx_core::format::count(1_234_567), "1\u{a0}234\u{a0}567");
    assert_eq!(fx_core::format::duration(3900), "1 час 5 минути");
    assert_eq!(fx_app::kinds::name("xlsx", false), "Електронна таблица");
    assert_eq!(fx_app::kinds::name("qzx", false), "Файл QZX");
    assert_eq!(Location::RecycleBin.title(), "Кошче");
    for l in [
        Location::Home,
        Location::ThisPc,
        Location::RecycleBin,
        Location::Network,
    ] {
        assert_eq!(Location::parse(&l.address(), None, &|_| None).unwrap(), l);
    }
    assert_eq!(
        Location::parse("this pc", None, &|_| None).unwrap(),
        Location::ThisPc
    );
}

#[test]
fn the_palette_understands_both_languages() {
    let dir = temp();
    for (typed, wanted) in [
        ("свойства", "Свойства"),
        ("properties", "Свойства"),
        ("view large", "Изглед: Големи икони"),
    ] {
        let mut ui = open(settings(), Some(dir.path()), USUAL);
        push(&mut ui, Action::SelectAll);
        push(&mut ui, Action::ShowPalette);
        ui.event(Event::Text(typed.into()));
        ui.run_steps(3);
        let first = ui
            .query_all_by_role(Role::ListBoxOption)
            .next()
            .expect("a hit");
        assert_eq!(
            first.accesskit_node().label().as_deref(),
            Some(wanted),
            "{typed}"
        );
    }
}

#[test]
fn escape_still_closes() {
    let dir = temp();
    let mut ui = open(settings(), Some(dir.path()), USUAL);
    push(&mut ui, Action::ShowSettings);
    assert!(ui.query_by_label("Облик").is_some());
    ui.key_press_modifiers(Modifiers::NONE, Key::Escape);
    ui.run_steps(3);
    assert!(ui.query_by_label("Облик").is_none());
}

#[test]
fn new_files_and_folders_have_bulgarian_names() {
    bulgarian();
    let dir = temp();
    let mut ui = open(settings(), Some(dir.path()), USUAL);
    push(&mut ui, Action::NewFolder);
    for label in ["Текстов документ", "Документ на Markdown", "Празен файл"]
    {
        push(&mut ui, Action::SelectNone);
        ui.get_by_label("Ново").click();
        ui.run_steps(3);
        ui.get_by_label(label).click();
        ui.run_steps(3);
        wait(&mut ui, "new file", |ui| {
            fx_app::panes::working(app(ui)) == 0
        });
    }
    for name in [
        "Нова папка",
        "Нов текстов документ.txt",
        "Нов документ.md",
        "Нов файл",
    ] {
        assert!(dir.path().join(name).exists(), "{name}");
    }
}
