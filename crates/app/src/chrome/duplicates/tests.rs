//! With temporary folders, and a stand-in for the engine that deletes.
use super::*;
use crate::panes::Engine;
use eframe::egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fx_core::Location;
use fx_core::ops::{OpHandle, OpOutcome, OpRequest};
use parking_lot::Mutex;
use std::time::{Instant, SystemTime};

type Window = Harness<'static, Option<App>>;
type Requests = Arc<Mutex<Vec<OpRequest>>>;

struct Test {
    ui: Window,
    dir: tempfile::TempDir,
    /// What the engine was asked to do. It does nothing.
    requests: Requests,
}

const SEARCH: &str = "Search";
const DELETE: &str = if cfg!(target_os = "macos") {
    "Move to Trash"
} else {
    "Move to Recycle Bin"
};

/// `files`: name, content, days since it was changed.
fn window(files: &[(&str, &str, u64)]) -> Test {
    let dir = tempfile::tempdir().unwrap();
    for (name, content, days) in files {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content.repeat(1000)).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        let age = Duration::from_secs(days * 86_400);
        file.set_modified(SystemTime::now() - age).unwrap();
    }
    let requests = Requests::default();
    let (asked, args) = (requests.clone(), vec![dir.path().as_os_str().to_owned()]);
    let ui = Harness::builder()
        .with_size(vec2(1000.0, 700.0))
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, app: &mut Option<App>| {
                app.get_or_insert_with(|| {
                    let settings = fx_core::settings::Settings {
                        window: Some((0.0, 0.0, 1000.0, 700.0, false)),
                        ..Default::default()
                    };
                    let mut app = App::new(ui.ctx(), settings, None, 0, args.clone());
                    let asked = asked.clone();
                    let run = move |request, _, wake: fx_core::ops::Wake| {
                        asked.lock().push(request);
                        let (tx, outcome) = crossbeam_channel::bounded(1);
                        let _ = tx.send(OpOutcome::default());
                        wake();
                        OpHandle {
                            progress: Arc::default(),
                            control: Arc::default(),
                            outcome,
                        }
                    };
                    let engine = Engine {
                        run: Arc::new(run),
                        open: Arc::new(|_| Ok(())),
                    };
                    crate::panes::set_engine(&mut app, engine);
                    app
                })
                .frame(ui);
            },
            None,
        );
    let mut test = Test { ui, dir, requests };
    test.ui.run_steps(3);
    test.open();
    test
}

impl Test {
    fn open(&mut self) {
        let app = self.ui.state_mut().as_mut().unwrap();
        app.push(Action::ShowTool(crate::action::ToolKind::Duplicates));
        self.ui.run_steps(4);
    }
    /// The dialog comes after everything else, some of which has the same names.
    fn node<'a>(&'a self, label: &'a str) -> egui_kittest::Node<'a> {
        self.ui.get_all_by_label(label).last().unwrap()
    }
    fn click(&mut self, label: &str) {
        self.node(label).click();
        self.ui.run_steps(3);
    }
    fn wait(&mut self, label: &str) {
        let start = Instant::now();
        while self.ui.query_by_label_contains(label).is_none() {
            assert!(start.elapsed().as_secs() < 20, "no \"{label}\"");
            std::thread::sleep(Duration::from_millis(5));
            self.ui.run_steps(2);
        }
        // The dialog moves into the middle once its new size is known.
        self.ui.run_steps(4);
    }
    fn search(&mut self) {
        self.click(SEARCH);
        self.wait("can be freed");
        self.wait("looked at");
    }
    fn mark(&self, name: &str) -> String {
        let path = self.dir.path().join(name);
        let (folder, name) = (path.parent().unwrap(), path.file_name().unwrap());
        let name = name.to_str().unwrap();
        format!("Delete {name} in {}", folder.display())
    }
    fn delete(&mut self) {
        self.click(DELETE);
        self.wait("At least one file");
        self.click(DELETE);
    }
    fn is_open(&self) -> bool {
        self.ui.state().as_ref().unwrap().chrome.dialogs.is_open()
    }
    fn wait_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !done(self) {
            assert!(start.elapsed().as_secs() < 20, "{what}");
            std::thread::sleep(Duration::from_millis(5));
            self.ui.run_steps(2);
        }
    }
    /// Names of the files that the engine was asked to put into the Recycle Bin, sorted.
    fn deleted(&self) -> Vec<String> {
        let mut out = Vec::new();
        for request in self.requests.lock().iter() {
            let OpRequest::Delete {
                paths,
                permanent: false,
            } = request
            else {
                panic!("{request:?}");
            };
            for path in paths {
                let name = path.strip_prefix(self.dir.path()).unwrap();
                out.push(name.to_str().unwrap().replace('\\', "/"));
            }
        }
        out.sort();
        out
    }
    fn press(&mut self, key: Key) {
        self.ui.key_press_modifiers(Modifiers::NONE, key);
        self.ui.run_steps(3);
    }
}

const FILES: [(&str, &str, u64); 6] = [
    ("a.txt", "one text", 3),
    ("b/a copy.txt", "one text", 1),
    ("b/Копие.txt", "one text", 9),
    ("x.txt", "another", 2),
    ("y.txt", "another", 1),
    ("z.txt", "unlike all", 1),
];

#[test]
fn selected_files_go_to_the_recycle_bin() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    t.wait("3 files selected");
    t.delete();
    t.wait_until("closes, as nothing is left", |t| !t.is_open());
    t.ui.run_steps(3);
    assert_eq!(t.deleted(), ["a.txt", "b/Копие.txt", "x.txt"]);
}

#[test]
fn one_file_of_each_group_cannot_be_selected() {
    let mut t = window(&FILES);
    t.search();
    for name in ["x.txt", "y.txt"] {
        t.click(&t.mark(name));
    }
    t.wait("1 file selected");
    t.click(DELETE);
    t.wait("At least one file");
    t.press(Key::Escape);
    t.wait("1 file selected");
    let last = t.mark("y.txt");
    assert!(t.node(&last).accesskit_node().is_disabled());
    t.delete();
    t.wait("1 file goes to");
    assert_eq!(t.deleted(), ["x.txt"]);
    // The other group is still there to choose from.
    assert!(t.is_open());
    t.wait("3 equal files");
    t.click("Close");
    assert!(!t.is_open());
}

#[test]
fn what_has_changed_since_stays() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    // One that was to go is different now, and one that was to stay is gone.
    std::fs::write(t.dir.path().join("a.txt"), "new text".repeat(1000)).unwrap();
    std::fs::remove_file(t.dir.path().join("y.txt")).unwrap();
    t.delete();
    t.wait("2 files stay where they are");
    assert!(
        t.ui.query_by_label_contains("It has changed since")
            .is_some()
    );
    assert!(
        t.ui.query_by_label_contains("that was to stay is gone")
            .is_some()
    );
    t.ui.run_steps(3);
    assert_eq!(t.deleted(), ["b/Копие.txt"]);
    t.click("Continue");
    assert!(!t.is_open());
}

#[test]
fn works_with_the_keyboard_and_comes_back_after_a_look() {
    let mut t = window(&FILES);
    // The button has the focus.
    t.press(Key::Enter);
    t.wait("looked at");
    t.press(Key::ArrowDown);
    t.press(Key::Space);
    t.wait("1 file selected");
    t.press(Key::End);
    t.press(Key::Space);
    t.wait("2 files selected");
    t.press(Key::Home);
    t.press(Key::ArrowUp);
    t.press(Key::Enter);
    assert!(!t.is_open());
    t.wait_until("shows the file", |t| {
        let app = t.ui.state().as_ref().unwrap();
        let selected = app.pane().selected_paths();
        selected.first().is_some_and(|p| p.ends_with("a.txt"))
    });
    let app = t.ui.state().as_ref().unwrap();
    assert!(matches!(app.pane().location(), Location::Folder(_)));
    // The results and the marks are still there.
    t.open();
    t.wait("2 files selected");
    t.click("New search");
    t.wait("Where to look");
    t.press(Key::Escape);
    assert!(!t.is_open());
    t.open();
    t.wait("Where to look");
    assert!(t.requests.lock().is_empty());
}

#[test]
fn nothing_found_and_cancelled() {
    let mut t = window(&[("a", "x", 1), ("b", "y", 1)]);
    t.click(SEARCH);
    t.wait("No duplicate files found");
    t.click("New search");
    t.click(SEARCH);
    // Escape stops the search at any moment.
    t.press(Key::Escape);
    assert!(!t.is_open());
    t.ui.event(Event::PointerGone);
    t.ui.run_steps(3);
    assert!(t.requests.lock().is_empty());
}

#[test]
fn a_place_has_to_be_chosen_on_the_start_page() {
    let mut t = window(&FILES);
    t.press(Key::Escape);
    let app = t.ui.state_mut().as_mut().unwrap();
    app.push(Action::Navigate(Location::ThisPc));
    t.ui.run_steps(4);
    t.open();
    assert!(t.node(SEARCH).accesskit_node().is_disabled());
}

#[test]
fn sizes_to_choose_from() {
    let all = SMALLEST.map(round_size);
    assert_eq!(all, ["1 KB", "100 KB", "1 MB", "10 MB", "100 MB"]);
}

#[test]
fn folders_of_the_system_are_refused() {
    let places = fx_shell::places::system_folders(Path::new(""));
    let progress = Progress::default();
    let cancel = fx_core::CancelToken::new();
    for root in [places[0].clone(), places[0].join("deeper")] {
        let job = SearchJob {
            cancel: &cancel,
            progress: &progress,
        };
        let outcome = search(&root, &[], Options::default(), job);
        assert!(matches!(outcome, Outcome::Refused));
    }
    // Some cloud folders are in the library of the user on macOS. This one does not exist.
    let cloud = places[0].join("no such cloud");
    let job = SearchJob {
        cancel: &cancel,
        progress: &progress,
    };
    let outcome = search(
        &cloud,
        std::slice::from_ref(&cloud),
        Options::default(),
        job,
    );
    assert!(matches!(outcome, Outcome::Found(Some(_))));
    assert_eq!(progress.files.load(Relaxed), 0);
}
