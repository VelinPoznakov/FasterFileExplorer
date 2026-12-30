//! Running file operations: progress, speed, remaining time, pause and cancel.
use super::fonts::medium;
use super::icons::Icon;
use super::theme::Theme;
use super::widgets::{self, IconButton};
use crate::state::{App, RunningOp};
use eframe::egui::{self, Align2, Area, Id, Order, Ui, vec2};
use fx_core::format;
use fx_core::i18n::{tr, trf};
use fx_core::ops::OpProgress;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Short operations finish before anything would be worth showing.
pub const DELAY: Duration = Duration::from_millis(500);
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

/// One line of the panel. It outlives its operation while the pointer is over the panel: otherwise the next operation would
/// slip under the pointer just before a click on "Cancel".
struct Slot {
    key: usize,
    label: String,
    speed: Speed,
}

pub struct OpsPanel {
    open: bool,
    /// Newest first: the panel grows upwards, so the older ones stay where they are.
    slots: Vec<Slot>,
    height: f32,
    hovered: bool,
}

impl Default for OpsPanel {
    fn default() -> Self {
        Self {
            open: true,
            slots: Vec::new(),
            height: 0.0,
            hovered: false,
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
        parts.push(tr("Preparing...").to_owned());
    } else if p.in_bytes {
        parts.push(trf(
            "{done} of {total}",
            &[
                ("done", &format::size(p.done)),
                ("total", &format::size(p.total)),
            ],
        ));
    } else {
        parts.push(format!(
            "{}%",
            (p.done.min(p.total) as f64 / p.total as f64 * 100.0) as u32
        ));
    }
    if paused {
        parts.push(tr("paused").into());
    } else {
        if p.in_bytes && speed.per_sec >= 1.0 {
            parts.push(trf(
                "{size}/s",
                &[("size", &format::size(speed.per_sec as u64))],
            ));
        }
        if let Some(secs) = speed.remaining(p) {
            parts.push(trf("{time} left", &[("time", &format::duration(secs))]));
        }
    }
    parts.join(", ")
}

pub fn show(ui: &Ui, app: &mut App) {
    let panel = &app.chrome.ops_panel;
    if app.ops.is_empty() && (panel.slots.is_empty() || !panel.hovered) {
        app.chrome.ops_panel = OpsPanel::default();
        return;
    }
    let now = Instant::now();
    let oldest = app
        .ops
        .iter()
        .map(|o| now.saturating_duration_since(o.started))
        .max();
    if let Some(oldest) = oldest.filter(|o| *o < DELAY && panel.slots.is_empty()) {
        ui.ctx().request_repaint_after(DELAY - oldest);
        return;
    }
    // Never on top of a dialog and its buttons.
    if !panel.open || app.chrome.dialogs.is_open() {
        app.chrome.ops_panel.height = 0.0;
        return;
    }
    // Keeps speed and remaining time moving even when an engine reports rarely.
    let working =
        |o: &RunningOp| !o.handle.control.is_paused() && o.handle.control.question().is_none();
    if app.ops.iter().any(working) {
        widgets::repaint_while_visible(ui.ctx(), SAMPLE);
    }
    let t = app.chrome.theme;
    let mut slots = std::mem::take(&mut app.chrome.ops_panel.slots);
    let hovered = app.chrome.ops_panel.hovered;
    slots.retain(|s| hovered || app.ops.iter().any(|o| key(o) == s.key));
    for op in &app.ops {
        if !slots.iter().any(|s| s.key == key(op)) {
            let slot = Slot {
                key: key(op),
                label: op.label.clone(),
                speed: Speed::new(op.handle.progress.lock().done),
            };
            slots.insert(0, slot);
        }
    }
    let mut hide = false;
    let shown = Area::new(Id::unique("chrome-ops"))
        .order(Order::Foreground)
        .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -44.0))
        .show(ui.ctx(), |ui| {
            let frame = egui::Frame::popup(ui.style()).inner_margin(16);
            frame.show(ui, |ui| {
                let screen = ui.ctx().content_rect();
                ui.set_width((screen.width() - 60.0).clamp(160.0, 360.0));
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(tr("File operations")).font(medium(13.5)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if IconButton::new(Icon::ChevronDown, tr("Hide"))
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
                    .min_scrolled_height((screen.height() * 0.5).max(60.0))
                    .show(ui, |ui| {
                        for slot in &mut slots {
                            let op = app.ops.iter().find(|o| key(o) == slot.key);
                            ui.push_id(slot.key, |ui| operation(ui, &t, slot, op, now));
                        }
                    });
            });
        });
    let rect = shown.response.rect;
    let panel = &mut app.chrome.ops_panel;
    panel.slots = slots;
    panel.height = rect.height() + 8.0;
    panel.open = !hide;
    panel.hovered = ui.input(|i| i.pointer.latest_pos().is_some_and(|p| rect.contains(p)));
}

fn operation(ui: &mut Ui, t: &Theme, slot: &mut Slot, op: Option<&RunningOp>, now: Instant) {
    let p = op
        .map(|op| op.handle.progress.lock().clone())
        .unwrap_or_default();
    let control = op.map(|op| &op.handle.control);
    slot.speed.update(p.done, now);
    let paused = control.is_some_and(|c| c.is_paused());
    let asking = control.is_some_and(|c| c.question().is_some());
    let running = control.is_some_and(|c| !c.is_cancelled());
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let cancel = IconButton::new(Icon::Close, tr("Cancel operation"))
                .enabled(running)
                .size(24.0)
                .show(ui, t);
            let (icon, label) = if paused {
                (Icon::Play, tr("Resume operation"))
            } else {
                (Icon::Pause, tr("Pause operation"))
            };
            let pause = IconButton::new(icon, label)
                .enabled(running)
                .size(24.0)
                .show(ui, t);
            if let Some(control) = control {
                if cancel.clicked() {
                    control.cancel();
                }
                if pause.clicked() {
                    control.set_paused(!paused);
                }
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(slot.label.as_str()).truncate());
            });
        });
    });
    let share = match control {
        None => Some(1.0),
        Some(_) if p.total == 0 => None,
        Some(_) => Some((p.done as f64 / p.total as f64) as f32),
    };
    widgets::progress(ui, t, share, running && !paused && !asking);
    let state = match control {
        None => tr("Done").to_owned(),
        Some(_) if !running => tr("Cancelling...").to_owned(),
        Some(_) if asking => tr("Waiting for your decision").to_owned(),
        Some(_) => describe(&p, &slot.speed, paused),
    };
    // Both lines are always there, so that the buttons above keep their place.
    for (text, small) in [(state.as_str(), false), (p.current.as_str(), true)] {
        let mut text =
            egui::RichText::new(if text.is_empty() { " " } else { text }).color(t.text_dim);
        if small {
            text = text.small();
        }
        ui.add(egui::Label::new(text).truncate());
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
