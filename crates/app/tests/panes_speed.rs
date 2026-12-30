//! Speed and memory with very long lists. The numbers mean something only in a release build:
//! `cargo test --release --test panes_speed -- --ignored --nocapture --test-threads 1`
mod panes_common;
use eframe::egui::{
    self, Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, Rect, TouchPhase, pos2, vec2,
};
use fx_app::state::LoadState;
use fx_app::{Action, App};
use fx_core::Entry;
use fx_core::view::{Column, GroupBy, ViewMode};
use panes_common::{folder, loc, numbered};
use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Counts allocations of all threads and the memory in use.
struct Counting;
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static IN_USE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: everything is passed on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        IN_USE.fetch_add(layout.size(), Relaxed);
        // SAFETY: see above.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: see above.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        IN_USE.fetch_add(size, Relaxed);
        IN_USE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: see above.
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const COUNT: usize = 100_000;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// The app without test harness: unlike there, no accessibility tree is built, as is normal for most users.
struct T {
    ctx: egui::Context,
    app: App,
    time: f64,
    events: Vec<Event>,
    out: egui::FullOutput,
}

const SIZE: egui::Vec2 = vec2(1600.0, 1000.0);

impl T {
    fn open(dir: &Path) -> Self {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx, Default::default(), None, 0, Vec::new());
        app.tabs = vec![app.make_tab(loc(dir))];
        app.active_tab = 0;
        let mut t = Self {
            ctx,
            app,
            time: 0.0,
            events: Vec::new(),
            out: Default::default(),
        };
        t.wait("start", |a| a.pane().load == LoadState::Ready);
        t
    }
    fn step(&mut self) {
        self.time += 1.0 / 60.0;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), SIZE)),
            time: Some(self.time),
            events: std::mem::take(&mut self.events),
            focused: true,
            ..Default::default()
        };
        self.out = self.ctx.run_ui(input, |ui| self.app.frame(ui));
        // There is no graphics card to send them to.
        self.out.textures_delta.clear();
    }
    fn steps(&mut self, n: usize) {
        (0..n).for_each(|_| self.step());
    }
    fn act(&mut self, a: Action) {
        self.app.push(a);
        self.steps(2);
    }
    #[track_caller]
    fn wait(&mut self, what: &str, mut ok: impl FnMut(&App) -> bool) {
        let begin = Instant::now();
        loop {
            self.step();
            if ok(&self.app) {
                return;
            }
            assert!(begin.elapsed().as_secs() < 30, "timed out: {what}");
            std::thread::yield_now();
        }
    }
    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.events.push(Event::ModifiersChanged(modifiers));
        for pressed in [true, false] {
            self.events.push(Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers,
            });
        }
        self.events.push(Event::ModifiersChanged(Modifiers::NONE));
    }
}

/// Median and longest time of a frame including tessellation, and allocations per frame.
fn frames(t: &mut T, what: &str, n: usize, mut before: impl FnMut(&mut T)) -> Duration {
    let mut times = Vec::with_capacity(n);
    let mut shapes = Vec::with_capacity(n);
    let mut allocations = Vec::with_capacity(n);
    for _ in 0..n {
        before(t);
        let (count, begin) = (ALLOCATIONS.load(Relaxed), Instant::now());
        t.step();
        times.push(begin.elapsed());
        allocations.push(ALLOCATIONS.load(Relaxed) - count);
        let list = t.out.shapes.clone();
        let begin = Instant::now();
        std::hint::black_box(t.ctx.tessellate(list, 1.0));
        shapes.push(begin.elapsed());
    }
    times.sort_unstable();
    shapes.sort_unstable();
    allocations.sort_unstable();
    println!(
        "{what:<26} frame {:>6.2} ms (max {:>6.2})  tessellation {:>5.2} ms  {:>5} allocations",
        ms(times[n / 2]),
        ms(times[n - 1]),
        ms(shapes[n / 2]),
        allocations[n / 2]
    );
    times[n / 2] + shapes[n / 2]
}

fn wheel(t: &mut T, lines: f32) {
    t.events.push(Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
}

fn synthetic(count: usize) -> Vec<Entry> {
    let exts = ["txt", "jpg", "rs", "pdf", "zip", "mp4"];
    // Names that never fit cost the most.
    let more = match std::env::var_os("LONG_NAMES") {
        Some(_) => {
            " with a name that is far too long for any column of any view, on any screen".repeat(2)
        }
        None => String::new(),
    };
    let entry = |i: usize| {
        let number = i * 7919 % count;
        let ext = exts[i % exts.len()];
        let name = format!("Some file number {number} of many{more}.{ext}");
        let modified = 133_000_000_000_000_000 + i as u64 * 10_000_000_000;
        Entry::new(name.as_ref(), 0x20, i as u64 * 1000, modified, 0)
    };
    (0..count).map(entry).collect()
}

/// A pane with synthetic entries. The folder behind it is real, but nearly empty.
fn with_entries(count: usize) -> (T, tempfile::TempDir) {
    let dir = folder(&["a"]);
    let mut t = T::open(dir.path());
    if cfg!(target_os = "macos") {
        // The system reports late how the folder was made, which would bring back its real content.
        let begin = Instant::now();
        t.wait("quiet", |_| begin.elapsed().as_millis() > 1000);
    }
    let before = IN_USE.load(Relaxed);
    let begin = Instant::now();
    t.app.pane_mut().entries = Arc::new(synthetic(count));
    println!("(made up {count} entries in {:.0} ms)", ms(begin.elapsed()));
    let begin = Instant::now();
    fx_app::panes::rebuild_all(&mut t.app);
    t.wait("view", |a| a.pane().view.order.len() == count);
    println!("first sorted view after {:.1} ms", ms(begin.elapsed()));
    let used = IN_USE.load(Relaxed).saturating_sub(before);
    println!("memory of entries and view: {:.1} MB", used as f64 / 1e6);
    let long = std::env::var_os("LONG_NAMES").is_some();
    assert!(long || used < count * 250);
    t.events.push(Event::PointerMoved((SIZE / 2.0).to_pos2()));
    (t, dir)
}

fn scenario(count: usize, rounds: usize) -> Duration {
    let home = folder(&[]);
    let mut t = T::open(home.path());
    t.act(Action::Navigate(fx_core::Location::ThisPc));
    t.steps(60);
    frames(&mut t, "start page, for comparison", rounds, |_| {});
    let (mut t, _dir) = with_entries(count);
    let mut medians = Vec::new();
    for mode in [
        ViewMode::Details,
        ViewMode::Large,
        ViewMode::List,
        ViewMode::Tiles,
    ] {
        t.act(Action::SetViewMode(mode));
        t.steps(5);
        medians.push(frames(&mut t, &format!("{mode:?} idle"), rounds, |_| {}));
        let scroll = |t: &mut T| wheel(t, -10.0);
        medians.push(frames(
            &mut t,
            &format!("{mode:?} scrolling"),
            2 * rounds,
            scroll,
        ));
    }
    t.act(Action::SetViewMode(ViewMode::Details));
    medians.push(frames(&mut t, "arrow down", rounds, |t| {
        t.key(Key::ArrowDown, Modifiers::NONE)
    }));
    t.act(Action::SelectAll);
    medians.push(frames(&mut t, "everything selected", rounds, |_| {}));
    let extend = |t: &mut T| t.key(Key::End, Modifiers::SHIFT);
    medians.push(frames(&mut t, "Shift+End", rounds / 2, extend));

    let mut timed = |t: &mut T, what: &str, action: Action, ok: &mut dyn FnMut(&App) -> bool| {
        let (begin, mut last, mut longest) = (Instant::now(), Instant::now(), Duration::ZERO);
        t.app.push(action);
        t.wait(what, |a| {
            longest = longest.max(last.elapsed());
            let done = ok(a);
            last = Instant::now();
            done
        });
        println!(
            "{what:<26} done after {:.1} ms, longest frame {:.2} ms",
            ms(begin.elapsed()),
            ms(longest)
        );
        medians.push(longest / 4);
    };
    let first = |a: &App| a.pane().view.order.first().copied();
    let done = |a: &App| a.pane().view.order.len() == count;
    // Made up in this order, so the first click shows entry 0 on top, the second one the last.
    t.act(Action::SortBy(Column::Size));
    t.wait("sorted", |a| first(a) == Some(0));
    let last = count as u32 - 1;
    timed(
        &mut t,
        "sort by size",
        Action::SortBy(Column::Size),
        &mut |a| first(a) == Some(last),
    );
    let grouped = |a: &App| !a.pane().view.groups.is_empty();
    timed(
        &mut t,
        "group by date",
        Action::SetGroup(GroupBy::Modified),
        &mut |a| grouped(a),
    );
    timed(
        &mut t,
        "no groups",
        Action::SetGroup(GroupBy::None),
        &mut |a| !grouped(a) && done(a),
    );
    timed(
        &mut t,
        "sort by type",
        Action::SortBy(Column::Type),
        &mut |a| first(a) != Some(last),
    );
    for text in ["9", "99", "999", "9999"] {
        let fits = synthetic(count)
            .iter()
            .filter(|e| e.name.contains(text))
            .count();
        let shown = &mut |a: &App| a.pane().view.order.len() == fits;
        timed(
            &mut t,
            &format!("filter {text:?}"),
            Action::SetFilter(text.into()),
            shown,
        );
    }
    medians.into_iter().max().unwrap_or_default()
}

#[test]
fn long_list() {
    scenario(20_000, 10);
}

#[test]
#[ignore = "measurement"]
fn hundred_thousand_items() {
    let worst = scenario(COUNT, 100);
    assert!(
        cfg!(debug_assertions) || worst < Duration::from_millis(8),
        "{worst:?}"
    );
}

/// From the navigation to painted rows, with files that really exist. `LIST_VIEW` shows them in the List view, whose columns
/// are as wide as their names.
#[test]
#[ignore = "measurement"]
fn real_folders() {
    for count in [100, 1000, 10_000, COUNT] {
        let dir = numbered(count, |i| format!("file {i}.txt"));
        let home = tempfile::tempdir().unwrap();
        let mut t = T::open(home.path());
        if std::env::var_os("LIST_VIEW").is_some() {
            t.app.settings.default_view.mode = ViewMode::List;
        }
        t.steps(3);
        let mut best = (Duration::MAX, Duration::MAX, Duration::MAX);
        for _ in 0..5 {
            let (begin, mut last, mut longest) = (Instant::now(), Instant::now(), Duration::ZERO);
            t.app.push(Action::Navigate(loc(dir.path())));
            let mut first = None;
            while first.is_none() || t.app.pane().load != LoadState::Ready {
                t.step();
                longest = longest.max(last.elapsed());
                last = Instant::now();
                let shown = t.app.pane().view.order.len();
                if shown > 1 {
                    first.get_or_insert(begin.elapsed());
                }
                assert!(begin.elapsed().as_secs() < 30);
                std::thread::yield_now();
            }
            assert_eq!(t.app.pane().view.order.len(), count);
            best = (
                best.0.min(first.unwrap()),
                best.1.min(begin.elapsed()),
                best.2.min(longest),
            );
            t.act(Action::Back);
            t.wait("back", |a| a.pane().load == LoadState::Ready);
        }
        let (first, all, longest) = best;
        println!(
            "{count:>6} files: first rows after {:.1} ms, all after {:.1} ms, longest frame {:.2} ms",
            ms(first),
            ms(all),
            ms(longest)
        );
    }
}

/// Our own engine moves files into the folder on screen, which already has some.
#[test]
#[ignore = "measurement"]
fn moving_into_the_folder_on_screen() {
    const MOVED: usize = 5000;
    for there in [100, 20_000] {
        let root = tempfile::tempdir().unwrap();
        let (from, to) = (root.path().join("from"), root.path().join("to"));
        std::fs::create_dir(&from).unwrap();
        std::fs::create_dir(&to).unwrap();
        for i in 0..there {
            std::fs::write(to.join(format!("old {i}.txt")), "").unwrap();
        }
        let sources: Vec<_> = (0..MOVED)
            .map(|i| from.join(format!("new {i}.txt")))
            .collect();
        for s in &sources {
            std::fs::write(s, "x").unwrap();
        }
        let mut t = T::open(&to);
        t.steps(30);
        let begin = Instant::now();
        t.app.push(Action::Drop {
            paths: sources,
            dest: to.clone(),
            action: fx_shell::drag::DropAction::Move,
        });
        t.steps(2);
        let (mut refreshes, mut last) = (0, t.app.pane().entries.clone());
        let (mut engine, mut longest) = (Duration::ZERO, Duration::ZERO);
        loop {
            let frame = Instant::now();
            t.step();
            longest = longest.max(frame.elapsed());
            if !Arc::ptr_eq(&last, &t.app.pane().entries) {
                refreshes += 1;
                last = t.app.pane().entries.clone();
            }
            if engine.is_zero() && fx_app::panes::working(&t.app) == 0 {
                engine = begin.elapsed();
            }
            if !engine.is_zero() && last.len() == there + MOVED {
                break;
            }
            assert!(begin.elapsed().as_secs() < 60, "{} listed", last.len());
            std::thread::sleep(Duration::from_millis(5));
        }
        println!(
            "{MOVED} files into a folder with {there}: engine done after {:.0} ms, all listed after {:.0} ms, {refreshes} \
             refreshes, longest frame {:.1} ms",
            ms(engine),
            ms(begin.elapsed()),
            ms(longest)
        );
    }
}
