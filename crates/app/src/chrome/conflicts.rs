//! Asks what to do when files that are copied or moved exist already.
use super::dialogs::{Dialog, title};
use super::fonts::medium;
use super::icons::{self, Icon};
use super::theme::Theme;
use super::widgets::{self, danger_button, plain_button, primary_button};
use crate::state::App;
use eframe::egui::{
    self, Align2, Id, Key, Modifiers, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    accesskit::Role, pos2, vec2,
};
use fx_core::format;
use fx_core::i18n::{msg, tr, trc, trf, trn};
use fx_core::ops::{Conflict, ConflictSide, OpControl, Resolution};
use fx_shell::system::format_time;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const ROW: f32 = 62.0;
/// The dialog appears unasked: a key meant for something else must not answer it.
const DEAF: f64 = 0.5;

pub struct Conflicts {
    control: Arc<OpControl>,
    list: Arc<Vec<Conflict>>,
    choices: Vec<Resolution>,
    /// Folder that contains all targets.
    folder: PathBuf,
    /// Folder meets file: cannot be replaced.
    mismatches: usize,
    /// egui time when first shown.
    since: Option<f64>,
}

/// The deepest folder all targets are in.
fn common_folder(list: &[Conflict]) -> PathBuf {
    let mut common: Option<PathBuf> = None;
    for dir in list.iter().filter_map(|c| c.target.path.parent()) {
        match &mut common {
            None => common = Some(dir.to_path_buf()),
            Some(c) => while !fx_core::location::is_same_or_inside(dir, c) && c.pop() {},
        }
    }
    common.unwrap_or_default()
}

/// Some file systems store times in steps of two seconds, so a smaller difference means nothing.
fn is_newer(a: &ConflictSide, b: &ConflictSide) -> bool {
    a.modified > b.modified.saturating_add(2 * 10_000_000)
}

/// Replace only what is older than the new file; everything else stays.
fn replace_older(c: &Conflict) -> Resolution {
    if c.can_replace() && is_newer(&c.source, &c.target) {
        Resolution::Replace
    } else {
        Resolution::Skip
    }
}

/// Open the dialog for the first operation that is waiting, once nothing else has the user's attention.
pub fn pump(app: &mut App) {
    if app.chrome.dialogs.is_open() || app.chrome.palette.is_some() || app.chrome.menus.is_open() {
        return;
    }
    let asking = app
        .ops
        .iter()
        .filter(|o| !o.handle.control.is_cancelled())
        .find_map(|o| Some((Arc::clone(&o.handle.control), o.handle.control.question()?)));
    if let Some((control, list)) = asking {
        app.chrome.address.cancel();
        app.chrome
            .dialogs
            .open(Dialog::Conflicts(Box::new(Conflicts::new(control, list))));
    }
}

impl Conflicts {
    fn new(control: Arc<OpControl>, list: Arc<Vec<Conflict>>) -> Self {
        Self {
            choices: vec![Resolution::Skip; list.len()],
            folder: common_folder(&list),
            mismatches: list.iter().filter(|c| !c.can_replace()).count(),
            control,
            list,
            since: None,
        }
    }

    /// Give up the whole operation.
    pub fn cancel(&self) {
        self.control.cancel();
    }

    fn answer(&self, choose: impl Fn(&Conflict) -> Resolution) -> bool {
        self.control.answer(self.list.iter().map(choose).collect());
        true
    }

    /// Returns true when the dialog is done.
    pub fn show(&mut self, ui: &mut Ui, t: &Theme, fresh: bool) -> bool {
        let current = self.control.question();
        if self.control.is_cancelled() || !current.is_some_and(|c| Arc::ptr_eq(&c, &self.list)) {
            return true;
        }
        let now = ui.input(|i| i.time);
        if now - *self.since.get_or_insert(now) < DEAF {
            ui.input_mut(|i| {
                i.consume_key(Modifiers::NONE, Key::Enter);
                i.consume_key(Modifiers::NONE, Key::Space);
            });
        }
        let n = self.list.len();
        let folder = super::sidebar::folder_label(&self.folder);
        let heading = trn(
            n as u64,
            "{n} file already exists in {folder}",
            "{n} files already exist in {folder}",
            &[("folder", &folder)],
        );
        title(ui, t, Icon::Warning, t.accent_text, &heading);
        let note = match self.mismatches {
            0 => tr("What should happen to the files that are there already?").to_owned(),
            m => trn(
                m as u64,
                "One of them meets a folder of the same name and cannot be replaced.",
                "{n} of them meet a folder of the same name and cannot be replaced.",
                &[],
            ),
        };
        widgets::dim(ui, t, note);
        ui.add_space(6.0);
        if self.quick(ui, t, fresh) {
            return true;
        }
        ui.add_space(8.0);
        self.rows(ui, t);
        self.footer(ui, t)
    }

    /// Decisions for all files at once. "Skip all" changes nothing and is the default.
    fn quick(&self, ui: &mut Ui, t: &Theme, fresh: bool) -> bool {
        ui.horizontal_wrapped(|ui| {
            let skip = primary_button(ui, t, tr("Skip all"), true);
            if fresh {
                skip.request_focus();
            }
            if skip.clicked() {
                return self.answer(|_| Resolution::Skip);
            }
            if plain_button(ui, tr("Keep both"), true).clicked() {
                return self.answer(|_| Resolution::KeepBoth);
            }
            let possible = self.mismatches < self.list.len();
            if plain_button(ui, tr("Only replace older ones"), possible).clicked() {
                return self.answer(replace_older);
            }
            danger_button(ui, t, tr("Replace all"), possible).clicked()
                && self.answer(|_| Resolution::Replace)
        })
        .inner
    }

    fn footer(&self, ui: &mut Ui, t: &Theme) -> bool {
        let count = |r: Resolution| self.choices.iter().filter(|c| **c == r).count() as u64;
        let (replace, both) = (count(Resolution::Replace), count(Resolution::KeepBoth));
        let skip = self.list.len() as u64 - replace - both;
        ui.add_space(4.0);
        widgets::dim(
            ui,
            t,
            trf(
                "Chosen: {replace} replace, {skip} skip, {both} keep both",
                &[
                    ("replace", &format::count(replace)),
                    ("skip", &format::count(skip)),
                    ("both", &format::count(both)),
                ],
            ),
        );
        let (apply, cancel) = super::dialogs::buttons(ui, |ui| {
            let cancel = plain_button(ui, tr("Cancel operation"), true);
            (
                primary_button(ui, t, tr("Use these choices"), replace + both > 0),
                cancel,
            )
        });
        if apply.clicked() {
            self.control.answer(self.choices.clone());
            return true;
        }
        if cancel.clicked() {
            self.cancel();
            return true;
        }
        false
    }

    fn rows(&mut self, ui: &mut Ui, t: &Theme) {
        let screen = ui.ctx().content_rect().height();
        let height = (screen - 400.0)
            .clamp(ROW, ROW * 5.5)
            .min(self.list.len() as f32 * ROW);
        let mut changed: Option<(usize, Resolution)> = None;
        egui::Frame::new()
            .fill(t.field)
            .corner_radius(t.radius())
            .inner_margin(4)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                egui::ScrollArea::vertical()
                    .id_salt("conflicts")
                    .max_height(height)
                    .min_scrolled_height(height)
                    .auto_shrink([false, true])
                    .show_rows(ui, ROW, self.list.len(), |ui, range| {
                        for n in range {
                            let (rect, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), ROW),
                                Sense::hover(),
                            );
                            if let Some(r) =
                                row(ui, t, n, &self.list[n], self.choices[n], &self.folder, rect)
                            {
                                changed = Some((n, r));
                            }
                        }
                    });
            });
        if let Some((n, r)) = changed {
            self.choices[n] = r;
        }
    }
}

fn row(
    ui: &Ui,
    t: &Theme,
    n: usize,
    c: &Conflict,
    choice: Resolution,
    folder: &Path,
    rect: Rect,
) -> Option<Resolution> {
    let left = rect.left() + 8.0;
    let choices_w = 246.0_f32.min(rect.width() * 0.5);
    let room = rect.width() - choices_w - 20.0;
    let shown = c.target.path.strip_prefix(folder).unwrap_or(&c.target.path);
    let name = shown.to_string_lossy();
    widgets::line(
        ui,
        pos2(left, rect.top() + 12.0),
        &name,
        medium(13.0),
        t.text,
        room,
    );
    side(
        ui,
        t,
        pos2(left, rect.top() + 31.0),
        trc("New", "conflict"),
        &c.source,
        &c.target,
        room,
    );
    side(
        ui,
        t,
        pos2(left, rect.top() + 47.0),
        trc("Existing", "conflict"),
        &c.target,
        &c.source,
        room,
    );
    ui.painter()
        .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, t.line));

    let mut picked = None;
    let width = choices_w / 3.0;
    for (i, (r, short, long)) in [
        (Resolution::Skip, tr("Skip"), msg("Skip {name}")),
        (Resolution::KeepBoth, tr("Both"), msg("Keep both of {name}")),
        (Resolution::Replace, tr("Replace"), msg("Replace {name}")),
    ]
    .into_iter()
    .enumerate()
    {
        let at = pos2(
            rect.right() - choices_w + i as f32 * width,
            rect.top() + 16.0,
        );
        let r_rect = Rect::from_min_size(at, vec2(width - 4.0, 30.0));
        let enabled = r != Resolution::Replace || c.can_replace();
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(r_rect, Id::unique(("conflict", n, i)), sense);
        segment(ui, t, r_rect, &resp, short, choice == r, enabled);
        let label = trf(long, &[("name", &name)]);
        resp.widget_info(|| {
            egui::WidgetInfo::selected(Role::RadioButton, enabled, choice == r, &label)
        });
        if resp.clicked() {
            picked = Some(r);
        }
    }
    picked
}

fn segment(ui: &Ui, t: &Theme, rect: Rect, resp: &Response, text: &str, on: bool, enabled: bool) {
    let (fill, ink) = if on {
        (t.accent, t.on_accent)
    } else if resp.hovered() && enabled {
        (t.hover, t.text)
    } else {
        (t.raised, t.text)
    };
    let ink = if enabled {
        ink
    } else {
        ink.gamma_multiply(0.4)
    };
    let line = if resp.has_focus() {
        Stroke::new(1.5, if on { t.text } else { t.accent_text })
    } else {
        Stroke::new(1.0, t.line)
    };
    ui.painter()
        .rect(rect, widgets::PILL, fill, line, StrokeKind::Inside);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        widgets::small(ui),
        ink,
    );
}

/// "New   1.2 MB, 29.12.2026 13:37   newer, larger"
fn side(
    ui: &Ui,
    t: &Theme,
    at: egui::Pos2,
    label: &str,
    this: &ConflictSide,
    other: &ConflictSide,
    room: f32,
) {
    let font = widgets::small(ui);
    let mut x = at.x;
    let end = at.x + room;
    icons::paint(
        ui.painter(),
        pos2(x + 6.0, at.y),
        if this.is_dir {
            Icon::Folder
        } else {
            Icon::Document
        },
        11.0,
        t.text_dim,
    );
    x += 18.0;
    widgets::line(ui, pos2(x, at.y), label, font.clone(), t.text_dim, 60.0);
    x += 60.0;
    let facts = if this.is_dir {
        trf("Folder, {time}", &[("time", &format_time(this.modified))])
    } else {
        format!(
            "{}, {}",
            format::size(this.size),
            format_time(this.modified)
        )
    };
    x += widgets::line(ui, pos2(x, at.y), &facts, font.clone(), t.text, end - x) + 10.0;
    let mut marks = Vec::new();
    if is_newer(this, other) {
        marks.push(tr("newer"));
    }
    if !this.is_dir && !other.is_dir && this.size > other.size {
        marks.push(tr("larger"));
    }
    if !marks.is_empty() && x < end {
        widgets::line(
            ui,
            pos2(x, at.y),
            &marks.join(", "),
            font,
            t.accent_text,
            end - x,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conflict(target: &str, new: u64, old: u64, dir: bool) -> Conflict {
        let side = |path: &str, modified, is_dir| ConflictSide {
            path: path.into(),
            is_dir,
            size: 1,
            modified,
        };
        Conflict {
            source: side("S:\\x", new, false),
            target: side(target, old, dir),
        }
    }

    #[test]
    fn common_folder_of_nested_targets() {
        let list = [
            conflict("C:\\a\\b\\1", 0, 0, false),
            conflict("C:\\a\\b\\c\\2", 0, 0, false),
            conflict("C:\\a\\d\\3", 0, 0, false),
        ];
        assert_eq!(common_folder(&list[..2]), Path::new("C:\\a\\b"));
        assert_eq!(common_folder(&list), Path::new("C:\\a"));
        assert_eq!(common_folder(&[]), PathBuf::new());
        let apart = [
            conflict("C:\\a\\1", 0, 0, false),
            conflict("D:\\a\\1", 0, 0, false),
        ];
        common_folder(&apart);
    }

    #[test]
    fn only_older_files_are_replaced() {
        assert_eq!(
            replace_older(&conflict("t", 90_000_000, 1, false)),
            Resolution::Replace
        );
        assert_eq!(
            replace_older(&conflict("t", 10_000_000, 1, false)),
            Resolution::Skip
        );
        assert_eq!(
            replace_older(&conflict("t", 1, 90_000_000, false)),
            Resolution::Skip
        );
        assert_eq!(
            replace_older(&conflict("t", 90_000_000, 1, true)),
            Resolution::Skip
        );
    }
}
