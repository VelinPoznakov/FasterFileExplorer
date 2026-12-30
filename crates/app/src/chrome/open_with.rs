//! "Open with" on macOS, which has no such window for other programs.
use super::dialogs::{buttons, title};
use super::icons::Icon;
use super::theme::Theme;
use super::tools::Tool;
use super::widgets::{self, plain_button, primary_button};
use super::worker::{Job, Poll};
use crate::pictures::Pic;
use crate::state::App;
use eframe::egui::accesskit::Role;
use eframe::egui::{self, Id, Key, Modifiers, Rect, Sense, Ui, pos2, vec2};
use fx_core::i18n::{tr, tr_msg, trf};
use fx_shell::images::ImageKey;
use fx_shell::launch::{self, Program};
use std::path::PathBuf;

const ROW: f32 = 40.0;
const ROWS: f32 = 7.0;

type Found = Result<Vec<Program>, String>;

pub struct OpenWith {
    path: PathBuf,
    job: Option<Job<Found>>,
    found: Option<Found>,
    selected: usize,
    /// All programs, not only those that say that they can open it.
    all: bool,
    /// The selected row has to be brought into view.
    scroll: bool,
    /// Top of what is visible in the list.
    offset: f32,
    /// The keyboard still has to be given to the button that opens the item.
    focus: bool,
}

impl OpenWith {
    pub fn new(ctx: &egui::Context, path: PathBuf) -> Self {
        let mut dialog = Self::waiting_for(path, None);
        dialog.look_up(ctx);
        dialog
    }

    fn waiting_for(path: PathBuf, job: Option<Job<Found>>) -> Self {
        Self {
            path,
            job,
            found: None,
            selected: 0,
            all: false,
            scroll: false,
            offset: 0.0,
            focus: true,
        }
    }

    fn look_up(&mut self, ctx: &egui::Context) {
        let (path, all) = (self.path.clone(), self.all);
        self.found = None;
        (self.selected, self.offset) = (0, 0.0);
        self.job = Some(Job::spawn(ctx, "programs", move |_| {
            if all {
                Ok(launch::all_programs())
            } else {
                launch::programs_for(&path)
            }
        }));
    }

    fn pump(&mut self) {
        let result = match self.job.as_ref().map(Job::poll) {
            Some(Poll::Ready(found)) => found,
            Some(Poll::Lost) => Err(tr("The programs could not be looked up.").into()),
            _ => return,
        };
        self.job = None;
        self.found = Some(result);
    }

    fn programs(&self) -> &[Program] {
        match &self.found {
            Some(Ok(list)) => list,
            _ => &[],
        }
    }

    fn keys(&mut self, ui: &Ui) {
        let last = self.programs().len().saturating_sub(1);
        let page = ROWS as usize - 1;
        let mut to = self.selected;
        ui.input_mut(|i| {
            let mut pressed = |key| i.consume_key(Modifiers::NONE, key);
            if pressed(Key::ArrowDown) {
                to = to.saturating_add(1);
            }
            if pressed(Key::ArrowUp) {
                to = to.saturating_sub(1);
            }
            if pressed(Key::PageDown) {
                to = to.saturating_add(page);
            }
            if pressed(Key::PageUp) {
                to = to.saturating_sub(page);
            }
            if pressed(Key::Home) {
                to = 0;
            }
            if pressed(Key::End) {
                to = last;
            }
        });
        let to = to.min(last);
        if to != self.selected {
            self.selected = to;
            self.scroll = true;
        }
    }

    /// Returns whether a program was double-clicked.
    fn list(&mut self, ui: &mut Ui, app: &mut App, t: &Theme) -> bool {
        let height = (ui.ctx().content_rect().height() - 300.0).clamp(ROW, ROW * ROWS);
        let mut start = false;
        egui::Frame::new()
            .fill(t.field)
            .corner_radius(t.radius())
            .inner_margin(4)
            .show(ui, |ui| {
                // The same size in every state, so that nothing moves under the pointer.
                ui.set_min_size(vec2(ui.available_width(), height));
                let count = self.programs().len();
                if count == 0 {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        self.instead_of_programs(ui, t);
                    });
                    return;
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut area = egui::ScrollArea::vertical()
                    .id_salt(("open-with", self.all))
                    .max_height(height)
                    .min_scrolled_height(height)
                    .auto_shrink([false, false]);
                if std::mem::take(&mut self.scroll) {
                    let top = self.selected as f32 * ROW;
                    let offset = self.offset.clamp((top + ROW - height).max(0.0), top);
                    area = area.vertical_scroll_offset(offset);
                }
                let out = area.show_rows(ui, ROW, count, |ui, range| {
                    for n in range {
                        start |= self.row(ui, app, t, n);
                    }
                });
                self.offset = out.state.clamped_offset().y;
            });
        start
    }

    fn instead_of_programs(&self, ui: &mut Ui, t: &Theme) {
        match &self.found {
            None => {
                widgets::spinner(ui, t);
                widgets::dim(ui, t, tr("Looking for programs..."));
            }
            Some(Err(e)) => {
                let text = egui::RichText::new(tr_msg(e)).color(t.danger);
                ui.add(egui::Label::new(text).wrap());
            }
            Some(Ok(_)) => {
                let text = tr(
                    "No program says that it can open this item. You can choose one from all programs.",
                );
                ui.add(egui::Label::new(egui::RichText::new(text).color(t.text_dim)).wrap());
            }
        }
    }

    fn row(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, n: usize) -> bool {
        let Some(program) = self.programs().get(n).cloned() else {
            return false;
        };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        // Not reached by Tab: the arrow keys choose, as in every list.
        let sense = Sense::CLICK;
        let resp = ui.interact(
            rect,
            Id::unique(("program", program.path.as_os_str())),
            sense,
        );
        let selected = n == self.selected;
        widgets::paint_state(ui, t, rect, &resp, selected);
        let pick = |ink| if selected { t.on_accent } else { ink };
        let icon = Rect::from_center_size(
            pos2(rect.left() + 24.0, rect.center().y),
            egui::Vec2::splat(28.0),
        );
        let key = ImageKey::Item {
            path: program.path.clone(),
            px: widgets::px(ui, icon.width()),
        };
        widgets::file_image(ui, &mut app.images, icon, &key, Pic::App);
        let left = icon.right() + 10.0;
        let room = rect.right() - 10.0 - left;
        let default = tr("Default");
        let mark = if program.is_default {
            widgets::text_width(ui, default, widgets::small(ui)) + 10.0
        } else {
            0.0
        };
        widgets::line(
            ui,
            pos2(left, rect.top() + 13.0),
            &program.name,
            widgets::body(ui),
            pick(t.text),
            room - mark,
        );
        // Two programs can have the same name.
        let folder = program.path.parent().unwrap_or(&program.path);
        widgets::line(
            ui,
            pos2(left, rect.top() + 28.0),
            &folder.to_string_lossy(),
            widgets::small(ui),
            pick(t.text_dim),
            room,
        );
        if program.is_default {
            ui.painter().text(
                pos2(rect.right() - 10.0, rect.top() + 13.0),
                egui::Align2::RIGHT_CENTER,
                default,
                widgets::small(ui),
                pick(t.accent_text),
            );
        }
        let label = if program.is_default {
            trf("{name}, default", &[("name", &program.name)])
        } else {
            program.name
        };
        widgets::describe_selected(&resp, Role::ListItem, selected, &label);
        if resp.clicked() {
            self.selected = n;
        }
        resp.double_clicked()
    }
}

impl Tool for OpenWith {
    fn width(&self) -> f32 {
        460.0
    }

    fn show(&mut self, ui: &mut Ui, app: &mut App, t: &Theme, _: bool) -> bool {
        self.pump();
        self.keys(ui);
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        let heading = trf("Open \"{name}\" with", &[("name", &name.display())]);
        title(ui, t, Icon::OpenWith, t.accent_text, &heading);
        let double_clicked = self.list(ui, app, t);
        ui.add_space(8.0);
        let mut all = self.all;
        if widgets::check(ui, t, &mut all, tr("Show all programs")).clicked() {
            self.all = all;
            self.look_up(ui.ctx());
        }
        let ready = !self.programs().is_empty();
        let (open, cancel) = buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel"), true);
            (primary_button(ui, t, tr("Open"), ready), cancel)
        });
        if ready && std::mem::take(&mut self.focus) {
            open.request_focus();
        }
        if ready && (open.clicked() || double_clicked) {
            let (path, program) = (
                self.path.clone(),
                self.programs()[self.selected].path.clone(),
            );
            app.chrome.fire(ui.ctx(), "open-with", move || {
                launch::open_with_program(&path, &program)
            });
            return true;
        }
        cancel.clicked()
    }
}

/// Nothing is opened here: neither the item nor the programs exist.
#[cfg(test)]
mod tests {
    use super::super::tools::testing::show;
    use super::*;
    use eframe::egui::accesskit::Toggled;
    use egui_kittest::kittest::{NodeT, Queryable};

    fn dialog(count: usize) -> OpenWith {
        let program = |n: usize| Program {
            name: format!("Program {n}"),
            path: format!("/none/{n}.app").into(),
            is_default: n == 0,
        };
        OpenWith {
            found: Some(Ok((0..count).map(program).collect())),
            ..OpenWith::waiting_for("/none/text.txt".into(), None)
        }
    }

    #[test]
    fn the_keyboard_chooses() {
        let mut ui = show(dialog(30));
        ui.get_by_label("Open \"text.txt\" with");
        assert!(ui.get_by_label("Open").is_focused());
        let is_selected = |ui: &egui_kittest::Harness<_>, label: &str| {
            let row = ui.query_by_label(label);
            row.is_some_and(|r| r.accesskit_node().toggled() == Some(Toggled::True))
        };
        assert!(is_selected(&ui, "Program 0, default"));
        ui.key_press(Key::ArrowDown);
        ui.run_steps(3);
        assert!(is_selected(&ui, "Program 1"));
        assert!(!is_selected(&ui, "Program 0, default"));
        // Rows that were not visible are brought into view.
        ui.key_press(Key::End);
        ui.run_steps(5);
        assert!(is_selected(&ui, "Program 29"));
        ui.key_press(Key::Home);
        ui.run_steps(5);
        assert!(is_selected(&ui, "Program 0, default"));
        ui.key_press(Key::Enter);
        ui.run_steps(3);
        assert!(ui.state().closed);
    }

    #[test]
    fn a_click_only_selects() {
        let mut ui = show(dialog(3));
        ui.get_by_label("Program 2").click();
        ui.run_steps(3);
        assert!(!ui.state().closed);
        let row = ui.get_by_label("Program 2");
        assert_eq!(row.accesskit_node().toggled(), Some(Toggled::True));
        ui.get_by_label("Cancel").click();
        ui.run_steps(3);
        assert!(ui.state().closed);
    }

    #[test]
    fn without_a_program() {
        for (found, text) in [
            (Ok(Vec::new()), "No program says"),
            (Err("Not there.".into()), "Not there."),
        ] {
            let mut ui = show(OpenWith {
                found: Some(found),
                ..dialog(0)
            });
            ui.get_by_label_contains(text);
            assert!(ui.get_by_label("Open").accesskit_node().is_disabled());
            ui.key_press(Key::Enter);
            ui.key_press(Key::ArrowDown);
            ui.run_steps(3);
            assert!(!ui.state().closed);
            ui.get_by_label("Show all programs");
        }
    }
}
