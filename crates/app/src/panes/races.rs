//! Input that arrives at an awkward moment: while a listing streams in, or between a change on disk and its display.
//! The background work is replaced by hand-fed channels, so every order of events can be played through.
use super::loader::{Job, Load, Msg, Snapshot, Update, build};
use super::transfer::{self, Cut, Transfer};
use super::{merge, sync};
use crate::Action;
use crate::state::{App, LoadState, Pane};
use crossbeam_channel::Sender;
use eframe::egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use fx_core::ops::{OpHandle, OpOutcome, OpRecord, OpRequest};
use fx_core::{Entry, Location};
use parking_lot::Mutex;
use std::sync::Arc;

struct T {
    h: Harness<'static, Option<App>>,
    _dir: tempfile::TempDir,
}

impl T {
    /// Shows a (really existing, empty) folder.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let start = Location::Folder(dir.path().to_path_buf());
        let h = Harness::builder()
            .with_size(vec2(1000.0, 700.0))
            .with_step_dt(1.0 / 60.0)
            .allow_missing_glyphs()
            .build_ui_state(
                move |ui, s: &mut Option<App>| {
                    let app = s.get_or_insert_with(|| {
                        let mut app = App::new(ui.ctx(), Default::default(), None, 0, Vec::new());
                        app.panes.engine = super::fake::engine();
                        app.tabs = vec![app.make_tab(start.clone())];
                        app
                    });
                    app.frame(ui);
                },
                None,
            );
        let mut t = Self { h, _dir: dir };
        for _ in 0..2000 {
            t.h.step();
            if t.pane().load == LoadState::Ready && t.pane().inner.job.is_none() {
                return t;
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        panic!("folder did not load");
    }
    fn app(&mut self) -> &mut App {
        self.h.state_mut().as_mut().unwrap()
    }
    fn pane(&mut self) -> &mut Pane {
        self.app().pane_mut()
    }
    fn load(&mut self) -> Sender<Msg> {
        let (load, tx) = Load::manual();
        self.pane().inner.load = Some(load);
        self.pane().load = LoadState::Loading;
        tx
    }
    fn snapshot(&mut self, tx: &Sender<Msg>, names: &[&str]) {
        let entries = list(names);
        let spec = self.spec();
        let view = build(&entries, &spec);
        let entries = Arc::new(entries);
        assert!(
            tx.send(Msg::Snapshot(Snapshot {
                entries,
                view,
                spec
            }))
            .is_ok()
        );
        self.h.run_steps(2);
    }
    fn done(&mut self, tx: &Sender<Msg>) {
        assert!(
            tx.send(Msg::Done {
                last: None,
                result: Ok(()),
                found: Default::default()
            })
            .is_ok()
        );
        self.h.run_steps(2);
    }
    fn spec(&mut self) -> fx_core::view::ViewSpec {
        let app = self.app();
        sync::spec_for(&app.settings, app.pane())
    }
    /// A finished listing.
    fn listed(names: &[&str]) -> Self {
        let mut t = Self::new();
        let tx = t.load();
        t.snapshot(&tx, names);
        t.done(&tx);
        t
    }
    /// The folder now contains exactly these items.
    fn changed(&mut self, names: &[&str]) {
        let (entries, map) = merge::all(&self.pane().entries.clone(), list(names)).unwrap();
        let spec = self.spec();
        let view = build(&entries, &spec);
        let (job, tx) = Job::manual();
        self.pane().inner.job = Some(job);
        let entries = Some((Arc::new(entries), map));
        assert!(
            tx.send(Update {
                entries,
                view,
                spec,
                fail: None,
                watcher: None,
                gone: Vec::new(),
            })
            .is_ok()
        );
        self.h.run_steps(2);
    }
    fn act(&mut self, a: Action) {
        self.app().push(a);
        self.h.run_steps(2);
    }
    fn names(&mut self, only: impl Fn(&Pane, u32) -> bool) -> Vec<String> {
        let p = self.pane();
        let wanted = p.view.order.iter().filter(|&&i| only(p, i));
        wanted
            .map(|&i| p.entries[i as usize].name.to_string())
            .collect()
    }
    fn selected(&mut self) -> Vec<String> {
        self.names(|p, i| p.selection.contains(i))
    }
    fn focus(&mut self) -> Vec<String> {
        self.names(|p, i| p.selection.focus == Some(i))
    }
    /// Centre of the icon in a row of the Details view.
    fn row(&mut self, name: &str) -> Pos2 {
        let body = self.pane().inner.body.unwrap();
        let all = self.names(|_, _| true);
        let row = all.iter().position(|n| n == name).unwrap() as f32;
        let height = self.app().chrome.theme.row_height;
        pos2(body.left() + 20.0, body.top() + (row + 0.5) * height)
    }
    fn button(&mut self, pos: Pos2, pressed: bool) {
        self.h.event(Event::PointerMoved(pos));
        let (button, modifiers) = (PointerButton::Primary, Modifiers::NONE);
        self.h.event(Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers,
        });
        self.h.step();
    }
}

fn list(names: &[&str]) -> Vec<Entry> {
    names
        .iter()
        .map(|n| Entry::new(n.as_ref(), 0, 1, 1, 1))
        .collect()
}

#[test]
fn select_all_covers_what_is_still_coming() {
    let mut t = T::new();
    let tx = t.load();
    t.act(Action::SelectAll);
    assert!(t.selected().is_empty());
    t.snapshot(&tx, &["b"]);
    assert_eq!(t.selected(), ["b"]);
    t.snapshot(&tx, &["b", "c", "a"]);
    t.done(&tx);
    assert_eq!(t.selected(), ["a", "b", "c"]);
    // A folder that arrives as a whole is never seen half-way.
    let tx = t.load();
    t.act(Action::SelectAll);
    let entries = list(&["x", "y"]);
    let spec = t.spec();
    let view = build(&entries, &spec);
    let entries = Arc::new(entries);
    let last = Some(Snapshot {
        entries,
        view,
        spec,
    });
    let (result, found) = (Ok(()), Default::default());
    let end = Msg::Done {
        last,
        result,
        found,
    };
    assert!(tx.send(end).is_ok());
    t.h.run_steps(2);
    assert_eq!(t.selected(), ["x", "y"]);
}

#[test]
fn another_selection_replaces_select_all() {
    let mut t = T::new();
    let tx = t.load();
    t.snapshot(&tx, &["a", "b"]);
    t.act(Action::SelectAll);
    let at = t.row("b");
    t.button(at, true);
    t.button(at, false);
    t.snapshot(&tx, &["a", "b", "c"]);
    t.done(&tx);
    assert_eq!(t.selected(), ["b"]);
}

/// Everything selected in a list that goes on growing, then an action.
fn act_on_growing_list(action: Action) -> (T, Arc<Mutex<Vec<OpRequest>>>, Sender<Msg>) {
    let mut t = T::new();
    let (seen, running) = slow_engine(&mut t);
    // The operation never ends.
    std::mem::forget(running);
    let tx = t.load();
    t.snapshot(&tx, &["a", "b"]);
    t.act(Action::SelectAll);
    t.act(action);
    // Found much later.
    t.snapshot(&tx, &["a", "b", "never seen"]);
    t.done(&tx);
    t.h.run_steps(5);
    (t, seen, tx)
}

#[test]
fn deleting_from_a_growing_list_asks_and_takes_only_what_was_listed() {
    let (mut t, seen, _tx) = act_on_growing_list(Action::Delete);
    assert!(seen.lock().is_empty(), "nothing without a clear yes");
    t.h.get_by_label("Delete the 2 items found so far?");
    // Enter means no.
    t.h.key_press(Key::Enter);
    t.h.run_steps(5);
    assert!(seen.lock().is_empty() && !crate::chrome::dialog_open(t.app()));

    let (mut t, seen, _tx) = act_on_growing_list(Action::Delete);
    t.h.get_by_label("Delete 2 items").click();
    t.h.run_steps(5);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let paths = vec![dir.join("a"), dir.join("b")];
    let permanent = false;
    assert_eq!(*seen.lock(), [OpRequest::Delete { paths, permanent }]);
}

#[test]
fn moving_from_a_growing_list_takes_only_what_was_listed() {
    let dest = tempfile::tempdir().unwrap();
    let to = dest.path().to_path_buf();
    let (mut t, seen, _tx) = act_on_growing_list(Action::MoveTo(to.clone()));
    assert!(seen.lock().is_empty());
    t.h.get_by_label("Move 2 items").click();
    t.h.run_steps(5);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let expected = OpRequest::Move {
        sources: vec![dir.join("a"), dir.join("b")],
        dest_dir: to,
        keep_both: false,
    };
    assert_eq!(*seen.lock(), [expected]);
}

#[test]
fn harmless_actions_on_a_growing_list_run_at_once_with_a_hint() {
    let dest = tempfile::tempdir().unwrap();
    let to = dest.path().to_path_buf();
    let (t, seen, _tx) = act_on_growing_list(Action::CopyTo(to));
    let sources = match seen.lock().as_slice() {
        [OpRequest::Copy { sources, .. }] => sources.len(),
        other => panic!("{other:?}"),
    };
    assert_eq!(sources, 2);
    let hint = "The list is still growing. Only the 2 items found so far are included.";
    t.h.get_by_label(hint);
}

#[test]
fn selection_focus_and_type_ahead_survive_loading() {
    let mut t = T::new();
    let tx = t.load();
    t.snapshot(&tx, &["m", "n"]);
    t.h.event(Event::Text("n".into()));
    t.h.step();
    assert_eq!(t.selected(), ["n"]);
    t.snapshot(&tx, &["m", "n", "a", "z", "nz"]);
    assert_eq!(
        (t.selected(), t.focus()),
        (vec!["n".into()], vec!["n".into()])
    );
    t.h.event(Event::Text("z".into()));
    t.h.step();
    assert_eq!(
        t.selected(),
        ["nz"],
        "goes on with the letters typed before"
    );
    t.done(&tx);
    assert_eq!(t.selected(), ["nz"]);
}

#[test]
fn clicks_belong_to_the_item_that_was_pressed() {
    let mut t = T::listed(&["b", "c"]);
    t.act(Action::SelectAll);
    let at = t.row("c");
    t.button(at, true);
    t.changed(&["a", "b", "c"]);
    t.button(at, false);
    assert_eq!(t.selected(), ["c"], "\"b\" is under the pointer now");
    // The second click hits another item: not a double click.
    t.changed(&["a", "aa", "b", "c"]);
    t.button(at, true);
    t.button(at, false);
    assert_eq!(t.selected(), ["aa"]);
    let start = t.pane().location().clone();
    t.h.run_steps(3);
    assert_eq!(*t.pane().location(), start);
}

#[test]
fn marquee_goes_on_during_changes() {
    let mut t = T::listed(&["b", "c", "d"]);
    let from = t.row("d") + vec2(400.0, 0.0);
    let to = t.row("c") + vec2(300.0, 0.0);
    t.button(from, true);
    t.h.event(Event::PointerMoved(to));
    t.h.step();
    assert_eq!(t.selected(), ["c", "d"]);
    t.changed(&["b", "c", "d", "e"]);
    assert!(t.pane().inner.marquee.is_some());
    assert_eq!(t.selected(), ["c", "d"]);
    t.button(to, false);
    assert_eq!(t.selected(), ["c", "d"]);
}

#[test]
fn rename_box_follows_its_item() {
    let mut t = T::listed(&["b", "c"]);
    t.act(Action::SelectAll);
    t.act(Action::SelectNone);
    let at = t.row("c");
    t.button(at, true);
    t.button(at, false);
    t.act(Action::Rename);
    t.h.event(Event::Text("typed".into()));
    t.h.step();
    t.changed(&["a", "b", "c"]);
    let p = t.pane();
    let idx = p.inner.rename.as_ref().expect("still open").idx;
    assert_eq!(&*p.entries[idx as usize].name, "c");
    // Its item vanishes: there is nothing left to rename.
    t.changed(&["a", "b"]);
    assert!(t.pane().inner.rename.is_none());
    assert_eq!(t.focus(), ["b"], "the neighbour takes over");
}

#[test]
fn renamed_items_stay_selected_in_every_order_of_events() {
    let key = |n: &str| std::ffi::OsString::from(n);
    let steps: [&[&[&str]]; 3] = [
        &[&["a", "new"]],
        // The old name vanishes before the new one is noticed, or the other way round.
        &[&["a"], &["a", "new"]],
        &[&["a", "old", "new"], &["a", "new"]],
    ];
    for order in steps {
        let mut t = T::listed(&["a", "old"]);
        t.h.key_press(Key::End);
        t.h.run_steps(2);
        assert_eq!(t.selected(), ["old"]);
        super::rename::expect(t.pane(), key("old"), key("new"));
        for names in order {
            t.changed(names);
        }
        assert_eq!(
            (t.selected(), t.focus()),
            (vec!["new".into()], vec!["new".into()]),
            "{order:?}"
        );
    }
}

#[test]
fn view_stays_put_while_items_arrive_above() {
    let mut t = T::new();
    let tx = t.load();
    let names: Vec<String> = (0..200).map(|i| format!("n{i:03}")).collect();
    let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
    t.snapshot(&tx, &names);
    t.pane().inner.scroll_to = Some((0.0, 1000.0));
    t.h.run_steps(3);
    let top = |t: &mut T| {
        let (idx, delta) = t.pane().inner.top.unwrap();
        (
            t.pane().entries[idx as usize].name.to_string(),
            delta.round(),
        )
    };
    let before = top(&mut t);
    names.extend(["a1", "a2", "a3"]);
    t.snapshot(&tx, &names);
    t.done(&tx);
    assert_eq!(top(&mut t), before);
}

#[test]
fn big_background_lists_are_set_aside_and_come_back() {
    let mut t = T::new();
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    for i in 0..5200 {
        std::fs::write(dir.join(format!("f{i:04}")), "").unwrap();
    }
    let loaded = |t: &mut T| {
        for _ in 0..3000 {
            t.h.step();
            let p = t.pane();
            if p.view.order.len() == 5200 && p.inner.load.is_none() && p.inner.job.is_none() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        panic!("not loaded: {}", t.pane().view.order.len());
    };
    loaded(&mut t);
    for all in [false, true] {
        t.act(if all {
            Action::SelectAll
        } else {
            Action::SelectNone
        });
        let some = t.pane().view.order[3000];
        t.pane().selection.toggle(some);
        t.pane().inner.scroll_to = Some((0.0, 50_000.0));
        t.h.run_steps(3);
        let (count, offset) = (t.pane().selection.len(), t.pane().inner.offset);
        t.act(Action::NavigateNewTab(Location::ThisPc, true));
        t.h.run_steps(3);
        let quiet = |t: &mut T| t.app().tabs[0].panes[0].inner.job.is_none();
        while !quiet(&mut t) {
            t.h.step();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let pane = &mut t.app().tabs[0].panes[0];
        assert!(!pane.inner.visible);
        sync::set_aside(pane);
        assert!(pane.entries.is_empty());
        t.app().tabs.truncate(1);
        t.app().active_tab = 0;
        loaded(&mut t);
        t.h.run_steps(3);
        assert_eq!(
            (t.pane().selection.len(), t.pane().inner.offset),
            (count, offset)
        );
        let picked = t.names(|p, i| p.selection.contains(i) != all);
        assert_eq!(picked, ["f3000"]);
    }
}

#[test]
fn hidden_tabs_stay_quiet() {
    let mut t = T::listed(&["a"]);
    t.act(Action::NavigateNewTab(Location::ThisPc, true));
    let ctx = t.h.ctx.clone();
    let pane = &t.app().tabs[0].panes[0];
    assert!(pane.inner.watcher.0.is_none() && pane.inner.load.is_none());
    let wake = super::util::pane_wake(&ctx, &pane.inner.hidden);
    // Icons loading elsewhere may ask for a repaint at any time, hence several attempts.
    let quiet = (0..200).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(5));
        let settled = t.h.run_ok().is_some();
        wake();
        settled && !ctx.has_requested_repaint()
    });
    assert!(quiet);
}

#[test]
fn scroll_position_is_restored_when_the_list_has_just_grown() {
    let mut t = T::listed(&["a", "b"]);
    let names: Vec<String> = (0..2000).map(|i| format!("n{i:04}")).collect();
    let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
    names.extend(["a", "b"]);
    t.pane().inner.scroll_to = Some((0.0, 30_000.0));
    t.changed(&names);
    t.h.run_steps(10);
    assert_eq!(t.pane().inner.offset, (0.0, 30_000.0));
}

#[test]
fn finished_renames_are_forgotten() {
    let key = |n: &str| std::ffi::OsString::from(n);
    let mut t = T::listed(&["a", "old"]);
    super::rename::expect(t.pane(), key("old"), key("new"));
    super::rename::settle(t.pane());
    super::rename::reading(t.pane());
    t.changed(&["a", "new"]);
    // Later, unrelated: an "old" appears again, is selected and disappears.
    t.changed(&["a", "new", "old"]);
    t.h.key_press(Key::End);
    t.h.run_steps(2);
    assert_eq!(t.selected(), ["old"]);
    t.changed(&["a", "new"]);
    assert!(
        t.selected().is_empty(),
        "\"new\" must not be selected for deletion by surprise"
    );
}

/// An engine whose operations end when the test says so. Returns the requests seen and the way to end them.
fn slow_engine(t: &mut T) -> (Arc<Mutex<Vec<OpRequest>>>, Sender<OpOutcome>) {
    let (tx, outcome) = crossbeam_channel::unbounded();
    let seen: Arc<Mutex<Vec<OpRequest>>> = Arc::default();
    let log = seen.clone();
    t.app().panes.engine.run = Arc::new(move |request, _, _| {
        log.lock().push(request);
        OpHandle {
            progress: Arc::default(),
            control: Arc::default(),
            outcome: outcome.clone(),
        }
    });
    (seen, tx)
}

/// "mine" is there; a copy of "report" into the same folder is running and its file is listed already.
fn copying() -> (T, Arc<Mutex<Vec<OpRequest>>>, impl Fn()) {
    let mut t = T::listed(&["mine"]);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let at = t.row("mine");
    t.button(at, true);
    t.button(at, false);
    t.h.run_steps(3);
    let (seen, tx) = slow_engine(&mut t);
    let source = std::path::PathBuf::from(r"C:\elsewhere\report");
    let request = OpRequest::Copy {
        sources: vec![source.clone()],
        dest_dir: dir.clone(),
        keep_both: false,
    };
    t.act(Action::RunOp {
        label: "Copy report".into(),
        request,
    });
    // Really there, because the folder is looked at again in the end.
    for name in ["mine", "report"] {
        std::fs::write(dir.join(name), "").unwrap();
    }
    t.changed(&["mine", "report"]);
    let finish = move || {
        let to = dir.join("report");
        let copied = OpRecord::Copied {
            from: source.clone(),
            to,
            replaced: false,
        };
        let outcome = OpOutcome {
            records: vec![copied],
            ..Default::default()
        };
        assert!(tx.send(outcome).is_ok());
    };
    (t, seen, finish)
}

/// Only looks at the clipboard: with another state than the current one, nothing is taken off it.
#[test]
fn files_cut_while_an_earlier_cut_is_pasted_stay_cut() {
    let mut t = T::listed(&["mine"]);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let (seen, tx) = slow_engine(&mut t);
    let source = std::env::temp_dir().join("elsewhere").join("report");
    let now = fx_shell::clipboard::sequence();
    let earlier = Transfer::Move {
        cut: Some(now.wrapping_sub(1)),
    };
    transfer::transfer(t.app(), vec![source.clone()], dir.clone(), earlier);
    t.h.run_steps(2);
    assert_eq!(seen.lock().len(), 1);
    let mine = dir.join("mine");
    t.app().panes.cut = Some(Cut::new(std::slice::from_ref(&mine)));
    let moved = OpRecord::Moved {
        from: source,
        to: dir.join("report"),
        replaced: false,
    };
    let outcome = OpOutcome {
        records: vec![moved],
        ..Default::default()
    };
    assert!(tx.send(outcome).is_ok());
    t.h.run_steps(2);
    assert!(t.app().ops.is_empty());
    let kept = t
        .app()
        .panes
        .cut
        .as_ref()
        .is_some_and(|c| c.contains(&mine));
    // Unless somebody uses this computer meanwhile.
    assert!(kept || fx_shell::clipboard::sequence() != now);
}

fn deleted(t: &mut T, name: &str) -> OpRequest {
    let dir = t.pane().location().folder().unwrap();
    OpRequest::Delete {
        paths: vec![dir.join(name)],
        permanent: false,
    }
}

#[test]
fn finished_copy_is_selected_if_the_user_just_waits() {
    let (mut t, _, finish) = copying();
    finish();
    t.h.run_steps(3);
    assert_eq!(t.selected(), ["report"]);
}

#[test]
fn finished_copy_does_not_take_the_selection_away() {
    let (mut t, seen, finish) = copying();
    let at = t.row("mine");
    t.button(at, true);
    t.button(at, false);
    finish();
    t.h.key_press(Key::Delete);
    t.h.run_steps(3);
    assert_eq!(seen.lock().last(), Some(&deleted(&mut t, "mine")));
}

#[test]
fn a_key_acts_on_the_selection_that_was_on_screen() {
    let (mut t, seen, finish) = copying();
    // Nothing was touched since the start, so the copy will be selected; but the key comes in that very frame.
    finish();
    t.h.key_down(Key::Delete);
    t.h.step();
    assert_eq!(seen.lock().last(), Some(&deleted(&mut t, "mine")));
    // The key is still down: the next repetition must not hit the copy.
    t.h.key_down(Key::Delete);
    t.h.run_steps(3);
    assert_ne!(seen.lock().last(), Some(&deleted(&mut t, "report")));
    assert_eq!(t.selected(), ["mine"]);
}

#[test]
fn a_context_menu_keeps_its_items() {
    let (mut t, _, finish) = copying();
    let at = t.row("mine");
    let (button, modifiers) = (PointerButton::Secondary, Modifiers::NONE);
    t.h.event(Event::PointerMoved(at));
    for pressed in [true, false] {
        t.h.event(Event::PointerButton {
            pos: at,
            button,
            pressed,
            modifiers,
        });
    }
    t.h.run_steps(3);
    finish();
    t.h.run_steps(3);
    assert_eq!(t.selected(), ["mine"]);
}

#[test]
fn scrolling_or_leaving_keeps_the_selection_as_well() {
    let (mut t, _, finish) = copying();
    let mut names: Vec<String> = (0..300).map(|i| format!("n{i:03}")).collect();
    names.extend(["mine".into(), "report".into()]);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    t.changed(&names);
    let over = t.pane().inner.body.unwrap().center();
    t.h.event(Event::PointerMoved(over));
    t.h.event(Event::MouseWheel {
        unit: eframe::egui::MouseWheelUnit::Line,
        delta: vec2(0.0, -30.0),
        phase: eframe::egui::TouchPhase::Move,
        source: eframe::egui::MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
    t.h.run_steps(40);
    let offset = t.pane().inner.offset;
    assert!(offset.1 > 100.0);
    finish();
    t.h.run_steps(5);
    assert_eq!(
        (t.selected(), t.pane().inner.offset),
        (vec!["mine".into()], offset)
    );
}

#[test]
fn a_rename_box_is_not_taken_away() {
    let (mut t, _, finish) = copying();
    t.act(Action::Rename);
    finish();
    t.h.run_steps(3);
    let p = t.pane();
    let idx = p.inner.rename.as_ref().expect("still open").idx;
    assert_eq!(&*p.entries[idx as usize].name, "mine");
}

#[test]
fn an_undo_overtaken_by_another_operation_is_not_kept() {
    let mut t = T::listed(&["b"]);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let (seen, tx) = slow_engine(&mut t);
    let ended = |records| OpOutcome {
        records,
        ..Default::default()
    };
    let run = |t: &mut T, label: &str| {
        let request = OpRequest::Rename {
            renames: Vec::new(),
        };
        let label = label.to_owned();
        t.act(Action::RunOp { label, request });
    };
    run(&mut t, "older");
    let (from, to) = (dir.join("a"), dir.join("b"));
    let renamed = OpRecord::Renamed {
        from,
        to: to.clone(),
    };
    assert!(tx.send(ended(vec![renamed])).is_ok());
    t.h.run_steps(5);
    // Undo is running (or being prepared) when an operation that replaces "b" ends.
    t.act(Action::Undo);
    for _ in 0..200 {
        t.h.step();
        if seen.lock().len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(seen.lock().len(), 2);
    let from = dir.join("elsewhere");
    let replaced = OpRecord::Copied {
        from,
        to,
        replaced: true,
    };
    t.app().undo.push("newer".into(), &ended(vec![replaced]));
    let failed = OpOutcome {
        aborted: true,
        ..Default::default()
    };
    assert!(tx.send(failed).is_ok());
    t.h.run_steps(5);
    let newest = t.app().undo.pop_undo().unwrap();
    assert!(newest.barrier && newest.label == "newer");
    assert!(t.app().undo.pop_undo().is_none());
}

#[test]
fn undo_means_the_operation_that_was_the_newest_when_the_key_was_pressed() {
    let mut t = T::listed(&["b"]);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let (seen, _tx) = slow_engine(&mut t);
    let created = |name: &str| OpOutcome {
        records: vec![OpRecord::Created {
            path: dir.join(name),
        }],
        ..Default::default()
    };
    // Its state has not been noted yet, so the undo has to wait; then something else ends.
    t.app().undo.push("first".into(), &created("1"));
    t.act(Action::Undo);
    let second = t.app().undo.push("second".into(), &created("2")).unwrap();
    super::undoing::stamp(t.app(), Some(second));
    for _ in 0..30 {
        t.h.step();
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    assert!(seen.lock().is_empty());
    assert_eq!(t.app().undo.undo_id(), Some(second));
}

/// The state after "a" -> "b" is recorded in the background. If "b" -> "c" came before that, "b" would be missing, and its
/// undo would later ask about a change that never was.
#[test]
fn the_next_operation_waits_until_the_previous_one_is_recorded() {
    let mut t = T::new();
    let (seen, _running) = slow_engine(&mut t);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let rename = |name: &str| OpRequest::Rename {
        renames: vec![(dir.join(name), "c".into())],
    };
    let run = |t: &mut T, name: &str| {
        let (label, request) = ("Rename".into(), rename(name));
        t.act(Action::RunOp { label, request });
    };
    t.app()
        .panes
        .undoing
        .stamping
        .push((77, vec![dir.join("B")]));
    run(&mut t, "b");
    run(&mut t, "other");
    assert_eq!(*seen.lock(), [rename("other")], "others don't wait");
    assert_eq!(
        crate::panes::working(t.app()),
        t.app().ops.len() + 1,
        "not forgotten when closing"
    );
    super::undoing::stamped(t.app(), 77);
    assert_eq!(*seen.lock(), [rename("other"), rename("b")]);
}

/// Nothing is drawn then, but the work goes on.
#[test]
fn operations_are_completed_while_the_window_is_minimised() {
    let mut t = T::new();
    let (seen, tx) = slow_engine(&mut t);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let rename = |from: &str, to: &str| OpRequest::Rename {
        renames: vec![(dir.join(from), to.into())],
    };
    let (label, request) = ("Rename".into(), rename("a", "b"));
    t.act(Action::RunOp { label, request });
    let record = OpRecord::Renamed {
        from: dir.join("a"),
        to: dir.join("b"),
    };
    let outcome = OpOutcome {
        records: vec![record],
        ..Default::default()
    };
    tx.send(outcome).unwrap();
    let ctx = t.h.ctx.clone();
    let app = t.app();
    app.frame_unseen(&ctx);
    assert!(app.ops.is_empty() && app.undo.undo_id().is_some());
    // Begun before the first one is recorded for undo, so it has to wait for that, which happens in the background.
    let inner = Default::default();
    super::ops::start(app, "Rename".into(), rename("b", "c"), inner);
    let begin = std::time::Instant::now();
    while seen.lock().len() < 2 {
        assert!(begin.elapsed().as_secs() < 20, "still waiting");
        app.frame_unseen(&ctx);
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    // The message is not over before anybody could read it.
    assert!(matches!(
        app.actions.as_slice(),
        [Action::OpFinished { .. }]
    ));
}

/// As eframe calls the program while other windows cover this one: only `logic`. Returns what the window is told.
#[cfg(target_os = "macos")]
fn covered(t: &mut T, close: bool) -> Vec<eframe::egui::ViewportCommand> {
    use eframe::egui::{RawInput, ViewportEvent, ViewportId, ViewportInfo};
    let window = ViewportInfo {
        minimized: Some(false),
        occluded: Some(true),
        events: close.then_some(ViewportEvent::Close).into_iter().collect(),
        ..Default::default()
    };
    let input = RawInput {
        viewports: std::iter::once((ViewportId::ROOT, window)).collect(),
        ..Default::default()
    };
    let ctx = t.h.ctx.clone();
    let mut frame = eframe::Frame::_new_kittest();
    let app = t.app();
    let mut output = ctx.run_logic(&input, |ctx| eframe::App::logic(app, ctx, &mut frame));
    let commands = output.viewport_commands.remove(&ViewportId::ROOT);
    commands.unwrap_or_default()
}

#[test]
#[cfg(target_os = "macos")]
fn work_goes_on_and_is_not_cut_off_while_the_window_is_covered() {
    use eframe::egui::ViewportCommand::CancelClose;
    let mut t = T::new();
    let (_, tx) = slow_engine(&mut t);
    let dir = t.pane().location().folder().unwrap().to_path_buf();
    let request = OpRequest::Rename {
        renames: vec![(dir.join("a"), "b".into())],
    };
    let label = "Rename".into();
    t.act(Action::RunOp { label, request });
    assert!(!covered(&mut t, false).contains(&CancelClose));
    assert!(covered(&mut t, true).contains(&CancelClose), "asks first");
    t.h.run_steps(3);
    t.h.get_by_label("Cancel and close");
    tx.send(OpOutcome::default()).unwrap();
    covered(&mut t, false);
    assert!(t.app().ops.is_empty());
    assert!(!covered(&mut t, true).contains(&CancelClose));
}

#[test]
fn acting_before_anything_is_listed_says_so_and_keeps_everything_selected() {
    let mut t = T::new();
    let (seen, _running) = slow_engine(&mut t);
    let tx = t.load();
    t.snapshot(&tx, &[]);
    t.act(Action::SelectAll);
    t.act(Action::Delete);
    t.h.run_steps(3);
    t.h.get_by_label_contains("nothing in it yet");
    t.snapshot(&tx, &["a", "b"]);
    t.done(&tx);
    t.h.run_steps(3);
    assert_eq!(t.selected(), ["a", "b"]);
    assert!(seen.lock().is_empty() && !crate::chrome::dialog_open(t.app()));
}

#[test]
fn operations_with_unknown_effects_stop_undo_from_reaching_further_back() {
    let start = |t: &mut T| {
        let request = OpRequest::Rename {
            renames: vec![(r"C:\none\a".into(), "b".into())],
        };
        let label = "Rename".into();
        t.act(Action::RunOp { label, request });
        t.h.run_steps(3);
    };
    let done = OpOutcome {
        records: vec![OpRecord::Renamed {
            from: r"C:\none\a".into(),
            to: r"C:\none\b".into(),
        }],
        ..Default::default()
    };
    let mut t = T::new();
    let (_, tx) = slow_engine(&mut t);
    tx.send(done.clone()).unwrap();
    start(&mut t);
    assert!(t.app().undo.undo_id().is_some());
    tx.send(OpOutcome {
        not_undoable: true,
        ..done.clone()
    })
    .unwrap();
    start(&mut t);
    assert_eq!(
        t.app().undo.undo_id(),
        None,
        "records don't tell everything"
    );
    tx.send(done).unwrap();
    start(&mut t);
    assert!(t.app().undo.undo_id().is_some());
    // The engine goes down without a report.
    drop(tx);
    start(&mut t);
    assert_eq!(t.app().undo.undo_id(), None);
}

#[test]
fn the_first_listing_is_taken_over_from_before_the_window() {
    use fx_core::settings::Settings;
    let dir = tempfile::tempdir().unwrap();
    for n in 0..50 {
        std::fs::write(dir.path().join(format!("{n}.txt")), "").unwrap();
    }
    let settings = Settings::default();
    let begin = || crate::state::Startup::begin(&settings, &[dir.path().into()]);
    let run = |startup: crate::state::Startup, change: fn(&mut Settings)| {
        let mut settings = settings.clone();
        change(&mut settings);
        let ctx = eframe::egui::Context::default();
        let mut app = App::start(&ctx, settings, None, 0, startup);
        for _ in 0..2000 {
            ctx.run_ui(Default::default(), |ui| app.frame(ui))
                .textures_delta
                .clear();
            if app.pane().load == LoadState::Ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        assert_eq!(app.pane().view.order.len(), 50);
        assert!(app.panes.first.is_none());
        app
    };
    // Finished long before anybody can look.
    let startup = begin();
    std::thread::sleep(std::time::Duration::from_millis(100));
    let mut app = run(startup, |_| {});
    // It goes on being watched.
    std::fs::write(dir.path().join("new.txt"), "").unwrap();
    let ctx = app.ctx.clone();
    for _ in 0..2000 {
        ctx.run_ui(Default::default(), |ui| app.frame(ui))
            .textures_delta
            .clear();
        if app.pane().entries.len() == 51 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    assert_eq!(app.pane().entries.len(), 51);
    std::fs::remove_file(dir.path().join("new.txt")).unwrap();
    // Not finished yet.
    run(begin(), |_| {});
    // Made for other settings: read again.
    run(begin(), |s| s.show_hidden = !s.show_hidden);
}
