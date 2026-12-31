//! Headless tests of "What takes up the space". They use temporary folders only and no window.
use eframe::egui::accesskit::{Role, Toggled};
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Vec2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fx_app::action::ToolKind;
use fx_app::panes::Engine;
use fx_app::state::LoadState;
use fx_app::{Action, App};
use fx_core::Location;
use fx_core::settings::{Settings, StartWith, ThemeChoice};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "panes_common/fake.rs"]
mod fake;

type Ui = Harness<'static, Option<App>>;

const USUAL: Vec2 = vec2(1000.0, 700.0);
const LIST: &str = "Largest files and folders";
const RECYCLE: &str = if cfg!(target_os = "macos") {
    "Move to Trash"
} else {
    "Move to Recycle Bin"
};

fn write(path: &Path, size: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::File::create(path).unwrap().set_len(size).unwrap();
}

/// 1000 KB: "videos" with 600, "work" with 300, "photo.jpg" with 100.
fn temp() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, kb) in [
        ("videos/film.mp4", 400),
        ("videos/old/clip.mp4", 200),
        ("work/report.docx", 300),
        ("photo.jpg", 100),
    ] {
        write(&dir.path().join(name), kb * 1024);
    }
    dir
}

fn open(folder: Option<&Path>, size: Vec2) -> Ui {
    let mut settings = Some(Settings {
        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
        theme: ThemeChoice::Dark,
        start_with: StartWith::Home,
        ..Default::default()
    });
    let args: Vec<_> = folder.iter().map(|f| f.as_os_str().to_owned()).collect();
    let mut ui = Harness::builder()
        .with_size(size)
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    let settings = settings.take().unwrap_or_default();
                    let mut app = App::new(ui.ctx(), settings, None, 0, args.clone());
                    // Neither the shell nor the user's Recycle Bin is touched.
                    let engine = Engine {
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
    wait(&mut ui, "the folder", |ui| {
        folder.is_none() || app(ui).pane().load == LoadState::Ready
    });
    push(&mut ui, Action::ShowTool(ToolKind::DriveMap));
    ui
}

/// With the finished map of a folder.
fn scanned(folder: &Path, size: Vec2) -> Ui {
    let mut ui = open(Some(folder), size);
    complete(&mut ui);
    ui
}

fn complete(ui: &mut Ui) {
    wait(ui, "the sizes", |ui| {
        is_open(ui) && !has(ui, "Found so far")
    });
}

fn has(ui: &Ui, text: &str) -> bool {
    ui.query_all_by_label_contains(text).next().is_some()
}

fn app(ui: &Ui) -> &App {
    ui.state().as_ref().unwrap()
}

fn push(ui: &mut Ui, action: Action) {
    ui.state_mut().as_mut().unwrap().push(action);
    ui.run_steps(3);
}

fn wait(ui: &mut Ui, what: &str, done: impl Fn(&Ui) -> bool) {
    let start = Instant::now();
    loop {
        ui.run_steps(2);
        if done(ui) {
            return;
        }
        let late = start.elapsed() > Duration::from_secs(20);
        assert!(!late, "timeout waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn press(ui: &mut Ui, key: Key) {
    ui.key_press_modifiers(Modifiers::NONE, key);
    ui.run_steps(3);
}

/// In the dialog: what is behind it comes first.
fn button<'a>(ui: &'a Ui, label: &'a str) -> egui_kittest::Node<'a> {
    ui.get_all_by_label(label).last().unwrap()
}

fn click(ui: &mut Ui, label: &str) {
    button(ui, label).click();
    ui.run_steps(3);
}

fn click_at(ui: &mut Ui, at: Pos2, button: PointerButton) {
    ui.event(Event::PointerMoved(at));
    ui.run_steps(2);
    for pressed in [true, false] {
        ui.event(Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        });
        ui.run_steps(2);
    }
}

/// What the rows of the list say, from top to bottom.
fn rows(ui: &Ui) -> Vec<String> {
    let rows = ui.query_all_by_role(Role::ListBoxOption);
    rows.filter_map(|r| r.accesskit_node().label()).collect()
}

fn row<'a>(ui: &'a Ui, start: &str) -> egui_kittest::Node<'a> {
    let mut rows = ui.get_all_by_role(Role::ListBoxOption);
    let label = |r: &egui_kittest::Node<'_>| r.accesskit_node().label();
    rows.find(|r| label(r).is_some_and(|l| l.starts_with(start)))
        .unwrap()
}

/// The map itself.
fn map(ui: &Ui) -> egui::Rect {
    ui.get_by_label_contains("Map of the sizes").rect()
}

fn is_open(ui: &Ui) -> bool {
    has(ui, "Show in the file list")
}

#[test]
fn the_largest_come_first_with_size_and_share() {
    let dir = temp();
    let ui = scanned(dir.path(), USUAL);
    let root = dir.path().file_name().unwrap().to_string_lossy();
    assert_eq!(
        rows(&ui),
        [
            format!("videos: 600 KB, 60% of {root}"),
            format!("work: 300 KB, 30% of {root}"),
            format!("photo.jpg: 100 KB, 10% of {root}"),
        ]
    );
    assert!(has(&ui, "0.97 MB in 4 files, 3 folders"), "the whole");
}

#[test]
fn a_click_on_the_map_goes_in_and_up_leads_out() {
    let dir = temp();
    let mut ui = scanned(dir.path(), USUAL);
    let map = map(&ui);
    // The largest one is always at the top left, its name in the corner.
    let corner = map.min + vec2(20.0, 8.0);
    ui.event(Event::PointerMoved(corner));
    ui.run_steps(3);
    assert!(
        ui.query_all_by_label_contains("videos: 600 KB").count() > 1,
        "in the list and below the map"
    );
    click_at(&mut ui, corner, PointerButton::Primary);
    assert_eq!(
        rows(&ui),
        [
            "film.mp4: 400 KB, 66% of videos",
            "old: 200 KB, 33% of videos",
        ]
    );
    // A click on a file only selects it.
    click_at(&mut ui, map.min + vec2(20.0, 30.0), PointerButton::Primary);
    assert_eq!(rows(&ui).len(), 2);
    let selected = ui.query_all_by_role(Role::ListBoxOption);
    let selected = selected.filter(|r| r.accesskit_node().toggled() == Some(Toggled::True));
    assert_eq!(selected.count(), 1);

    click(&mut ui, "Up");
    assert_eq!(rows(&ui).len(), 3);
    press(&mut ui, Key::Backspace);
    assert_eq!(rows(&ui).len(), 3, "already at the top");
}

#[test]
fn a_file_deep_on_the_map_is_named_when_selected() {
    let dir = temp();
    let film = dir.path().join("videos/film.mp4");
    let mut ui = scanned(dir.path(), USUAL);
    let map = map(&ui);
    // In the block of "videos", below its name.
    click_at(&mut ui, map.min + vec2(30.0, 40.0), PointerButton::Primary);
    ui.event(Event::PointerMoved(Pos2::new(1.0, 1.0)));
    ui.run_steps(3);
    assert_eq!(rows(&ui).len(), 3, "still the same folder");
    assert!(has(&ui, "film.mp4: 400 KB, 40% of"));
    click(&mut ui, RECYCLE);
    assert!(has(&ui, "\"film.mp4\""), "the question names it");
    click(&mut ui, RECYCLE);
    wait(&mut ui, "the smaller sum", |ui| {
        has(ui, "videos: 200 KB, 33%")
    });
    assert!(!film.exists());
}

#[test]
fn everything_works_with_the_keyboard() {
    let dir = temp();
    let mut ui = scanned(dir.path(), USUAL);
    press(&mut ui, Key::ArrowDown);
    press(&mut ui, Key::Enter);
    press(&mut ui, Key::End);
    press(&mut ui, Key::Enter);
    assert_eq!(rows(&ui), ["clip.mp4: 200 KB, 100% of old"]);
    press(&mut ui, Key::Backspace);
    assert_eq!(rows(&ui).len(), 2);
    // The folder one comes from is selected, so Enter goes back in.
    press(&mut ui, Key::Enter);
    assert_eq!(rows(&ui).len(), 1);
    press(&mut ui, Key::Backspace);
    press(&mut ui, Key::Backspace);
    assert_eq!(rows(&ui).len(), 3);
    press(&mut ui, Key::Escape);
    assert!(!is_open(&ui));
}

#[test]
fn an_item_is_shown_in_the_file_list() {
    let dir = temp();
    let mut ui = scanned(dir.path(), USUAL);
    press(&mut ui, Key::Home);
    press(&mut ui, Key::Enter);
    press(&mut ui, Key::ArrowDown);
    click(&mut ui, "Show in the file list");
    assert!(!is_open(&ui));
    wait(&mut ui, "the file", |ui| {
        let pane = app(ui).pane();
        let selected = pane.single_selected();
        *pane.location() == Location::Folder(dir.path().join("videos"))
            && selected.is_some_and(|(_, e)| *e.name == *"film.mp4")
    });

    // Without a selection it is the folder on the map.
    let mut ui = scanned(dir.path(), USUAL);
    press(&mut ui, Key::Home);
    press(&mut ui, Key::Enter);
    click(&mut ui, "Show in the file list");
    let there = Location::Folder(dir.path().join("videos"));
    assert_eq!(*app(&ui).pane().location(), there);
}

#[test]
fn recycling_asks_and_goes_on_with_the_same_map() {
    let dir = temp();
    let film = dir.path().join("videos/film.mp4");
    let mut ui = scanned(dir.path(), USUAL);
    press(&mut ui, Key::Home);
    press(&mut ui, Key::Enter);
    press(&mut ui, Key::Home);
    // Comes later than the scan: only a new one would find it.
    write(&dir.path().join("videos/later.mp4"), 1024);

    press(&mut ui, Key::Delete);
    assert!(has(&ui, "Cancel"), "a question");
    press(&mut ui, Key::Escape);
    assert!(is_open(&ui) && film.exists());
    assert_eq!(rows(&ui).len(), 2);

    click(&mut ui, RECYCLE);
    assert!(!is_open(&ui) && film.exists());
    // The button of the question.
    click(&mut ui, RECYCLE);
    wait(&mut ui, "the map without the film", |ui| {
        is_open(ui) && rows(ui) == ["old: 200 KB, 100% of videos"]
    });
    assert!(!film.exists());
    click(&mut ui, "Up");
    let all = rows(&ui);
    assert!(all[0].starts_with("work: 300 KB, 50%"), "{all:?}");
    assert!(all[1].starts_with("videos: 200 KB, 33%"), "{all:?}");

    // Refresh finds what has come since.
    click(&mut ui, "Refresh");
    wait(&mut ui, "the new file", |ui| {
        rows(ui).iter().any(|r| r.starts_with("videos: 201 KB"))
    });
}

#[test]
fn the_folder_on_the_map_may_be_deleted_too() {
    let dir = temp();
    let mut ui = scanned(dir.path(), USUAL);
    press(&mut ui, Key::Home);
    press(&mut ui, Key::Enter);
    std::fs::remove_dir_all(dir.path().join("videos")).unwrap();
    click(&mut ui, "Refresh");
    wait(&mut ui, "the folder above", |ui| {
        rows(ui)
            .first()
            .is_some_and(|r| r.starts_with("work: 300 KB, 75%"))
    });
    assert_eq!(rows(&ui).len(), 2);

    std::fs::remove_dir_all(dir.path().join("work")).unwrap();
    std::fs::remove_file(dir.path().join("photo.jpg")).unwrap();
    click(&mut ui, "Refresh");
    wait(&mut ui, "an empty map", |ui| rows(ui).is_empty());
    assert!(has(&ui, "0 bytes in 0 files"));
}

#[test]
fn the_menu_is_about_the_item_that_was_clicked() {
    let dir = temp();
    let mut ui = scanned(dir.path(), USUAL);
    let row = row(&ui, "work: 300 KB").rect().center();
    click_at(&mut ui, row, PointerButton::Secondary);
    click(&mut ui, "Look inside");
    assert_eq!(rows(&ui), ["report.docx: 300 KB, 100% of work"]);
}

#[test]
fn without_a_folder_a_drive_is_chosen() {
    let mut ui = open(None, USUAL);
    assert!(has(&ui, "Which drive do you want to look at?"));
    // Not started here: that would read the drives of the computer.
    press(&mut ui, Key::Escape);
    assert!(!has(&ui, "Which drive do you want to look at?"));

    let dir = temp();
    let mut ui = scanned(dir.path(), USUAL);
    click(&mut ui, "Choose a drive");
    assert!(rows(&ui).is_empty());
    click(&mut ui, "Back");
    assert_eq!(rows(&ui).len(), 3);
}

#[test]
fn it_fits_into_small_windows_and_high_zoom() {
    let dir = temp();
    for (size, zoom) in [
        (vec2(560.0, 360.0), 1.0),
        (vec2(1120.0, 720.0), 2.0),
        (vec2(400.0, 700.0), 1.0),
        (vec2(1900.0, 1200.0), 1.0),
        (vec2(120.0, 90.0), 1.0),
    ] {
        let mut ui = open(Some(dir.path()), size);
        ui.ctx.set_zoom_factor(zoom);
        ui.run_steps(4);
        if size.x < 200.0 {
            // Only has to survive.
            continue;
        }
        complete(&mut ui);
        let screen = ui.ctx.content_rect();
        assert_eq!(screen.width(), size.x / zoom);
        let map = map(&ui);
        let list = ui.get_by_role(Role::ListBox).rect();
        let mut last = map.bottom().max(list.bottom());
        assert!(screen.contains_rect(map) && screen.contains_rect(list));
        assert!(map.width() >= 100.0 && map.height() >= 50.0, "{map:?}");
        assert!(!map.shrink(0.5).intersects(list), "{map:?} {list:?}");
        for label in ["Show in the file list", RECYCLE, "Close"] {
            let button = button(&ui, label).rect();
            assert!(screen.contains_rect(button), "{label} {size:?} {button:?}");
            assert!(button.top() >= last, "{label} {size:?}");
        }
        last = map.top();
        assert!(button(&ui, "Up").rect().bottom() <= last);
        // Everything that is found can be reached.
        press(&mut ui, Key::End);
        assert!(
            rows(&ui).iter().any(|r| r.starts_with("photo.jpg")),
            "{size:?}"
        );
    }
}

#[test]
fn many_items_are_drawn_quickly() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..3000u64 {
        write(&dir.path().join(format!("folder {i}/file")), 1 + i * 100);
    }
    let mut ui = scanned(dir.path(), USUAL);
    assert!(rows(&ui).len() < 40, "only what can be seen");
    press(&mut ui, Key::End);
    assert!(rows(&ui).last().unwrap().starts_with("folder 0: 1 byte"));
    // Nothing happens, nothing is drawn.
    // (Once the window has seen the folder that was just made, which takes a moment.)
    let start = Instant::now();
    loop {
        ui.run_steps(30);
        let output = ui.output().viewport_output.values().next().unwrap();
        if output.repaint_delay > Duration::from_millis(400) {
            break;
        }
        let causes = ui.ctx.repaint_causes();
        assert!(start.elapsed() < Duration::from_secs(20), "{causes:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let start = Instant::now();
    let count = 50;
    ui.run_steps(count);
    let each = start.elapsed() / count as u32;
    // Far from what a release build needs; it would be seconds if everything were laid out each time.
    assert!(each < Duration::from_millis(150), "{each:?}");
}

#[test]
fn closing_stops_the_scan() {
    let dir = temp();
    let mut ui = open(Some(dir.path()), USUAL);
    press(&mut ui, Key::Escape);
    assert!(!is_open(&ui));
    assert!(!has(&ui, LIST));
    ui.run_steps(5);
}
