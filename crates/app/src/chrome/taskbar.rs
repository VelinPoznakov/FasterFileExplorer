//! What the button in the taskbar tells about running file operations, for as long as the window is not looked at.
use super::ops_panel::DELAY;
use crate::state::{App, RunningOp};
use fx_core::ops::OpControl;
use fx_shell::taskbar::{Button, Progress, call_user};
use std::sync::{Arc, Weak};
use std::time::Instant;

/// Colour for "waiting" has to be visible, also when nothing has been done yet.
const LEAST_WAITING: u8 = 15;

#[derive(Default)]
pub struct Taskbar {
    /// Created when there is something to show for the first time.
    button: Option<Button>,
    shown: Progress,
    /// Operations whose present question the user has been called for.
    called: Vec<Weak<OpControl>>,
}

/// Also runs while the window is minimised.
pub fn pump(app: &mut App) {
    let bar = &mut app.chrome.taskbar;
    let mut call = std::mem::take(&mut app.panes.trouble);
    bar.called.retain(|c| {
        c.upgrade()
            .is_some_and(|c| c.question().is_some() && !c.is_cancelled())
    });
    for control in app.ops.iter().map(|o| &o.handle.control) {
        let known = |c: &Weak<OpControl>| std::ptr::eq(c.as_ptr(), Arc::as_ptr(control));
        if control.question().is_some() && !control.is_cancelled() && !bar.called.iter().any(known)
        {
            bar.called.push(Arc::downgrade(control));
            call = true;
        }
    }
    let progress = progress(&app.ops, Instant::now());
    let changed = std::mem::replace(&mut bar.shown, progress) != progress;
    // Tests have no window.
    if app.hwnd == 0 {
        return;
    }
    if changed {
        bar.button
            .get_or_insert_with(|| Button::new(app.hwnd))
            .show(progress);
    }
    if call {
        call_user(app.hwnd);
    }
}

/// Of all operations together. They count different things, so each has the same weight.
fn progress(ops: &[RunningOp], now: Instant) -> Progress {
    let (mut count, mut sum, mut known, mut working) = (0u32, 0.0, false, false);
    for op in ops {
        let control = &op.handle.control;
        let asking = control.question().is_some();
        if !asking && now.saturating_duration_since(op.started) < DELAY {
            continue;
        }
        let (done, total) = {
            let p = op.handle.progress.lock();
            (p.done, p.total)
        };
        count += 1;
        known |= total > 0;
        sum += (done as f64 / total.max(1) as f64).min(1.0);
        working |= control.is_cancelled() || !(asking || control.is_paused());
    }
    if count == 0 {
        return Progress::None;
    }
    let percent = (sum / f64::from(count) * 100.0) as u8;
    match (working, known) {
        (true, true) => Progress::Percent(percent),
        (true, false) => Progress::Unknown,
        (false, _) => Progress::Waiting(percent.max(LEAST_WAITING)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::ops::{Conflict, ConflictSide, OpHandle, OpProgress};
    use std::time::Duration;

    fn op(done: u64, total: u64, age: Duration) -> RunningOp {
        let progress = OpProgress {
            done,
            total,
            ..Default::default()
        };
        RunningOp {
            label: String::new(),
            handle: OpHandle {
                progress: Arc::new(parking_lot::Mutex::new(progress)),
                control: Default::default(),
                outcome: crossbeam_channel::never(),
            },
            started: Instant::now() - age,
            inner: Default::default(),
        }
    }

    #[test]
    fn all_operations_count() {
        let (old, new) = (Duration::from_secs(5), Duration::ZERO);
        let of = |ops: &[RunningOp]| progress(ops, Instant::now());
        assert_eq!(of(&[]), Progress::None);
        assert_eq!(of(&[op(1, 2, new)]), Progress::None, "over in a moment");
        assert_eq!(of(&[op(0, 0, old)]), Progress::Unknown);
        assert_eq!(of(&[op(30, 40, old)]), Progress::Percent(75));
        // Files can grow while they are copied.
        assert_eq!(of(&[op(50, 40, old)]), Progress::Percent(100));
        let two = [op(1, 2, old), op(0, 0, old)];
        assert_eq!(of(&two), Progress::Percent(25));
        two[1].handle.control.set_paused(true);
        assert_eq!(of(&two), Progress::Percent(25), "one still works");
        two[0].handle.control.set_paused(true);
        assert_eq!(of(&two), Progress::Waiting(25));
        two[0].handle.control.cancel();
        assert_eq!(of(&two), Progress::Percent(25), "it is being ended");
    }

    #[test]
    fn a_question_is_shown_at_once() {
        let side = || ConflictSide {
            path: "x".into(),
            is_dir: false,
            size: 1,
            modified: 1,
        };
        let asking = op(0, 10, Duration::ZERO);
        let control = Arc::clone(&asking.handle.control);
        let engine = std::thread::spawn(move || {
            let (source, target) = (side(), side());
            let wake: fx_core::ops::Wake = Arc::new(|| {});
            control.ask(vec![Conflict { source, target }], &wake)
        });
        while asking.handle.control.question().is_none() {
            std::thread::yield_now();
        }
        let shown = progress(std::slice::from_ref(&asking), Instant::now());
        assert_eq!(shown, Progress::Waiting(LEAST_WAITING));
        asking.handle.control.cancel();
        assert!(engine.join().unwrap().is_none());
    }
}
