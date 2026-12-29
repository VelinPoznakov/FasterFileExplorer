//! Small building blocks shared by all parts of the chrome.
use super::icons::{self, Icon};
use super::theme::Theme;
use crate::state::{App, ImageCache};
use eframe::egui::{
    self, Align2, Color32, FontId, Galley, Id, Rect, Response, Sense, Stroke, StrokeKind,
    TextStyle, Ui, WidgetInfo, accesskit::Role, pos2, vec2,
};
use fx_shell::images::ImageKey;
use std::sync::Arc;
use std::time::Duration;

/// Remember that a widget of the chrome has the keyboard focus, so that the file list leaves Enter, Space and arrows alone.
pub fn note_focus(resp: &Response) {
    if resp.has_focus() {
        let pass = resp.ctx.cumulative_pass_nr();
        resp.ctx
            .data_mut(|d| d.insert_temp(Id::unique("chrome-focus"), (pass, resp.id)));
    }
}

/// Is the focused widget one of ours?
pub fn has_noted_focus(ctx: &egui::Context) -> bool {
    let Some(focused) = ctx.memory(|m| m.focused()) else {
        return false;
    };
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, Id)>(Id::unique("chrome-focus")))
        .is_some_and(|(p, id)| id == focused && p + 2 >= pass)
}

pub fn describe(resp: &Response, role: Role, label: &str) {
    let enabled = resp.enabled();
    resp.widget_info(|| WidgetInfo::labeled(role, enabled, label));
    note_focus(resp);
}

pub fn describe_selected(resp: &Response, role: Role, selected: bool, label: &str) {
    let enabled = resp.enabled();
    resp.widget_info(|| WidgetInfo::selected(role, enabled, selected, label));
    note_focus(resp);
}

/// One line of text, cut with an ellipsis when wider than `width`.
pub fn elided(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.0));
    ui.painter().layout_job(job)
}

pub fn text_width(ui: &Ui, text: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font, Color32::WHITE)
        .size()
        .x
}

pub fn body(ui: &Ui) -> FontId {
    TextStyle::Body.resolve(ui.style())
}

pub fn small(ui: &Ui) -> FontId {
    TextStyle::Small.resolve(ui.style())
}

/// Paint one elided line, vertically centred at `left_center`. Returns the width used.
pub fn line(
    ui: &Ui,
    left_center: egui::Pos2,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> f32 {
    let galley = elided(ui, text, font, color, width);
    let size = galley.size();
    ui.painter().galley(
        pos2(left_center.x, left_center.y - size.y / 2.0),
        galley,
        color,
    );
    size.x
}

/// Background of flat buttons and rows.
pub fn paint_state(ui: &Ui, t: &Theme, rect: Rect, resp: &Response, selected: bool) {
    let fill = if selected {
        Some(if resp.hovered() {
            t.selected.gamma_multiply(1.15)
        } else {
            t.selected
        })
    } else if resp.is_pointer_button_down_on() {
        Some(t.selected_inactive)
    } else if resp.hovered() {
        Some(t.hover_strong())
    } else {
        None
    };
    if let Some(fill) = fill {
        ui.painter().rect_filled(rect, t.radius(), fill);
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            t.radius(),
            Stroke::new(1.5, t.accent),
            StrokeKind::Inside,
        );
    }
}

/// Flat square button with a glyph.
pub struct IconButton<'a> {
    pub icon: Icon,
    pub label: &'a str,
    pub shortcut: &'a str,
    pub enabled: bool,
    pub selected: bool,
    pub size: f32,
}

impl<'a> IconButton<'a> {
    pub fn new(icon: Icon, label: &'a str) -> Self {
        Self {
            icon,
            label,
            shortcut: "",
            enabled: true,
            selected: false,
            size: 32.0,
        }
    }
    pub fn shortcut(mut self, shortcut: &'a str) -> Self {
        self.shortcut = shortcut;
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn selected(mut self, on: bool) -> Self {
        self.selected = on;
        self
    }
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }
    pub fn show(self, ui: &mut Ui, t: &Theme) -> Response {
        let glyph = (self.size * 0.5).clamp(9.0, 16.0);
        ui.add_enabled_ui(self.enabled, |ui| {
            let (rect, resp) = stable(ui, egui::Vec2::splat(self.size), self.label);
            if ui.is_rect_visible(rect) {
                paint_state(ui, t, rect, &resp, self.selected);
                icons::paint(ui.painter(), rect.center(), self.icon, glyph, t.text);
            }
            describe(&resp, Role::Button, self.label);
            tooltip(resp, self.label, self.shortcut)
        })
        .inner
    }
}

/// A button whose identity depends on its label only, not on how many widgets come before it: an open menu or the keyboard
/// focus survives when neighbours appear or vanish.
fn stable(ui: &mut Ui, size: egui::Vec2, label: &str) -> (Rect, Response) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let id = ui.make_persistent_id(label);
    (rect, ui.interact(rect, id, Sense::click()))
}

/// Animations run at about 30 frames per second, and only while someone can see them.
const FRAME: Duration = Duration::from_millis(34);

/// Ask for the next frame of a running animation.
pub fn animate(ctx: &egui::Context) {
    repaint_while_visible(ctx, FRAME);
}

/// Periodic work of a window that is minimised or covered would be wasted.
pub fn repaint_while_visible(ctx: &egui::Context, after: Duration) {
    if ctx.input(|i| i.viewport().visible()) != Some(false) {
        ctx.request_repaint_after(after);
    }
}

/// Rotating arc. egui's own spinner repaints as fast as the screen does.
pub fn spinner(ui: &mut Ui, t: &Theme) -> Response {
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(18.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let start = ui.input(|i| i.time) as f32 * 5.0;
        let points = (0..=16)
            .map(|n| rect.center() + egui::Vec2::angled(start + n as f32 * 0.28) * 7.0)
            .collect();
        ui.painter().line(points, Stroke::new(2.0, t.accent));
        animate(ui.ctx());
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, "Loading"));
    resp
}

/// Thin progress bar; a wandering block while the share is unknown.
pub fn progress(ui: &mut Ui, t: &Theme, share: Option<f32>, moving: bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let r = egui::CornerRadius::same(3);
    ui.painter().rect_filled(rect, r, track(t));
    let (from, width) = match share {
        Some(s) => (0.0, rect.width() * s.clamp(0.0, 1.0)),
        None => {
            let time = if moving {
                ui.input(|i| i.time) as f32
            } else {
                0.0
            };
            if moving {
                animate(ui.ctx());
            }
            let width = rect.width() * 0.25;
            (
                (rect.width() - width) * (0.5 - 0.5 * (time * 2.5).cos()),
                width,
            )
        }
    };
    if width > 0.0 {
        let fill = Rect::from_min_size(rect.min + vec2(from, 0.0), vec2(width, rect.height()));
        ui.painter()
            .rect_filled(fill, r, if moving { t.accent } else { t.text_dim });
    }
    let value = f64::from(share.unwrap_or(0.0)) * 100.0;
    resp.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ProgressIndicator, true, "Progress");
        info.value = Some(value);
        info
    });
}

fn track(t: &Theme) -> Color32 {
    Color32::from_gray(if t.dark { 72 } else { 208 })
}

pub fn tooltip(resp: Response, label: &str, shortcut: &str) -> Response {
    let text = if shortcut.is_empty() {
        label.to_owned()
    } else {
        format!("{label} ({shortcut})")
    };
    resp.clone()
        .on_disabled_hover_text(&text)
        .on_hover_text(text)
}

/// Flat button with a glyph and a caption, optionally with a drop-down arrow.
pub struct TextButton<'a> {
    pub icon: Option<Icon>,
    pub text: &'a str,
    pub tip: &'a str,
    pub shortcut: &'a str,
    pub enabled: bool,
    pub arrow: bool,
}

impl TextButton<'_> {
    pub fn width(&self, ui: &Ui) -> f32 {
        let icon = if self.icon.is_some() { 24.0 } else { 0.0 };
        let arrow = if self.arrow { 16.0 } else { 0.0 };
        18.0 + icon + text_width(ui, self.text, body(ui)) + arrow
    }
    pub fn show(self, ui: &mut Ui, t: &Theme, height: f32) -> Response {
        let width = self.width(ui);
        ui.add_enabled_ui(self.enabled, |ui| {
            let (rect, resp) = stable(ui, vec2(width, height), self.text);
            if ui.is_rect_visible(rect) {
                paint_state(ui, t, rect, &resp, false);
                let mut x = rect.left() + 9.0;
                if let Some(icon) = self.icon {
                    icons::paint(
                        ui.painter(),
                        pos2(x + 8.0, rect.center().y),
                        icon,
                        15.0,
                        t.text,
                    );
                    x += 24.0;
                }
                line(
                    ui,
                    pos2(x, rect.center().y),
                    self.text,
                    body(ui),
                    t.text,
                    f32::INFINITY,
                );
                if self.arrow {
                    icons::paint(
                        ui.painter(),
                        pos2(rect.right() - 12.0, rect.center().y),
                        Icon::ChevronDown,
                        8.0,
                        t.text_dim,
                    );
                }
            }
            describe(&resp, Role::Button, self.text);
            tooltip(
                resp,
                if self.tip.is_empty() {
                    self.text
                } else {
                    self.tip
                },
                self.shortcut,
            )
        })
        .inner
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    None,
    Check(bool),
    Radio(bool),
}

/// A row of a menu: glyph, caption, shortcut or sub-menu arrow.
pub struct MenuItem<'a> {
    icon: Option<Icon>,
    text: &'a str,
    shortcut: &'a str,
    enabled: bool,
    mark: Mark,
    arrow: bool,
    danger: bool,
}

impl<'a> MenuItem<'a> {
    pub fn new(icon: impl Into<Option<Icon>>, text: &'a str) -> Self {
        Self {
            icon: icon.into(),
            text,
            shortcut: "",
            enabled: true,
            mark: Mark::None,
            arrow: false,
            danger: false,
        }
    }
    pub fn shortcut(mut self, s: &'a str) -> Self {
        self.shortcut = s;
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn mark(mut self, mark: Mark) -> Self {
        self.mark = mark;
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn show(self, ui: &mut Ui, t: &Theme) -> Response {
        let font = body(ui);
        let text_w = text_width(ui, self.text, font.clone());
        let hint_w = if self.shortcut.is_empty() {
            0.0
        } else {
            text_width(ui, self.shortcut, small(ui)) + 24.0
        };
        let arrow_w = if self.arrow { 20.0 } else { 0.0 };
        let wanted = (34.0 + text_w + hint_w + arrow_w + 12.0).min(420.0);
        let width = if ui.is_sizing_pass() {
            wanted
        } else {
            wanted.max(ui.available_width().min(460.0))
        };
        let height = t.row_height.max(24.0) + 2.0;
        ui.add_enabled_ui(self.enabled, |ui| {
            let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
            if ui.is_rect_visible(rect) {
                paint_state(ui, t, rect, &resp, false);
                let y = rect.center().y;
                let color = if self.danger { t.danger } else { t.text };
                let glyph = pos2(rect.left() + 16.0, y);
                match self.mark {
                    Mark::Check(true) => {
                        icons::paint(ui.painter(), glyph, Icon::Check, 12.0, t.accent)
                    }
                    Mark::Radio(true) => {
                        ui.painter().circle_filled(glyph, 3.0, t.accent);
                    }
                    _ => {
                        if let Some(icon) = self.icon {
                            icons::paint(ui.painter(), glyph, icon, 15.0, color);
                        }
                    }
                }
                let room = rect.width() - 34.0 - hint_w - arrow_w - 8.0;
                line(
                    ui,
                    pos2(rect.left() + 34.0, y),
                    self.text,
                    font,
                    color,
                    room,
                );
                if !self.shortcut.is_empty() {
                    let right = pos2(rect.right() - 10.0, y);
                    ui.painter().text(
                        right,
                        Align2::RIGHT_CENTER,
                        self.shortcut,
                        small(ui),
                        t.text_dim,
                    );
                }
                if self.arrow {
                    icons::paint(
                        ui.painter(),
                        pos2(rect.right() - 12.0, y),
                        Icon::ChevronRight,
                        9.0,
                        t.text_dim,
                    );
                }
            }
            match self.mark {
                Mark::Check(on) => describe_selected(&resp, Role::MenuItemCheckBox, on, self.text),
                Mark::Radio(on) => describe_selected(&resp, Role::MenuItemRadio, on, self.text),
                Mark::None => describe(&resp, Role::MenuItem, self.text),
            }
            resp
        })
        .inner
    }
    /// Show as the entry of a sub-menu.
    pub fn submenu(mut self, ui: &mut Ui, t: &Theme, content: impl FnOnce(&mut Ui)) {
        self.arrow = true;
        let enabled = self.enabled;
        let resp = self.show(ui, t);
        if enabled {
            egui::containers::menu::SubMenu::new().show(ui, &resp, content);
        }
    }
}

pub fn menu_separator(ui: &mut Ui, t: &Theme) {
    let width = if ui.is_sizing_pass() {
        60.0
    } else {
        ui.available_width()
    };
    let (rect, _) = ui.allocate_exact_size(vec2(width, 7.0), Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.center().y, Stroke::new(1.0, t.border));
}

/// Shell image if it is ready, else a glyph in the same place.
pub fn image(
    ui: &Ui,
    images: &mut ImageCache,
    rect: Rect,
    key: &ImageKey,
    fallback: Icon,
    color: Color32,
) {
    match images.get(key) {
        Some(Some(tex)) => {
            draw_texture(ui, &tex, rect);
        }
        Some(None) => icons::paint(
            ui.painter(),
            rect.center(),
            fallback,
            rect.height() * 0.9,
            color,
        ),
        None => {}
    }
}

/// Like `image`, for icons that stay the same for days: they are remembered for the next start.
pub fn lasting_image(
    ui: &Ui,
    app: &mut App,
    rect: Rect,
    key: &ImageKey,
    fallback: Icon,
    color: Color32,
) {
    app.images.mark_lasting(key);
    image(ui, &mut app.images, rect, key, fallback, color);
}

/// Centred in `rect`, keeping the aspect ratio, never enlarged beyond its physical size, aligned to physical pixels.
pub fn draw_texture(ui: &Ui, tex: &egui::TextureHandle, rect: Rect) -> Rect {
    let ppp = ui.ctx().pixels_per_point();
    let natural = tex.resolution_vec2() / ppp;
    let scale = (rect.width() / natural.x)
        .min(rect.height() / natural.y)
        .min(1.0);
    let size = natural * scale;
    let min = rect.center() - size / 2.0;
    let min = pos2((min.x * ppp).round() / ppp, (min.y * ppp).round() / ppp);
    let out = Rect::from_min_size(min, size);
    ui.painter().image(
        tex.id(),
        out,
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    out
}

/// Physical pixels for an image of `points`.
pub fn px(ui: &Ui, points: f32) -> u32 {
    (points * ui.ctx().pixels_per_point())
        .round()
        .clamp(8.0, 2048.0) as u32
}

/// Disk usage; turns red when nearly full.
pub fn usage_bar(ui: &Ui, t: &Theme, rect: Rect, used: f32) {
    let used = used.clamp(0.0, 1.0);
    let r = egui::CornerRadius::same((rect.height() / 2.0) as u8);
    ui.painter().rect_filled(rect, r, track(t));
    if used > 0.0 {
        let fill = Rect::from_min_size(
            rect.min,
            vec2((rect.width() * used).max(rect.height()), rect.height()),
        );
        ui.painter()
            .rect_filled(fill, r, if used > 0.9 { t.danger } else { t.accent });
    }
}

/// Pill with an accent-coloured fill: the default button of a dialog.
pub fn primary_button(ui: &mut Ui, t: &Theme, text: &str, enabled: bool) -> Response {
    dialog_button(ui, text, enabled, Some((t.accent, t.on_accent)))
}

pub fn danger_button(ui: &mut Ui, t: &Theme, text: &str, enabled: bool) -> Response {
    let ink = if t.dark {
        Color32::BLACK
    } else {
        Color32::WHITE
    };
    dialog_button(ui, text, enabled, Some((t.danger, ink)))
}

pub fn plain_button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    dialog_button(ui, text, enabled, None)
}

fn dialog_button(
    ui: &mut Ui,
    text: &str,
    enabled: bool,
    colors: Option<(Color32, Color32)>,
) -> Response {
    let mut rich = egui::RichText::new(text);
    if let Some((_, ink)) = colors {
        rich = rich.color(ink);
    }
    let mut button = egui::Button::new(rich).min_size(vec2(96.0, 30.0));
    if let Some((fill, _)) = colors {
        button = button.fill(fill);
    }
    let resp = ui.add_enabled(enabled, button);
    if resp.has_focus() {
        let ring = resp.rect.expand(2.0);
        ui.painter().rect_stroke(
            ring,
            egui::CornerRadius::same(6),
            Stroke::new(1.5, ui.visuals().text_color()),
            StrokeKind::Inside,
        );
    }
    note_focus(&resp);
    resp
}

/// Clickable rounded tag.
pub fn chip(ui: &mut Ui, t: &Theme, text: &str, tip: &str) -> Response {
    let width = text_width(ui, text, small(ui)) + 18.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 22.0), Sense::click());
    let fill = if resp.hovered() {
        t.hover_strong()
    } else {
        t.panel
    };
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(11),
        fill,
        Stroke::new(1.0, t.border),
        StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        small(ui),
        t.text,
    );
    describe(&resp, Role::Button, text);
    resp.on_hover_text(tip)
}

/// Heading of a section on start pages, in the side pane and in dialogs.
pub fn section(ui: &mut Ui, t: &Theme, text: &str) {
    ui.add_space(6.0);
    ui.label(
        egui::RichText::new(text)
            .font(super::fonts::medium(14.0))
            .color(t.text),
    );
    ui.add_space(2.0);
}

pub fn dim(ui: &mut Ui, t: &Theme, text: impl Into<String>) -> Response {
    ui.label(egui::RichText::new(text).color(t.text_dim))
}

/// "C:\Users\…\Projects\app": keeps the start and the last folders readable.
pub fn short_path(path: &str, max_chars: usize) -> String {
    let count = path.chars().count();
    if count <= max_chars || max_chars < 8 {
        return path.to_owned();
    }
    let head: String = path.chars().take(max_chars / 3).collect();
    let tail: String = path
        .chars()
        .skip(count - (max_chars - max_chars / 3 - 1))
        .collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::short_path;

    #[test]
    fn short_path_keeps_both_ends() {
        assert_eq!(short_path("C:\\a", 20), "C:\\a");
        let long = "C:\\Users\\somebody\\Documents\\Projects\\деловни\\file.txt";
        let s = short_path(long, 24);
        assert_eq!(s.chars().count(), 24);
        assert!(s.starts_with("C:\\") && s.ends_with("file.txt"));
    }
}
