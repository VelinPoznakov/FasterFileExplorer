//! With temporary folders, and a stand-in for the engine that deletes.
use super::*;
use crate::panes::Engine;
use eframe::egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use fx_core::Location;
use fx_core::ops::{OpControl, OpHandle, OpProgress, OpRequest};
use parking_lot::Mutex;
use std::time::{Instant, SystemTime};

type Window = Harness<'static, Option<App>>;
type Requests = Arc<Mutex<Vec<Request>>>;

/// Something that the engine was asked to do, and that goes on until the test ends it.
struct Request {
    what: OpRequest,
    control: Arc<OpControl>,
    progress: Arc<Mutex<OpProgress>>,
    end: Option<crossbeam_channel::Sender<OpOutcome>>,
}

struct Test {
    ui: Window,
    dir: tempfile::TempDir,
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
                        let (end, outcome) = crossbeam_channel::bounded(1);
                        let handle = OpHandle {
                            progress: Arc::default(),
                            control: Arc::default(),
                            outcome,
                        };
                        asked.lock().push(Request {
                            what: request,
                            control: handle.control.clone(),
                            progress: handle.progress.clone(),
                            end: Some(end),
                        });
                        wake();
                        handle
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
        while self.ui.query_all_by_label_contains(label).next().is_none() {
            if start.elapsed().as_secs() >= 20 {
                let all = self.ui.query_all_by_label_contains("");
                let shown: Vec<_> = all.filter_map(|n| n.accesskit_node().label()).collect();
                panic!("no \"{label}\" in {shown:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
            self.ui.run_steps(2);
        }
        // The dialog moves into the middle once its new size is known.
        self.ui.run_steps(4);
    }
    /// The button moves when the drives appear, and then a click misses it.
    fn begin(&mut self) {
        let mut tries = 0;
        while tries == 0 || self.ui.query_by_label("Include hidden items").is_some() {
            assert!(tries < 20, "the search does not begin");
            self.click(SEARCH);
            tries += 1;
        }
    }
    fn search(&mut self) {
        self.begin();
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
    /// The engine has been asked. It moves everything but the files with these names, for which there is an error.
    fn work(&mut self, except: &[&str]) {
        self.wait_until("the engine is asked", |t| !t.requests.lock().is_empty());
        self.wait("Comparing once more");
        let OpRequest::RecycleCopies(groups) = self.requests.lock()[0].what.clone() else {
            panic!("another request");
        };
        let mut outcome = OpOutcome::default();
        for file in groups.into_iter().flat_map(|g| g.remove) {
            if except.iter().any(|name| file.path.ends_with(name)) {
                outcome.errors.push(OpError {
                    path: file.path,
                    message: "It has changed since it was compared, or it is gone.".into(),
                });
            } else {
                outcome.records.push(OpRecord::Recycled {
                    physical: file.path.with_extension("recycled"),
                    original: file.path,
                });
            }
        }
        self.end(0, Some(outcome));
    }
    /// `None`: the engine dies.
    fn end(&mut self, request: usize, outcome: Option<OpOutcome>) {
        let end = self.requests.lock()[request].end.take().unwrap();
        if let Some(outcome) = outcome {
            end.send(outcome).unwrap();
        }
        drop(end);
        self.ui.run_steps(4);
    }
    fn app(&mut self) -> &mut App {
        self.ui.state_mut().as_mut().unwrap()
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
    /// Names of the files that were to go, sorted. Something always stays.
    fn deleted(&self) -> Vec<String> {
        let mut out = Vec::new();
        for request in self.requests.lock().iter() {
            let OpRequest::RecycleCopies(groups) = &request.what else {
                panic!("{:?}", request.what);
            };
            assert!(groups.iter().all(|g| !g.keep.is_empty()));
            for file in groups.iter().flat_map(|g| &g.remove) {
                let name = file.path.strip_prefix(self.dir.path()).unwrap();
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
    t.work(&[]);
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
    t.work(&[]);
    t.wait("1 file has been moved");
    assert_eq!(t.deleted(), ["x.txt"]);
    // The other group is still there to choose from.
    assert!(t.is_open());
    t.wait("3 equal files");
    t.click("Close");
    assert!(!t.is_open());
}

#[test]
fn what_could_not_go_is_shown() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    t.delete();
    // Nothing leaves the list before it is known what has happened.
    t.wait("Comparing once more");
    t.requests.lock()[0].progress.lock().total = 100;
    t.ui.run_steps(3);
    t.work(&["a.txt", "x.txt"]);
    t.wait("2 files have not been moved");
    t.wait("It has changed since");
    t.wait("1 file has been moved");
    assert_eq!(t.deleted(), ["a.txt", "b/Копие.txt", "x.txt"]);
    // Nothing is left that has an equal one.
    t.click("Continue");
    assert!(!t.is_open());
}

#[test]
fn a_failed_check_is_no_success() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    t.delete();
    t.wait("Comparing once more");
    t.end(0, None);
    t.wait("because of an internal error");
    // Nobody knows what has gone, so everything is still there.
    t.wait("3 files selected");
}

#[test]
fn cancelled_while_files_are_moved() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    t.delete();
    t.wait("Comparing once more");
    t.press(Key::Escape);
    assert!(t.requests.lock()[0].control.is_cancelled());
    // It has not come to a stop yet.
    t.wait("Comparing once more");
    let original = t.dir.path().join("a.txt");
    t.end(
        0,
        Some(OpOutcome {
            records: vec![OpRecord::Recycled {
                physical: original.with_extension("recycled"),
                original,
            }],
            aborted: true,
            ..OpOutcome::default()
        }),
    );
    t.wait("2 files selected");
    t.wait("2 equal files");
}

#[test]
fn says_that_the_system_has_stopped_early() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    t.delete();
    t.wait("Comparing once more");
    let aborted = OpOutcome {
        aborted: true,
        ..OpOutcome::default()
    };
    t.end(0, Some(aborted));
    t.wait("stopped before the end");
    t.wait("3 files selected");
}

#[test]
fn deleted_for_good_is_not_moved() {
    let mut t = window(&FILES);
    t.search();
    t.click(&t.mark("x.txt"));
    t.delete();
    t.wait("Comparing once more");
    let path = t.dir.path().join("x.txt");
    let message = "It was deleted for good instead of being moved to the Recycle Bin.";
    let outcome = OpOutcome {
        records: vec![OpRecord::DeletedForever { path: path.clone() }],
        errors: vec![OpError {
            path,
            message: message.into(),
        }],
        ..OpOutcome::default()
    };
    t.end(0, Some(outcome));
    t.wait("1 file has not been moved");
    t.wait("It was deleted for good");
    t.click("Continue");
    t.wait("1 group of equal files");
    t.wait("Select the files that you do not need");
    assert!(t.app().chrome.recycled.values().all(|&bytes| bytes == 0));
}

/// It would delete the files without comparing them again.
#[test]
fn there_is_undo_but_no_redo() {
    let mut t = window(&FILES);
    t.search();
    t.click("Select all but the newest");
    t.delete();
    t.work(&[]);
    t.wait_until("closes", |t| !t.is_open());
    assert_eq!(t.app().undo.undo_label(), Some("Remove duplicates"));
    t.app().push(Action::Undo);
    t.wait_until("undo", |t| t.requests.lock().len() == 2);
    let OpRequest::Restore { items } = t.requests.lock()[1].what.clone() else {
        panic!("another request");
    };
    assert_eq!(items.len(), 3);
    let restored = |(physical, to): (PathBuf, PathBuf)| OpRecord::Restored { physical, to };
    let outcome = OpOutcome {
        records: items.into_iter().map(restored).collect(),
        ..OpOutcome::default()
    };
    t.end(1, Some(outcome));
    let app = t.app();
    assert!(app.ops.is_empty());
    assert_eq!((app.undo.undo_label(), app.undo.redo_label()), (None, None));
    app.push(Action::Redo);
    t.ui.run_steps(5);
    assert_eq!(t.requests.lock().len(), 2);
}

#[test]
fn waits_until_no_other_operation_is_running() {
    let mut t = window(&FILES);
    let other = |t: &mut Test| {
        let paths = vec![t.dir.path().join("b")];
        t.app().push(Action::DeleteConfirmed {
            paths,
            permanent: true,
        });
        t.ui.run_steps(3);
    };
    other(&mut t);
    t.begin();
    t.wait("Waiting for another operation");
    t.press(Key::Escape);
    t.wait("Where to look");
    t.begin();
    t.wait("Waiting for another operation");
    t.end(0, Some(OpOutcome::default()));
    t.wait("looked at");
    t.click("Select all but the newest");
    other(&mut t);
    t.delete();
    t.wait("Waiting for another operation");
    std::thread::sleep(Duration::from_millis(100));
    t.ui.run_steps(5);
    assert_eq!(t.requests.lock().len(), 2);
    t.end(1, Some(OpOutcome::default()));
    t.wait("Comparing once more");
    assert!(matches!(
        t.requests.lock()[2].what,
        OpRequest::RecycleCopies(_)
    ));
}

#[test]
fn nothing_can_be_removed_without_a_recycle_bin() {
    let mut files = FILES.to_vec();
    files.push(("bin-limit", "", 1));
    let mut t = window(&files);
    std::fs::write(t.dir.path().join("bin-limit"), "0").unwrap();
    t.search();
    t.wait("only shows them");
    assert!(t.ui.query_by_label("Select all but the newest").is_none());
    assert!(t.ui.query_all_by_label(DELETE).next().is_none());
    assert!(t.node(&t.mark("a.txt")).accesskit_node().is_disabled());
    t.press(Key::Space);
    t.wait("only shows them");
    // The files can still be looked at.
    t.press(Key::Enter);
    assert!(!t.is_open() && t.requests.lock().is_empty());
}

#[test]
fn no_more_than_the_recycle_bin_takes() {
    let mut t = window(&FILES);
    // Half of it is room for the two files with 8000 bytes, but not for the third one.
    std::fs::write(t.dir.path().join("bin-limit"), "33000").unwrap();
    t.search();
    t.click("Select all but the newest");
    t.wait("Select fewer");
    assert!(t.node(DELETE).accesskit_node().is_disabled());
    t.click(&t.mark("x.txt"));
    t.wait("2 files selected");
    t.delete();
    t.work(&[]);
    // What went there before counts as well.
    t.wait("2 files have been moved");
    t.click(&t.mark("x.txt"));
    t.wait("Select fewer");
    // Also in a new search.
    t.click("New search");
    t.search();
    t.click(&t.mark("x.txt"));
    t.wait("Select fewer");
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
    t.begin();
    t.wait("No duplicate files found");
    t.click("New search");
    t.begin();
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
    let trash = std::env::temp_dir().join(".Trash");
    let progress = Progress::default();
    let cancel = fx_core::CancelToken::new();
    for root in [places[0].clone(), places[0].join("deeper"), trash] {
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
    assert!(matches!(outcome, Outcome::Found(..)));
    assert_eq!(progress.files.load(Relaxed), 0);
}

#[test]
fn a_link_does_not_get_around_it() {
    let dir = tempfile::tempdir().unwrap();
    let real = real_path(dir.path()).join(".Trash");
    std::fs::create_dir_all(real.join("system")).unwrap();
    let link = dir.path().join("link");
    #[cfg(windows)]
    {
        let run = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &real])
            .output();
        assert!(run.unwrap().status.success());
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(&real, &link).unwrap();

    assert_eq!(real_path(&link), real);
    let names = by_all_names(vec![real.join("system")], &link, &real);
    assert!(names.contains(&link.join("system")), "{names:?}");
    let job = SearchJob {
        cancel: &fx_core::CancelToken::new(),
        progress: &Progress::default(),
    };
    let outcome = search(&link, &[], Options::default(), job);
    assert!(matches!(outcome, Outcome::Refused));
}
