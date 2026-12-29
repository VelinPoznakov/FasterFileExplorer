//! Running file operations: progress, speed, remaining time, pause and cancel.
use super::icons::Icon;
use super::theme::{Theme, medium};
use super::widgets::{self, IconButton};
use crate::state::{App, RunningOp};
use eframe::egui::{self, Align2, Area, Id, Order, Ui, vec2};
use fx_core::format;
use fx_core::ops::OpProgress;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Short operations finish before anything would be worth showing.
const DELAY: Duration = Duration::from_millis(500);
const SAMPLE: Duration = Duration::from_millis(400);

/// Smoothed speed of one operation.
struct Speed {
    at: Instant,
    done: u64,
    per_sec: f64,
}

impl Speed {
    fn new(done: u64) -> Self {
        Self {
            at: Instant::now(),
            done,
            per_sec: 0.0,
        }
    }
    fn update(&mut self, done: u64, now: Instant) {
        let dt = now.saturating_duration_since(self.at);
        if dt < SAMPLE {
            return;
        }
        let current = done.saturating_sub(self.done) as f64 / dt.as_secs_f64();
        self.per_sec = if self.per_sec == 0.0 {
            current
        } else {
            self.per_sec * 0.7 + current * 0.3
        };
        self.at = now;
        self.done = done;
    }
    fn remaining(&self, p: &OpProgress) -> Option<u64> {
        (p.total > p.done && self.per_sec > 1.0)
            .then(|| ((p.total - p.done) as f64 / self.per_sec).ceil() as u64)
    }
}

pub struct OpsPanel {
    open: bool,
    speeds: HashMap<usize, Speed>,
    height: f32,
}

impl Default for OpsPanel {
    fn default() -> Self {
        Self {
            open: true,
            speeds: HashMap::new(),
            height: 0.0,
        }
    }
}

impl OpsPanel {
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }
    /// Space taken above the status bar, for the toasts to stay clear of.
    pub fn height(&self) -> f32 {
        self.height
    }
}

/// Operations have no id of their own, but each has its own control block.
fn key(op: &RunningOp) -> usize {
    Arc::as_ptr(&op.handle.control) as usize
}

fn describe(p: &OpProgress, speed: &Speed, paused: bool) -> String {
    let mut parts = Vec::new();
    if p.total == 0 {
        parts.push("Preparing...".to_owned());
    } else if p.in_bytes {
        parts.push(format!(
            "{} of {}",
            format::size(p.done),
            format::size(p.total)
        ));
    } else {
        parts.push(format!(
            "{}%",
            (p.done.min(p.total) as f64 / p.total as f64 * 100.0) as u32
        ));
    }
    if paused {
        parts.push("paused".into());
    } else {
        if p.in_bytes && speed.per_sec >= 1.0 {
            parts.push(format!("{}/s", format::size(speed.per_sec as u64)));
        }
        if let Some(secs) = speed.remaining(p) {
            parts.push(format!("{} left", format::duration(secs)));
        }
    }
    parts.join(", ")
}

pub fn show(ui: &Ui, app: &mut App) {
    if app.ops.is_empty() {
        app.chrome.ops_panel = OpsPanel::default();
        return;
    }
    let now = Instant::now();
    let oldest = app
        .ops
        .iter()
        .map(|o| now.saturating_duration_since(o.started))
        .max()
        .unwrap_or_default();
    if oldest < DELAY {
        ui.ctx().request_repaint_after(DELAY - oldest);
        return;
    }
    if !app.chrome.ops_panel.open {
        app.chrome.ops_panel.height = 0.0;
        return;
    }
    // Keeps speed and remaining time moving even when an engine reports rarely.
    ui.ctx().request_repaint_after(SAMPLE);
    let t = app.chrome.theme;
    let mut speeds = std::mem::take(&mut app.chrome.ops_panel.speeds);
    speeds.retain(|k, _| app.ops.iter().any(|o| key(o) == *k));
    let mut hide = false;
    let shown = Area::new(Id::unique("chrome-ops"))
        .order(Order::Foreground)
        .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -34.0))
        .show(ui.ctx(), |ui| {
            let frame = egui::Frame::popup(ui.style()).inner_margin(12);
            frame.show(ui, |ui| {
                let screen = ui.ctx().content_rect();
                ui.set_width((screen.width() - 52.0).clamp(160.0, 360.0));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("File operations").font(medium(13.5)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if IconButton::new(Icon::ChevronDown, "Hide")
                            .size(22.0)
                            .show(ui, &t)
                            .clicked()
                        {
                            hide = true;
                        }
                    });
                });
                egui::ScrollArea::vertical()
                    .max_height((screen.height() * 0.5).max(60.0))
                    .show(ui, |ui| {
                        for op in &app.ops {
                            let k = key(op);
                            ui.push_id(k, |ui| {
                                let p = op.handle.progress.lock().clone();
                                let speed = speeds.entry(k).or_insert_with(|| Speed::new(p.done));
                                speed.update(p.done, now);
                                operation(ui, &t, op, &p, speed);
                            });
                        }
                    });
            });
        });
    let panel = &mut app.chrome.ops_panel;
    panel.speeds = speeds;
    panel.height = shown.response.rect.height() + 8.0;
    panel.open = !hide;
}

fn operation(ui: &mut Ui, t: &Theme, op: &RunningOp, p: &OpProgress, speed: &Speed) {
    let control = &op.handle.control;
    let (paused, cancelled) = (control.is_paused(), control.is_cancelled());
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if IconButton::new(Icon::Close, "Cancel operation")
                .enabled(!cancelled)
                .size(24.0)
                .show(ui, t)
                .clicked()
            {
                control.cancel();
            }
            let (icon, label) = if paused {
                (Icon::Play, "Resume operation")
            } else {
                (Icon::Pause, "Pause operation")
            };
            if IconButton::new(icon, label)
                .enabled(!cancelled)
                .size(24.0)
                .show(ui, t)
                .clicked()
            {
                control.set_paused(!paused);
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(op.label.as_str()).truncate());
            });
        });
    });
    let share = if p.total > 0 {
        (p.done as f64 / p.total as f64).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let bar = egui::ProgressBar::new(share)
        .desired_height(6.0)
        .fill(if paused { t.text_dim } else { t.accent });
    ui.add(bar.animate(p.total == 0 && !paused));
    let state = if cancelled {
        "Cancelling...".to_owned()
    } else {
        describe(p, speed, paused)
    };
    widgets::dim(ui, t, state);
    if !p.current.is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(p.current.as_str())
                    .small()
                    .color(t.text_dim),
            )
            .truncate(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_and_eta() {
        let start = Instant::now();
        let mut s = Speed {
            at: start,
            done: 0,
            per_sec: 0.0,
        };
        s.update(1000, start + Duration::from_millis(100));
        assert_eq!(s.per_sec, 0.0, "too early for a sample");
        s.update(10_000, start + Duration::from_secs(1));
        assert_eq!(s.per_sec, 10_000.0);
        let p = OpProgress {
            current: String::new(),
            done: 10_000,
            total: 60_000,
            in_bytes: true,
        };
        assert_eq!(s.remaining(&p), Some(5));
        assert!(describe(&p, &s, false).contains("left"));
        assert!(describe(&p, &s, true).contains("paused"));
        assert_eq!(
            s.remaining(&OpProgress {
                done: 5,
                total: 5,
                ..p
            }),
            None
        );
    }

    #[test]
    fn unknown_total_is_not_a_percentage() {
        assert_eq!(
            describe(&OpProgress::default(), &Speed::new(0), false),
            "Preparing..."
        );
    }
}
