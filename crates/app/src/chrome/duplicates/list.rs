//! The list of the groups found. Only the rows on screen are drawn.
use super::marks::{Line, Marks};
use crate::chrome::icons::{self, Icon};
use crate::chrome::theme::Theme;
use crate::chrome::{fonts::medium, widgets};
use eframe::egui::{
    self, CornerRadius, EventFilter, Key, Modifiers, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    accesskit::Role, pos2, vec2,
};
use fx_core::format;
use fx_core::i18n::{tr, trf, trn};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

const ROW: f32 = 28.0;
const BOX: f32 = 18.0;

pub struct List {
    pub marks: Marks,
    /// Folders are shown from here on.
    root: PathBuf,
    /// Line that the keyboard works on.
    cursor: usize,
    /// The cursor has been moved with the keyboard.
    follow: bool,
    /// How far the rows were scrolled in the last frame.
    offset: f32,
}

impl List {
    pub fn new(marks: Marks, root: PathBuf) -> Self {
        Self {
            marks,
            root,
            cursor: 1,
            follow: false,
            offset: 0.0,
        }
    }

    pub fn forget(&mut self, gone: &HashSet<PathBuf>) {
        self.marks.forget(gone);
        self.cursor = 1;
        self.follow = true;
    }

    /// Returns a file that is to be shown in its folder.
    pub fn show(&mut self, ui: &mut Ui, t: &Theme, height: f32, focus: bool) -> Option<PathBuf> {
        let id = ui.make_persistent_id("duplicates-list");
        let mut reveal = None;
        let frame = egui::Frame::new()
            .fill(t.field)
            .corner_radius(t.radius())
            .inner_margin(6);
        let inner = frame.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            // Below the rows, so that those get the clicks.
            let area = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), height));
            let resp = ui.interact(area, id, Sense::click());
            if focus {
                resp.request_focus();
            }
            let page = (height / ROW) as usize;
            if resp.has_focus() {
                reveal = self.keys(ui, &resp, page);
            }
            let mut scroll = egui::ScrollArea::vertical()
                .id_salt("duplicates-rows")
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false]);
            if std::mem::take(&mut self.follow) {
                let top = self.cursor as f32 * ROW;
                // The heading of the group stays in sight as well.
                let highest = (top - ROW).max(0.0);
                let lowest = (top + ROW - height).max(0.0);
                scroll =
                    scroll.vertical_scroll_offset(self.offset.clamp(lowest.min(highest), highest));
            }
            let shown = scroll.show_rows(ui, ROW, self.marks.lines().len(), |ui, range| {
                for line in range {
                    if self.row(ui, t, line, &resp) {
                        reveal = self.marks.file(line).map(|f| f.path.clone());
                    }
                }
            });
            self.offset = shown.state.clamped_offset().y;
            resp
        });
        let resp = inner.inner;
        widgets::describe(&resp, Role::ListBox, &self.spoken());
        if resp.has_focus() {
            let ring = Stroke::new(1.5, t.accent_text);
            let rect = inner.response.rect;
            ui.painter()
                .rect_stroke(rect, t.radius(), ring, StrokeKind::Inside);
        }
        reveal
    }

    /// What a screen reader says about the line with the cursor.
    fn spoken(&self) -> String {
        let name = tr("Equal files");
        match self.marks.file(self.cursor) {
            Some(file) => format!("{name}: {}", file.path.display()),
            None => name.to_owned(),
        }
    }

    fn keys(&mut self, ui: &Ui, resp: &Response, page: usize) -> Option<PathBuf> {
        let filter = EventFilter {
            vertical_arrows: true,
            ..EventFilter::default()
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, filter));
        let last = self.marks.lines().len().saturating_sub(1);
        let pressed = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        let before = self.cursor;
        let mut to = self.cursor;
        let mut down = true;
        if pressed(Key::ArrowDown) {
            to += 1;
        }
        if pressed(Key::PageDown) {
            to += page;
        }
        if pressed(Key::End) {
            to = last;
        }
        for (key, step) in [(Key::ArrowUp, 1), (Key::PageUp, page), (Key::Home, last)] {
            if pressed(key) {
                to = to.saturating_sub(step);
                down = false;
            }
        }
        to = to.clamp(1.min(last), last);
        // Headings are passed over. The first line is one, the last one never is.
        if self.marks.lines().get(to).is_some_and(|l| l.file.is_none()) {
            to = if down { to + 1 } else { to - 1 };
        }
        if to != before {
            self.cursor = to;
            self.follow = true;
        }
        if pressed(Key::Space) {
            self.marks.toggle(self.cursor);
        }
        let file = self.marks.file(self.cursor);
        file.filter(|_| pressed(Key::Enter)).map(|f| f.path.clone())
    }

    /// Returns whether the file is to be shown in its folder.
    fn row(&mut self, ui: &mut Ui, t: &Theme, line: usize, list: &Response) -> bool {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, ROW), Sense::hover());
        let Some(&Line { group, file }) = self.marks.lines().get(line) else {
            return false;
        };
        let id = list.id.with(line);
        let group = &self.marks.groups()[group];
        let size = format::size(group.size);
        let Some(file) = file.and_then(|n| group.files.get(n)) else {
            let text = trn(
                group.files.len() as u64,
                "{n} equal file of {size}",
                "{n} equal files of {size}",
                &[("size", &size)],
            );
            let spare = trf(
                "up to {size} can be freed",
                &[("size", &format::size(group.spare()))],
            );
            heading(ui, t, rect, id, &text, &spare);
            return false;
        };
        let resp = ui.interact(rect, id, Sense::CLICK);
        if self.cursor == line && list.has_focus() {
            ui.painter().rect_filled(rect, t.radius(), t.tint());
        }
        widgets::paint_state(ui, t, rect, &resp, false);

        let (marked, enabled) = (self.marks.is_marked(line), self.marks.can_change(line));
        let place = pos2(rect.left() + 8.0 + BOX / 2.0, rect.center().y);
        let square = Rect::from_center_size(place, egui::Vec2::splat(BOX));
        let hit = Rect::from_center_size(place, egui::Vec2::splat(ROW));
        let mark = ui.interact(hit, id.with("mark"), Sense::CLICK);
        paint_box(ui, t, square, marked, enabled, mark.hovered());
        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
        let folder = file.path.parent().unwrap_or(Path::new(""));
        let below = match folder.strip_prefix(&self.root) {
            Ok(below) if !below.as_os_str().is_empty() => below.display().to_string(),
            _ => folder.display().to_string(),
        };
        let folder = folder.display().to_string();
        let what = trf(
            "Delete {name} in {folder}",
            &[("name", &name), ("folder", &folder)],
        );
        mark.widget_info(|| egui::WidgetInfo::selected(Role::CheckBox, enabled, marked, &what));
        let why = if enabled {
            file.extras.then(extras_note)
        } else if self.marks.is_locked() {
            Some(tr("Nothing can be removed here."))
        } else if file.shared {
            Some(tr(
                "This file has several names (hard links). Deleting one of them frees nothing.",
            ))
        } else {
            Some(tr("One file of each group always stays."))
        };

        let (body, small) = (widgets::body(ui), widgets::small(ui));
        let left = square.right() + 10.0;
        let show = Rect::from_center_size(
            pos2(rect.right() - 16.0, rect.center().y),
            egui::Vec2::splat(ROW - 4.0),
        );
        let date_width = 130.0;
        let date = show.left() - 8.0 - date_width;
        let name_width = (date - left) * 0.42;
        let y = rect.center().y;
        widgets::line(ui, pos2(left, y), &name, body, t.text, name_width - 10.0);
        let mut room = date - left - name_width - 10.0;
        if file.extras {
            room -= 22.0;
            let at = Rect::from_center_size(pos2(date - 16.0, y), egui::Vec2::splat(18.0));
            icons::paint(ui.painter(), at.center(), Icon::Info, 13.0, t.accent_text);
            let note = ui.interact(at, id.with("note"), Sense::hover());
            widgets::describe(&note, Role::Label, extras_note());
            note.on_hover_text(extras_note());
        }
        let short = widgets::fitting_path(ui, &below, &small, room);
        let at = pos2(left + name_width, y);
        widgets::line(ui, at, &short, small.clone(), t.text_dim, room);
        let time = fx_shell::system::format_time(file.modified);
        widgets::line(ui, pos2(date, y), &time, small, t.text_dim, date_width);

        let button = ui.interact(show, id.with("show"), Sense::CLICK);
        widgets::paint_round(ui, t, show, &button, false);
        let ink = if resp.hovered() || button.hovered() {
            t.accent_text
        } else {
            t.text_faint
        };
        icons::paint(ui.painter(), show.center(), Icon::Folder, 13.0, ink);
        widgets::describe(&button, Role::Button, tr("Open file location"));
        let all = format!("{name}\n{folder}");
        let revealed = button.clicked() || resp.double_clicked();
        button.on_hover_text(tr("Open file location"));

        if mark.clicked() || resp.clicked() || resp.double_clicked() {
            self.cursor = line;
            list.request_focus();
        }
        if mark.clicked() {
            self.marks.toggle(line);
        }
        if let Some(why) = why {
            mark.on_hover_text(why);
        }
        resp.on_hover_text(all);
        revealed
    }
}

fn extras_note() -> &'static str {
    tr(
        "This file carries more than its content, for example tags, comments or further data. The equal files may lack that.",
    )
}

fn heading(ui: &Ui, t: &Theme, rect: Rect, id: egui::Id, text: &str, spare: &str) {
    let y = rect.center().y + 2.0;
    let line = Stroke::new(1.0, t.line);
    ui.painter().hline(rect.x_range(), rect.top() + 1.0, line);
    let right = widgets::elided(
        ui,
        spare,
        widgets::small(ui),
        t.text_dim,
        rect.width() / 2.0,
    );
    let at = pos2(
        rect.right() - 8.0 - right.size().x,
        y - right.size().y / 2.0,
    );
    let room = at.x - rect.left() - 20.0;
    ui.painter().galley(at, right, t.text_dim);
    let left = pos2(rect.left() + 8.0, y);
    widgets::line(ui, left, text, medium(13.0), t.text, room);
    let resp = ui.interact(rect, id, Sense::hover());
    widgets::describe(&resp, Role::Label, &format!("{text}, {spare}"));
}

fn paint_box(ui: &Ui, t: &Theme, square: Rect, on: bool, enabled: bool, hovered: bool) {
    let edge = match (on, enabled && hovered) {
        (true, _) => Stroke::NONE,
        (_, true) => Stroke::new(1.0, t.text),
        _ if enabled => Stroke::new(1.0, t.text_faint),
        _ => Stroke::new(1.0, t.text_faint.gamma_multiply(0.45)),
    };
    let fill = if on { t.accent } else { t.field };
    ui.painter().rect(
        square,
        CornerRadius::same(5),
        fill,
        edge,
        StrokeKind::Inside,
    );
    if on {
        icons::paint(
            ui.painter(),
            square.center(),
            Icon::Check,
            11.0,
            t.on_accent,
        );
    }
}

/// A path with an explanation below it.
pub fn two_lines(ui: &mut Ui, t: &Theme, height: f32, path: &str, text: &str) {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let (body, small) = (widgets::body(ui), widgets::small(ui));
    let shown = widgets::fitting_path(ui, path, &body, width - 8.0);
    let at = rect.left_center() + vec2(4.0, 0.0);
    widgets::line(ui, at - vec2(0.0, 9.0), &shown, body, t.text, width - 8.0);
    widgets::line(
        ui,
        at + vec2(0.0, 9.0),
        text,
        small,
        t.text_dim,
        width - 8.0,
    );
    widgets::describe(&resp, Role::Label, &format!("{path}. {text}"));
    resp.on_hover_text(path);
}
