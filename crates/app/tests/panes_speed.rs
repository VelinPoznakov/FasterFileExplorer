//! Frame times with a very long list. Run with `--release -- --nocapture` for meaningful numbers.
mod panes_common;
use eframe::egui::{Event, Key, Modifiers, MouseWheelSource, MouseWheelUnit, TouchPhase, vec2};
use fx_app::Action;
use fx_core::Entry;
use fx_core::view::{Column, GroupBy, ViewMode};
use panes_common::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

const COUNT: usize = 100_000;

fn frames(t: &mut T, what: &str, n: usize, mut before: impl FnMut(&mut T)) -> Duration {
    let mut times: Vec<Duration> = (0..n)
        .map(|_| {
            before(t);
            let begin = Instant::now();
            t.h.step();
            begin.elapsed()
        })
        .collect();
    times.sort_unstable();
    let (median, worst) = (times[n / 2], times[n - 1]);
    println!(
        "{what:<28} median {:>7.2} ms   max {:>7.2} ms",
        median.as_secs_f64() * 1e3,
        worst.as_secs_f64() * 1e3
    );
    median
}

fn wheel(t: &mut T, lines: f32) {
    t.h.event(Event::MouseWheel {
        unit: MouseWheelUnit::Line,
        delta: vec2(0.0, lines),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    });
}

#[test]
fn hundred_thousand_items() {
    let dir = folder(&["a"]);
    let mut t = T::open(dir.path());
    let exts = ["txt", "jpg", "rs", "pdf", "zip", "mp4"];
    let entry = |i: usize| {
        let name = format!(
            "Some file number {} of many.{}",
            i * 7919 % COUNT,
            exts[i % exts.len()]
        );
        Entry::new(
            name.as_ref(),
            0x20,
            i as u64 * 1000,
            133_000_000_000_000_000 + i as u64 * 10_000_000_000,
            0,
        )
    };
    t.app().pane_mut().entries = Arc::new((0..COUNT).map(entry).collect());
    let begin = Instant::now();
    fx_app::panes::rebuild_all(t.app());
    t.wait("view", |a| a.pane().view.order.len() == COUNT);
    println!(
        "sorted view of {COUNT} items on screen after {:.0} ms",
        begin.elapsed().as_secs_f64() * 1e3
    );
    let at = t.h.ctx.content_rect().center();
    t.move_to(at);
    let mut medians = Vec::new();
    for mode in [
        ViewMode::Details,
        ViewMode::List,
        ViewMode::Medium,
        ViewMode::Tiles,
    ] {
        t.act(Action::SetViewMode(mode));
        t.steps(5);
        medians.push(frames(&mut t, &format!("{mode:?} idle"), 60, |_| {}));
        medians.push(frames(
            &mut t,
            &format!("{mode:?} wheel scrolling"),
            120,
            |t| wheel(t, -10.0),
        ));
    }
    t.act(Action::SetViewMode(ViewMode::Details));
    medians.push(frames(&mut t, "arrow down", 60, |t| {
        t.h.key_down(Key::ArrowDown)
    }));
    t.act(Action::SelectAll);
    medians.push(frames(&mut t, "everything selected", 60, |_| {}));
    medians.push(frames(&mut t, "Shift+End / Shift+Home", 20, |t| {
        t.h.key_down_modifiers(Modifiers::SHIFT, Key::End)
    }));
    // The UI stays responsive while a worker sorts and groups.
    t.act(Action::SetGroup(GroupBy::Modified));
    medians.push(frames(&mut t, "while grouping by date", 60, |_| {}));
    t.wait("groups", |a| !a.pane().view.groups.is_empty());
    medians.push(frames(&mut t, "grouped, scrolling", 60, |t| {
        wheel(t, -10.0)
    }));
    let begin = Instant::now();
    t.act(Action::SetGroup(GroupBy::None));
    t.act(Action::SortBy(Column::Size));
    t.wait("sorted", |a| {
        let p = a.pane();
        p.view.groups.is_empty()
            && p.view.order.first().map(|&i| p.entries[i as usize].size) == Some(0)
    });
    println!(
        "sorted by size after {:.0} ms",
        begin.elapsed().as_secs_f64() * 1e3
    );
    let begin = Instant::now();
    t.act(Action::SetFilter("99999".into()));
    t.wait("filtered", |a| a.pane().view.order.len() < 100);
    println!(
        "filtered after {:.0} ms",
        begin.elapsed().as_secs_f64() * 1e3
    );
    if !cfg!(debug_assertions) {
        let worst = medians.iter().max().unwrap();
        assert!(
            *worst < Duration::from_millis(16),
            "median frame time {worst:?}"
        );
    }
}

/// Creates 100,000 real files, which takes a while: `cargo test --release --test panes_speed -- --ignored --nocapture`.
#[test]
#[ignore = "slow"]
fn real_folder_with_hundred_thousand_files() {
    let dir = numbered(COUNT, |i| format!("file {i}.txt"));
    let mut t = T::open(tempfile::tempdir().unwrap().path());
    t.steps(3);
    for round in ["cold", "warm"] {
        let begin = Instant::now();
        t.app().push(Action::Navigate(loc(dir.path())));
        let mut worst = Duration::ZERO;
        let mut first = None;
        let mut last = Instant::now();
        t.wait("everything", |a| {
            worst = worst.max(last.elapsed());
            last = Instant::now();
            let shown = a.pane().view.order.len();
            if shown > 1 && first.is_none() {
                first = Some((shown, begin.elapsed()));
            }
            shown == COUNT && a.pane().load == fx_app::state::LoadState::Ready
        });
        println!(
            "{round}: first rows {first:?}, complete {:?}, longest frame {worst:?}",
            begin.elapsed()
        );
        t.act(Action::Back);
        t.ready();
    }
}
