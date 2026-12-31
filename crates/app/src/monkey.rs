//! Keys, clicks, actions and changes on disk in random order, looking for crashes and for lists that show something else
//! than there is. It must never get out of its own folder: `allows` lets only harmless actions through, which rules out
//! the clipboard, other programs and other places, and the engine refuses whatever lies elsewhere.
use crate::state::{App, LoadState};
use crate::{Action, panes};
use eframe::egui::{Event, Key, Modifiers, MouseWheelUnit, PointerButton, TouchPhase, pos2, vec2};
use egui_kittest::Harness;
use fx_core::Location;
use fx_core::ops::OpRequest;
use fx_core::view::{Column, GroupBy, ViewMode};
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

thread_local! {
    /// The folder a random test on this thread must stay in.
    static CAGE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn is_inside(path: &Path) -> bool {
    CAGE.with_borrow(|cage| {
        let plain = !path.components().any(|c| c.as_os_str() == "..");
        cage.as_ref().is_some_and(|c| plain && path.starts_with(c))
    })
}

fn may_show(location: &Location) -> bool {
    match location {
        Location::Folder(f) => is_inside(f),
        Location::Search { root, .. } => root.as_ref().is_some_and(|r| is_inside(r)),
        _ => false,
    }
}

/// Everything may run in all other tests.
pub fn allows(app: &App, action: &Action) -> bool {
    if CAGE.with_borrow(Option::is_none) {
        return true;
    }
    match action {
        Action::Navigate(to) | Action::NavigateNewTab(to, _) => may_show(to),
        Action::Reveal(path) | Action::OpenPath(path) => is_inside(path),
        Action::Up => match app.pane().location() {
            Location::Folder(f) => f.parent().is_some_and(is_inside),
            _ => false,
        },
        Action::DeleteConfirmed { paths, .. } | Action::ConfirmDelete { paths, .. } => {
            paths.iter().all(|p| is_inside(p))
        }
        Action::CopyTo(to) | Action::MoveTo(to) => is_inside(to),
        Action::ConfirmPartial { then, .. } | Action::Offer { action: then, .. } => {
            allows(app, then)
        }
        Action::Back
        | Action::Forward
        | Action::HistoryJump(_)
        | Action::Refresh
        | Action::OpenSelection
        | Action::OpenSelectionNewTab
        | Action::Duplicate
        | Action::Delete
        | Action::DeletePermanently
        | Action::NewFolder
        | Action::NewFile(_)
        | Action::CreateShortcut
        | Action::Rename
        | Action::Undo
        | Action::UndoOperation(_)
        | Action::UndoConfirmed(_)
        | Action::Redo
        | Action::RunOp { .. }
        | Action::SelectAll
        | Action::SelectNone
        | Action::InvertSelection
        | Action::SetViewMode(_)
        | Action::SortBy(_)
        | Action::SetSortDescending(_)
        | Action::SetGroup(_)
        | Action::ToggleColumn(_)
        | Action::AutoSizeColumns
        | Action::SetFilter(_)
        | Action::Search(_)
        | Action::FocusPane
        | Action::SwitchPane
        | Action::ToggleDualPane
        | Action::OpFinished { .. }
        | Action::CloseTab(_)
        | Action::CloseOtherTabs(_)
        | Action::ReopenClosedTab
        | Action::ActivateTab(_)
        | Action::NextTab
        | Action::PrevTab
        | Action::MoveTab { .. }
        | Action::DuplicateTab(_)
        | Action::FocusAddress
        | Action::FocusSearch
        | Action::ShowPalette
        | Action::ShowShortcuts
        | Action::ShowBulkRename
        | Action::ConfirmUndo { .. }
        | Action::SetSidePane(_)
        | Action::ToggleSidebar
        | Action::SetTheme(_)
        | Action::ToggleShowHidden
        | Action::ToggleShowExtensions
        | Action::ToggleCheckboxes
        | Action::ToggleFolderSizes
        | Action::ToggleCompact
        | Action::Zoom(_)
        | Action::Toast { .. } => true,
        _ => false,
    }
}

/// Stops the test before anything happens to something that is not its own.
fn check(request: &OpRequest) {
    // What the stand-in has "recycled" lies in a temporary folder of its own.
    let is_recycled = |p: &Path| {
        let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
        p.starts_with(std::env::temp_dir())
            && name(p).is_some_and(|n| n.starts_with("$R"))
            && p.parent()
                .and_then(name)
                .is_some_and(|n| n.starts_with(".tmp"))
    };
    let inside = |p: &PathBuf| is_inside(p);
    let fine = match request {
        OpRequest::Copy {
            sources, dest_dir, ..
        }
        | OpRequest::Move {
            sources, dest_dir, ..
        } => sources.iter().all(inside) && inside(dest_dir),
        OpRequest::Delete { paths, .. } => {
            paths.iter().all(inside)
                && !CAGE.with_borrow(|c| paths.iter().any(|p| Some(p) == c.as_ref()))
        }
        OpRequest::Rename { renames } => renames.iter().all(|(p, _)| inside(p)),
        OpRequest::CreateFolder { parent, .. } | OpRequest::CreateFile { parent, .. } => {
            inside(parent)
        }
        OpRequest::CreateShortcuts { targets, dest_dir } => {
            targets.iter().all(inside) && inside(dest_dir)
        }
        OpRequest::Restore { items } => items.iter().all(|(p, to)| is_recycled(p) && inside(to)),
        OpRequest::MoveExact { pairs } => pairs
            .iter()
            .all(|(a, b)| (inside(a) || is_recycled(a)) && (inside(b) || is_recycled(b))),
        OpRequest::Batch(steps) => {
            steps.iter().for_each(check);
            true
        }
        OpRequest::Sync(plan) => {
            let into = plan.copies.iter().map(|c| &c.0);
            let replaced = plan.replace.iter().map(|r| &r.target.path);
            let recycled = plan.recycle.iter().map(|s| &s.path);
            plan.folders
                .iter()
                .chain(into)
                .chain(replaced)
                .chain(recycled)
                .all(inside)
        }
        OpRequest::RecycleCopies(groups) => {
            let mut copies = groups.iter().flat_map(|g| &g.remove);
            copies.all(|f| inside(&f.path))
        }
        // The stand-in does nothing about these.
        OpRequest::EmptyTrash { items, .. } => items.iter().all(|i| is_recycled(&i.path)),
        OpRequest::EmptyRecycleBin | OpRequest::Compress { .. } | OpRequest::Extract { .. } => true,
    };
    assert!(fine, "reaches out of the test folder: {request:?}");
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % sides
    }
    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.roll(from.len())]
    }
}

const NAMES: &[&str] = &[
    "a",
    "B",
    "b2",
    "b10",
    "Снимка",
    "й",
    "и\u{306}",
    "x.txt",
    "X (2).TXT",
    ".hidden",
    "no ending.",
    "日本語",
    "photo.jpg",
    "archive.tar.gz",
    "e\u{301}",
    "👍🏽.md",
    "a b  c",
    "100%",
    "{name}",
];
const KEYS: &[Key] = &[
    Key::ArrowDown,
    Key::ArrowUp,
    Key::ArrowLeft,
    Key::ArrowRight,
    Key::Home,
    Key::End,
    Key::PageUp,
    Key::PageDown,
    Key::Space,
    Key::Enter,
    Key::Backspace,
    Key::Escape,
    Key::F2,
    Key::F3,
    Key::F5,
    Key::Delete,
    Key::Tab,
    Key::A,
    Key::B,
    Key::D,
    Key::E,
    Key::F,
    Key::N,
    Key::P,
    Key::R,
    Key::T,
    Key::W,
    Key::Y,
    Key::Z,
    Key::Num1,
    Key::Num2,
    Key::Plus,
    Key::Minus,
];

fn new_name(dice: &mut Dice) -> String {
    match dice.roll(4) {
        0 => format!("{} {}", dice.pick(NAMES), dice.roll(30)),
        1 => format!("{}{}", "long name ".repeat(12), dice.roll(9)),
        _ => (*dice.pick(NAMES)).to_owned(),
    }
}

fn random_action(dice: &mut Dice, dir: &Path) -> Action {
    use Action::*;
    let modes = [
        ViewMode::Details,
        ViewMode::List,
        ViewMode::Small,
        ViewMode::Medium,
        ViewMode::Large,
    ];
    let columns = [
        Column::Name,
        Column::Size,
        Column::Modified,
        Column::Type,
        Column::Created,
        Column::Attributes,
    ];
    let groups = [
        GroupBy::None,
        GroupBy::Name,
        GroupBy::Type,
        GroupBy::Modified,
        GroupBy::Size,
    ];
    match dice.roll(46) {
        0..=3 => SetViewMode(*dice.pick(&modes)),
        4 | 5 => SortBy(*dice.pick(&columns)),
        6 => SetSortDescending(dice.roll(2) == 0),
        7 | 8 => SetGroup(*dice.pick(&groups)),
        9 => ToggleColumn(*dice.pick(&columns)),
        10 => AutoSizeColumns,
        11 | 12 => SetFilter((*dice.pick(&["", "a", "b", "И", "*.txt", "[", "\\"])).to_owned()),
        13 | 14 => {
            Search((*dice.pick(&["", "a", "x", "name:b", "size:>1", "\"", "ext:txt"])).to_owned())
        }
        15 => SelectAll,
        16 => SelectNone,
        17 => InvertSelection,
        18 => ToggleDualPane,
        19 => SwitchPane,
        20 => Back,
        21 => Forward,
        22 => Up,
        23 => Refresh,
        24 => Duplicate,
        25 => Delete,
        26 => DeletePermanently,
        27 => NewFolder,
        28 => NewFile("New.txt".into()),
        29 => Rename,
        30 | 31 => Undo,
        32 => Redo,
        33 => DuplicateTab(dice.roll(4)),
        34 => CloseTab(dice.roll(4)),
        35 => ReopenClosedTab,
        36 => ActivateTab(dice.roll(5)),
        37 => MoveTab {
            from: dice.roll(4),
            to: dice.roll(4),
        },
        38 => ToggleShowHidden,
        39 => ToggleShowExtensions,
        40 => ToggleCheckboxes,
        41 => ToggleCompact,
        42 => Zoom(*dice.pick(&[1.1, 0.9, 1.5, 0.5])),
        43 => ShowBulkRename,
        44 => ShowPalette,
        _ => Navigate(Location::Folder(dir.to_path_buf())),
    }
}

/// Another program at work in the folder.
fn change_disk(dice: &mut Dice, dir: &Path) -> String {
    assert!(is_inside(dir));
    let path = dir.join(new_name(dice));
    let other = dir.join(new_name(dice));
    match dice.roll(5) {
        0 => {
            let _ = fs::create_dir(&path);
            format!("mkdir {path:?}")
        }
        1 | 2 => {
            let _ = fs::write(&path, vec![b'x'; dice.roll(5000)]);
            format!("write {path:?}")
        }
        3 => {
            let _ = fs::rename(&path, &other);
            format!("rename {path:?} to {other:?}")
        }
        _ => {
            let _ = fs::remove_file(&path);
            format!("remove {path:?}")
        }
    }
}

/// What must be true of every list at every moment.
fn check_state(app: &App) {
    for pane in app.tabs.iter().flat_map(|t| &t.panes) {
        assert!(may_show(pane.location()), "got out: {:?}", pane.location());
        let len = pane.entries.len();
        let mut seen = vec![false; len];
        for &i in pane.view.order.iter() {
            assert!((i as usize) < len, "row {i} of {len}");
            assert!(!std::mem::replace(&mut seen[i as usize], true), "{i} twice");
        }
        for i in pane.selection.iter().chain(pane.selection.focus) {
            assert!((i as usize) < len, "selected {i} of {len}");
        }
    }
    assert!(app.active_tab < app.tabs.len());
}

fn play(seed: u64, steps: usize) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    CAGE.set(Some(root.clone()));
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    for _ in 0..40 {
        let _ = fs::write(root.join(new_name(&mut dice)), b"content");
    }
    for folder in ["sub", "папка", "sub/deeper"] {
        fs::create_dir(root.join(folder)).unwrap();
        for i in 0..dice.roll(300) {
            fs::write(root.join(folder).join(format!("{i}.txt")), b"").unwrap();
        }
    }
    let start = Location::Folder(root.clone());
    let mut h = Harness::builder()
        .with_size(vec2(1000.0, 700.0))
        .with_step_dt(1.0 / 60.0)
        .allow_missing_glyphs()
        .build_ui_state(
            move |ui, s: &mut Option<App>| {
                let app = s.get_or_insert_with(|| {
                    let mut app = App::new(ui.ctx(), Default::default(), None, 0, Vec::new());
                    let run = crate::panes::stand_in();
                    let engine = panes::Engine {
                        run: Arc::new(move |request, window, wake| {
                            check(&request);
                            run(request, window, wake)
                        }),
                        // On a worker, where nothing is really opened.
                        open: Arc::new(|_| Ok(())),
                    };
                    panes::set_engine(&mut app, engine);
                    app.tabs = vec![app.make_tab(start.clone())];
                    app
                });
                app.frame(ui);
            },
            None,
        );
    let mut said: VecDeque<String> = VecDeque::new();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let mut size = vec2(1000.0, 700.0);
        for step in 0..steps {
            let what = match dice.roll(20) {
                0..=5 => {
                    let key = *dice.pick(KEYS);
                    let modifiers = Modifiers {
                        shift: dice.roll(4) == 0,
                        ctrl: dice.roll(4) == 0,
                        alt: dice.roll(12) == 0,
                        ..Modifiers::NONE
                    };
                    let modifiers = Modifiers {
                        command: modifiers.ctrl,
                        ..modifiers
                    };
                    h.key_press_modifiers(modifiers, key);
                    format!("key {key:?} {modifiers:?}")
                }
                6 | 7 => {
                    let text = (*dice.pick(NAMES)).to_owned();
                    h.event(Event::Text(text.clone()));
                    format!("text {text:?}")
                }
                8..=11 => {
                    // Never moved while held down: a drag may leave the window.
                    let pos = pos2(
                        dice.roll(size.x as usize) as f32,
                        dice.roll(size.y as usize) as f32,
                    );
                    let modifiers = *dice.pick(&[
                        Modifiers::NONE,
                        Modifiers::NONE,
                        Modifiers::COMMAND,
                        Modifiers::SHIFT,
                    ]);
                    let times = 1 + dice.roll(2);
                    h.event(Event::PointerMoved(pos));
                    for pressed in [true, false].repeat(times) {
                        h.event(Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers,
                        });
                        if dice.roll(2) == 0 {
                            h.step();
                        }
                    }
                    format!("click {pos:?} {times} times {modifiers:?}")
                }
                12 => {
                    let delta = vec2(0.0, dice.roll(4000) as f32 - 2000.0);
                    h.event(Event::MouseWheel {
                        source: eframe::egui::MouseWheelSource::Unknown,
                        unit: MouseWheelUnit::Point,
                        delta,
                        phase: TouchPhase::Move,
                        modifiers: Modifiers::NONE,
                    });
                    format!("wheel {delta:?}")
                }
                13 => {
                    size = vec2(
                        250.0 + dice.roll(1500) as f32,
                        150.0 + dice.roll(1000) as f32,
                    );
                    h.set_size(size);
                    format!("window {size:?}")
                }
                14 | 15 => {
                    let app = h.state().as_ref().unwrap();
                    let shown = app
                        .pane()
                        .location()
                        .folder()
                        .unwrap_or(&root)
                        .to_path_buf();
                    change_disk(&mut dice, &shown)
                }
                _ => {
                    let action = random_action(&mut dice, &root);
                    let text = format!("{action:?}");
                    h.state_mut().as_mut().unwrap().push(action);
                    text
                }
            };
            if said.len() == 60 {
                said.pop_front();
            }
            said.push_back(format!("{step}: {what}"));
            for _ in 0..=dice.roll(3) {
                h.step();
            }
            check_state(h.state().as_ref().unwrap());
            if step % 100 == 99 {
                compare(&mut h);
            }
        }
        compare(&mut h);
    }));
    if let Err(e) = result {
        eprintln!("seed {seed}, before that:");
        for line in &said {
            eprintln!("  {line}");
        }
        CAGE.set(None);
        resume_unwind(e);
    }
    h.state_mut().as_mut().unwrap().shutdown();
    drop(h);
    CAGE.set(None);
}

/// When everything has calmed down, each list shows what is in its folder.
fn compare(h: &mut Harness<'static, Option<App>>) {
    let app = h.state_mut().as_mut().unwrap();
    app.settings.show_hidden = true;
    for a in [
        Action::Search(String::new()),
        Action::SetFilter(String::new()),
    ] {
        app.push(a);
    }
    let begin = Instant::now();
    let mut last = String::new();
    while begin.elapsed() < Duration::from_secs(20) {
        h.step();
        let app = h.state().as_ref().unwrap();
        check_state(app);
        let pane = app.pane();
        let Location::Folder(folder) = pane.location().clone() else {
            continue;
        };
        let shown: BTreeSet<String> = pane
            .view
            .order
            .iter()
            .map(|&i| pane.entries[i as usize].name.to_string())
            .collect();
        let there: Option<BTreeSet<String>> = fs::read_dir(&folder).ok().map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        });
        let quiet = panes::working(app) == 0 && app.actions.is_empty();
        match there {
            // Deleted by ourselves; what is shown then is not specified here.
            None => return,
            Some(there) if quiet && pane.load != LoadState::Loading && there == shown => return,
            Some(there) => {
                last = format!(
                    "{folder:?} {:?}, quiet {quiet}\nonly on disk {:?}\nonly shown {:?}",
                    pane.load,
                    there.difference(&shown).collect::<Vec<_>>(),
                    shown.difference(&there).collect::<Vec<_>>()
                );
            }
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    panic!("the list does not agree with the folder: {last}");
}

/// `FX_SEED` = which game to play, `FX_GAMES` = how many from there on, `FX_STEPS` = how long each.
#[test]
fn random_use() {
    let number = |name: &str, usual: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(usual)
    };
    let first = number("FX_SEED", 1);
    for seed in first..first + number("FX_GAMES", 2) {
        let begin = Instant::now();
        play(seed, number("FX_STEPS", 300) as usize);
        println!("game {seed}: {:?}", begin.elapsed());
    }
}
