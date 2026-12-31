//! The list of differences.
use super::preview::Preview;
use super::{Next, Page, Place, amount, names};
use crate::chrome::dialogs::{buttons, focus_if, title};
use crate::chrome::icons::{self, Icon};
use crate::chrome::theme::Theme;
use crate::chrome::widgets::{self, plain_button, primary_button};
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Color32, Rect, Sense, Ui, pos2, vec2};
use fx_core::compare::{Comparison, Group, Kind, Newer, Side, State, Why};
use fx_core::format;
use fx_core::i18n::{tr, trf};
use fx_shell::system::format_time;
use std::sync::Arc;

const ROW: f32 = 26.0;

pub struct Shown {
    pub all: Arc<Comparison>,
    /// Of the left and of the right folder.
    pub places: [Place; 2],
    groups: [bool; Group::ALL.len()],
    /// Positions in the rows of the comparison.
    visible: Vec<u32>,
    /// By position in the rows of the comparison.
    ticked: Vec<bool>,
    /// Of the rows that are shown: those that can be ticked, and those that are.
    can: usize,
    chosen: usize,
}

fn group_text(group: Group) -> &'static str {
    match group {
        Group::OnlyLeft => tr("Only on the left"),
        Group::OnlyRight => tr("Only on the right"),
        Group::Different => tr("Different"),
        Group::Same => tr("The same"),
        Group::NotCompared => tr("Not compared"),
    }
}

fn state_text(state: State) -> &'static str {
    match state {
        State::OnlyLeft => tr("Only on the left"),
        State::OnlyRight => tr("Only on the right"),
        State::Same | State::Both => tr("The same"),
        State::Different(Newer::Left) => tr("Newer on the left"),
        State::Different(Newer::Right) => tr("Newer on the right"),
        State::Different(Newer::Neither) => tr("Different"),
        State::Clash => tr("A file and a folder"),
        State::Unknown(Why::Link) => tr("Link, not followed"),
        State::Unknown(Why::Unreadable) => tr("Could not be read"),
        State::Unknown(Why::Alike) => tr("Names too similar"),
        State::Unknown(Why::Online) => tr("Only in the cloud"),
    }
}

fn state_color(t: &Theme, state: State) -> Color32 {
    match state {
        State::Same | State::Both => t.text_faint,
        State::Clash | State::Unknown(_) => t.warning,
        _ => t.accent_text,
    }
}

impl Shown {
    pub fn new(all: Comparison, places: [Place; 2]) -> Self {
        let mut shown = Self {
            groups: Group::ALL.map(|g| g != Group::Same),
            visible: Vec::new(),
            ticked: all.rows().iter().map(|&n| all.can_sync(n)).collect(),
            can: 0,
            chosen: 0,
            all: Arc::new(all),
            places,
        };
        shown.update();
        shown
    }

    fn update(&mut self) {
        let all = &self.all;
        self.visible.clear();
        (self.can, self.chosen) = (0, 0);
        for (at, &n) in all.rows().iter().enumerate() {
            if all.group(n).is_none_or(|g| !self.groups[g as usize]) {
                continue;
            }
            self.visible.push(at as u32);
            self.can += usize::from(all.can_sync(n));
            self.chosen += usize::from(self.ticked[at]);
        }
    }

    /// Items of the comparison with which something is to be done.
    pub fn wanted(&self) -> Vec<u32> {
        let rows = self.visible.iter().map(|&at| at as usize);
        let rows = rows.filter(|&at| self.ticked[at]);
        rows.map(|at| self.all.rows()[at]).collect()
    }

    pub fn show(&mut self, ui: &mut Ui, t: &Theme, fresh: bool) -> Next {
        title(ui, t, Icon::DualPane, t.accent_text, tr("Compare folders"));
        let [left, right] = names(&self.all);
        ui.horizontal_wrapped(|ui| {
            for (label, name, path) in [
                (tr("Left:"), left, &self.all.left),
                (tr("Right:"), right, &self.all.right),
            ] {
                widgets::dim(ui, t, label);
                ui.label(name).on_hover_text(path.display().to_string());
                ui.add_space(14.0);
            }
        });
        ui.add_space(6.0);
        self.filters(ui, t);
        ui.add_space(6.0);
        self.list(ui, t);
        ui.add_space(4.0);
        widgets::dim(
            ui,
            t,
            trf(
                "{chosen} of {total} ticked. Only ticked rows that are shown are copied.",
                &[
                    ("chosen", &format::count(self.chosen as u64)),
                    ("total", &format::count(self.can as u64)),
                ],
            ),
        );
        let ready = self.chosen > 0;
        let (close, to_right, to_left, other) = buttons(ui, |ui| {
            (
                plain_button(ui, tr("Close"), true),
                primary_button(ui, t, tr("Copy to the right"), ready),
                primary_button(ui, t, tr("Copy to the left"), ready),
                plain_button(ui, tr("Other folders"), true),
            )
        });
        focus_if(fresh, &close);
        for (button, side) in [(to_right, Side::Right), (to_left, Side::Left)] {
            if button.clicked() {
                return Next::Go(Page::Preview(Box::new(Preview::new(self, side))));
            }
        }
        if other.clicked() {
            return Next::Go(Page::Choose);
        }
        if close.clicked() {
            Next::Close
        } else {
            Next::Stay
        }
    }

    fn filters(&mut self, ui: &mut Ui, t: &Theme) {
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            for group in Group::ALL {
                let amount = self.all.amount(group);
                if group == Group::NotCompared && amount.rows == 0 {
                    continue;
                }
                let on = &mut self.groups[group as usize];
                let text = format!("{} ({})", group_text(group), format::count(amount.rows));
                let tip = super::amount(amount.files, amount.folders, amount.bytes);
                if filter(ui, t, *on, &text, &tip) {
                    *on = !*on;
                    changed = true;
                }
            }
        });
        if changed {
            self.update();
        }
    }

    fn list(&mut self, ui: &mut Ui, t: &Theme) {
        let height = (ui.ctx().content_rect().height() - 360.0).clamp(ROW * 2.0, 460.0);
        if self.visible.is_empty() {
            let nothing = if self.all.rows().is_empty() {
                tr("Both folders are empty.")
            } else if Group::ALL
                .iter()
                .all(|&g| g == Group::Same || self.all.amount(g).rows == 0)
            {
                tr("There are no differences.")
            } else {
                tr("Nothing to show. Switch on one of the kinds above.")
            };
            ui.add_space(8.0);
            ui.label(nothing);
            return;
        }
        if self.can > 0 {
            let mut on = self.chosen == self.can;
            let mixed = self.chosen > 0 && !on;
            if widgets::check_mixed(ui, t, &mut on, mixed, tr("Select all")).changed() {
                for &at in &self.visible {
                    let n = self.all.rows()[at as usize];
                    self.ticked[at as usize] = on && self.all.can_sync(n);
                }
                self.update();
            }
        }
        let mut toggled = None;
        egui::Frame::new()
            .fill(t.field)
            .corner_radius(t.radius())
            .inner_margin(6)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .max_height(height)
                    .min_scrolled_height(height)
                    .auto_shrink([false, true])
                    .show_rows(ui, ROW, self.visible.len(), |ui, range| {
                        for &at in &self.visible[range] {
                            if self.row(ui, t, at as usize) {
                                toggled = Some(at as usize);
                            }
                        }
                    });
            });
        if let Some(at) = toggled {
            self.ticked[at] = !self.ticked[at];
            self.update();
        }
    }

    /// Returns whether it was clicked.
    fn row(&self, ui: &mut Ui, t: &Theme, at: usize) -> bool {
        const SIZE: f32 = 86.0;
        const STATE: f32 = 150.0;
        let n = self.all.rows()[at];
        let item = self.all.get(n);
        let can = self.all.can_sync(n);
        let size = vec2(ui.available_width(), ROW);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let sense = if can { Sense::click() } else { Sense::hover() };
        // The row stays the same one when others above it are hidden.
        let resp = ui.interact(rect, ui.scope_id().with(("row", n)), sense);
        let name_side = if item.left.is_some() {
            Side::Left
        } else {
            Side::Right
        };
        let path = self.all.relative(n, name_side).display().to_string();
        let state = state_text(item.state);
        let label = format!("{path}, {state}");
        if can {
            widgets::describe_selected(&resp, Role::CheckBox, self.ticked[at], &label);
            if resp.gained_focus() {
                resp.scroll_to_me(None);
            }
        } else {
            widgets::describe(&resp, Role::Label, &label);
        }
        widgets::paint_state(ui, t, rect, &resp, false);
        let mid = rect.center().y;
        if can {
            let square =
                Rect::from_center_size(pos2(rect.left() + 13.0, mid), egui::Vec2::splat(16.0));
            let on = self.ticked[at];
            let fill = if on { t.accent } else { t.bg };
            let edge = if on {
                Color32::TRANSPARENT
            } else {
                t.text_faint
            };
            ui.painter().rect(
                square,
                5,
                fill,
                egui::Stroke::new(1.0, edge),
                egui::StrokeKind::Inside,
            );
            if on {
                icons::paint(
                    ui.painter(),
                    square.center(),
                    Icon::Check,
                    10.0,
                    t.on_accent,
                );
            }
        }
        let is_folder = item.is_folder();
        let icon = if is_folder {
            Icon::Folder
        } else {
            Icon::Document
        };
        icons::paint(
            ui.painter(),
            pos2(rect.left() + 38.0, mid),
            icon,
            13.0,
            t.text_dim,
        );
        let font = widgets::body(ui);
        let right = rect.right() - 6.0;
        let from = rect.left() + 52.0;
        let width = right - from - 2.0 * SIZE - STATE - 8.0;
        let shown = widgets::fitting_path(ui, &path, &font, width);
        widgets::line(ui, pos2(from, mid), &shown, font.clone(), t.text, width);
        let contents = self.all.contents(n);
        let bytes = |side| {
            let found = item.on(side)?;
            match found.kind {
                Kind::File => Some(format::size(found.size)),
                Kind::Folder if can => Some(format::size(contents.bytes)),
                _ => None,
            }
        };
        let small = widgets::small(ui);
        let mut x = right;
        let mut column = |text: &str, width: f32, color: Color32| {
            let text_width = widgets::text_width(ui, text, small.clone()).min(width - 8.0);
            let left = pos2(x - text_width, mid);
            widgets::line(ui, left, text, small.clone(), color, width - 8.0);
            x -= width;
        };
        column(&bytes(Side::Right).unwrap_or_default(), SIZE, t.text_dim);
        column(state, STATE, state_color(t, item.state));
        column(&bytes(Side::Left).unwrap_or_default(), SIZE, t.text_dim);
        let clicked = resp.clicked();
        resp.on_hover_ui(|ui| {
            ui.label(&path);
            for (text, side) in [(tr("Left:"), Side::Left), (tr("Right:"), Side::Right)] {
                let Some(found) = item.on(side) else { continue };
                let facts = if found.kind == Kind::File {
                    let date = format_time(found.modified);
                    format!("{}, {date}", format::size(found.size))
                } else if can {
                    amount(contents.files, contents.folders, contents.bytes)
                } else {
                    continue;
                };
                ui.label(format!("{text} {facts}"));
            }
            if self.all.is_partial(n) {
                ui.label(tr("Something in this folder could not be compared."));
            }
        });
        clicked
    }
}

/// Chip that is on or off. Returns whether it was clicked.
fn filter(ui: &mut Ui, t: &Theme, on: bool, text: &str, tip: &str) -> bool {
    let font = widgets::small(ui);
    let width = widgets::text_width(ui, text, font.clone()) + 24.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 28.0), Sense::click());
    widgets::describe_selected(&resp, Role::CheckBox, on, text);
    let (fill, ink) = if on {
        (t.accent, t.on_accent)
    } else {
        (t.field, t.text_dim)
    };
    let edge = match (resp.has_focus(), resp.hovered()) {
        (true, _) => t.text,
        (_, true) => t.text_faint,
        _ => Color32::TRANSPARENT,
    };
    ui.painter().rect(
        rect,
        widgets::PILL,
        fill,
        egui::Stroke::new(1.5, edge),
        egui::StrokeKind::Inside,
    );
    ui.painter()
        .text(rect.center(), egui::Align2::CENTER_CENTER, text, font, ink);
    let clicked = resp.clicked();
    resp.on_hover_text(tip);
    clicked
}
