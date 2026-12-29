//! Short messages at the bottom of the window.
use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets::{self, IconButton};
use crate::Action;
use crate::state::App;
use eframe::egui::{self, Align2, Area, Id, Order, Ui, vec2};
use fx_core::ops::{OpError, OpOutcome, OpRecord};

const LIFETIME: f64 = 5.0;
const LIFETIME_ERROR: f64 = 10.0;
const LIFETIME_OFFER: f64 = 60.0;
const MAX: usize = 4;

struct Toast {
    id: u64,
    text: String,
    error: bool,
    /// Offers "Undo" as long as this operation is still the one that Ctrl+Z would undo.
    undo: Option<u64>,
    /// Another button and what it does.
    offer: Option<(String, Action)>,
    /// egui time; set when first shown.
    until: Option<f64>,
}

#[derive(Default)]
pub struct Toasts {
    list: Vec<Toast>,
    next: u64,
}

impl Toasts {
    pub fn add(&mut self, text: String, error: bool, undo: Option<u64>) {
        // The same message again only restarts its time.
        self.list.retain(|t| t.text != text);
        self.push(text, error, undo, None);
    }
    /// A message with a button. Two of them may well have the same text.
    pub fn offer(&mut self, text: String, button: String, action: Action) {
        self.push(text, false, None, Some((button, action)));
    }
    fn push(
        &mut self,
        text: String,
        error: bool,
        undo: Option<u64>,
        offer: Option<(String, Action)>,
    ) {
        self.next += 1;
        self.list.push(Toast {
            id: self.next,
            text,
            error,
            undo,
            offer,
            until: None,
        });
        if self.list.len() > MAX {
            self.list.remove(0);
        }
    }
    #[cfg(test)]
    pub fn texts(&self) -> Vec<&str> {
        self.list.iter().map(|t| t.text.as_str()).collect()
    }
}

/// Tell the user how an operation ended. Successful small steps that are visible anyway stay silent.
pub fn op_finished(
    app: &mut App,
    label: &str,
    outcome: &OpOutcome,
    was_undo: bool,
    undo: Option<u64>,
) {
    let done = outcome.records.len();
    if !outcome.errors.is_empty() {
        let n = super::statusbar::plural(outcome.errors.len(), "problem", "problems");
        let text = match (done, outcome.aborted) {
            (0, _) => format!("{label} failed"),
            (_, true) => format!("{label} cancelled with {n}"),
            // The rest succeeded, for example an archive without the links it cannot hold.
            _ => format!("{label} finished with {n}"),
        };
        show_errors(app, text, &outcome.errors);
    } else if outcome.aborted {
        app.chrome
            .toasts
            .add(format!("{label} cancelled"), false, undo);
    } else if was_undo {
        app.chrome
            .toasts
            .add(format!("Undone: {label}"), false, None);
    } else if !matches!(
        outcome.records.as_slice(),
        [] | [OpRecord::Renamed { .. } | OpRecord::Created { .. }]
    ) {
        app.chrome
            .toasts
            .add(format!("{label} finished"), false, undo);
    }
}

fn show_errors(app: &mut App, title: String, errors: &[OpError]) {
    if !app.chrome.dialogs.open_errors(&title, errors) {
        // Another dialog is in use: do not take it away from the user.
        let first = errors
            .first()
            .map(|e| format!(": {}", e.message))
            .unwrap_or_default();
        app.chrome.toasts.add(format!("{title}{first}"), true, None);
    }
}

pub fn show(ui: &Ui, app: &mut App) {
    // Messages wait for an open dialog instead of covering its buttons.
    if app.chrome.toasts.list.is_empty() || app.chrome.dialogs.is_open() {
        return;
    }
    let t = app.chrome.theme;
    let now = ui.input(|i| i.time);
    let mut list = std::mem::take(&mut app.chrome.toasts.list);
    let newest = app.undo.undo_id();
    let mut hovered = false;
    let mut next: Option<f64> = None;
    // In the middle, clear of the operations panel unless the window is too narrow for both.
    let narrow = ui.ctx().content_rect().width() < 1210.0;
    let bottom = -44.0
        - if narrow {
            app.chrome.ops_panel.height()
        } else {
            0.0
        };
    let shown = Area::new(Id::unique("chrome-toasts"))
        .order(Order::Tooltip)
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, bottom))
        .interactable(true)
        .show(ui.ctx(), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let width = (ui.ctx().content_rect().width() - 28.0).clamp(120.0, 340.0);
            // Newest on top: the older ones keep their place.
            let mut gone = Vec::new();
            for toast in list.iter().rev() {
                if card(ui, app, &t, toast, width, newest) {
                    gone.push(toast.id);
                }
            }
            list.retain(|toast| !gone.contains(&toast.id));
        });
    if ui
        .input(|i| i.pointer.latest_pos())
        .is_some_and(|p| shown.response.rect.contains(p))
    {
        hovered = true;
    }
    for toast in &mut list {
        let life = if toast.offer.is_some() {
            LIFETIME_OFFER
        } else if toast.error {
            LIFETIME_ERROR
        } else {
            LIFETIME
        };
        let until = toast.until.get_or_insert(now + life);
        if hovered {
            *until = until.max(now + 1.5);
        }
        next = Some(next.map_or(*until, |n: f64| n.min(*until)));
    }
    list.retain(|toast| toast.until.is_none_or(|u| u > now));
    if let Some(at) = next {
        ui.ctx()
            .request_repaint_after_secs((at - now).max(0.0) as f32 + 0.05);
    }
    // Messages added while drawing come after the older ones.
    list.append(&mut app.chrome.toasts.list);
    app.chrome.toasts.list = list;
}

/// Returns true when the toast is to be removed.
fn card(
    ui: &mut Ui,
    app: &mut App,
    t: &Theme,
    toast: &Toast,
    width: f32,
    newest: Option<u64>,
) -> bool {
    let mut remove = false;
    let frame = egui::Frame::new()
        .fill(t.raised)
        .stroke(egui::Stroke::new(
            1.0,
            if toast.error { t.danger } else { t.line },
        ))
        .corner_radius(super::theme::MENU_RADIUS)
        .shadow(ui.visuals().popup_shadow)
        .inner_margin(egui::Margin::symmetric(14, 10));
    frame.show(ui, |ui| {
        ui.set_width(width);
        ui.push_id(toast.id, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::Vec2::splat(18.0), egui::Sense::hover());
                let (icon, color) = if toast.error {
                    (Icon::Error, t.danger)
                } else {
                    (Icon::Check, t.accent_text)
                };
                icons::paint(ui.painter(), rect.center(), icon, 14.0, color);
                let undo = toast.undo.filter(|id| newest == Some(*id));
                let buttons = match (&undo, &toast.offer) {
                    (None, None) => 0.0,
                    (_, None) => 70.0,
                    _ => 120.0,
                };
                let reserve = 34.0 + buttons;
                ui.scope(|ui| {
                    ui.set_max_width((ui.available_width() - reserve).max(60.0));
                    ui.add(egui::Label::new(toast.text.as_str()).wrap());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if IconButton::new(Icon::Close, "Dismiss")
                        .size(22.0)
                        .show(ui, t)
                        .clicked()
                    {
                        remove = true;
                    }
                    if let Some((text, action)) = &toast.offer {
                        let button = ui.add(egui::Button::new(text).corner_radius(widgets::PILL));
                        widgets::note_focus(&button);
                        if button.clicked() {
                            app.push(action.clone());
                            remove = true;
                        }
                    }
                    if let Some(id) = undo {
                        let button = ui.add(egui::Button::new("Undo").corner_radius(widgets::PILL));
                        widgets::note_focus(&button);
                        if button.clicked() {
                            app.push(Action::UndoOperation(id));
                            remove = true;
                        }
                    }
                });
            });
        });
    });
    remove
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_and_excess_messages() {
        let mut t = Toasts::default();
        for text in ["a", "b", "a", "c", "d", "e"] {
            t.add(text.into(), false, None);
        }
        assert_eq!(t.texts(), ["a", "c", "d", "e"]);
    }
}
