//! Small building blocks shared by all parts of the chrome.
use super::combos;
use super::icons::{self, Icon};
use super::theme::Theme;
use crate::pictures::{Pic, outline_width};
use crate::state::ImageCache;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Galley, Id, Rect, Response, Sense, Stroke,
    StrokeKind, TextStyle, Ui, WidgetInfo, accesskit::Role, pos2, vec2,
};
use fx_core::i18n::tr;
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

/// 0..=1 for something that fades in and out with `on`; instant when animations are switched off.
pub fn fade(ui: &Ui, id: Id, on: bool) -> f32 {
    let time = ui.style().animation_time;
    let ease = egui::emath::easing::quadratic_out;
    ui.ctx()
        .animate_bool_with_time_and_easing(id.with("fade"), on, time, ease)
}

pub fn focus_ring(ui: &Ui, t: &Theme, rect: Rect, resp: &Response, radius: CornerRadius) {
    if resp.has_focus() {
        let ring = Stroke::new(1.5, t.accent_text);
        ui.painter()
            .rect_stroke(rect, radius, ring, StrokeKind::Inside);
    }
}

/// Background of rows and tabs: `selected`, or a hover colour that fades.
pub fn paint_state(ui: &Ui, t: &Theme, rect: Rect, resp: &Response, selected: bool) {
    let hover = fade(ui, resp.id, resp.hovered() && !selected);
    if hover > 0.0 {
        ui.painter()
            .rect_filled(rect, t.radius(), t.tint().gamma_multiply(hover));
    }
    let on = fade(ui, resp.id.with("on"), selected);
    if on > 0.0 {
        ui.painter()
            .rect_filled(rect, t.radius(), t.selected.gamma_multiply(on));
    }
    focus_ring(ui, t, rect, resp, t.radius());
}

/// Background of round buttons.
pub fn paint_round(ui: &Ui, t: &Theme, rect: Rect, resp: &Response, selected: bool) {
    let hover = fade(ui, resp.id, resp.hovered() || selected);
    let radius = CornerRadius::same(PILL);
    if hover > 0.0 {
        let down = if resp.is_pointer_button_down_on() || selected {
            1.5
        } else {
            1.0
        };
        ui.painter()
            .rect_filled(rect, radius, t.tint().gamma_multiply(hover * down));
    }
    focus_ring(ui, t, rect, resp, radius);
}

/// Large enough to make every bar and button fully round.
pub const PILL: u8 = 100;

/// Round button with a glyph.
pub struct IconButton<'a> {
    pub icon: Icon,
    pub label: &'a str,
    pub shortcut: &'a str,
    pub enabled: bool,
    pub selected: bool,
    pub size: f32,
    /// Tooltip that says more than the label.
    pub tip: Option<&'a str>,
}

impl<'a> IconButton<'a> {
    pub fn new(icon: Icon, label: &'a str) -> Self {
        Self {
            icon,
            label,
            shortcut: "",
            enabled: true,
            selected: false,
            tip: None,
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
    pub fn tip(mut self, text: Option<&'a str>) -> Self {
        self.tip = text;
        self
    }
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }
    pub fn show(self, ui: &mut Ui, t: &Theme) -> Response {
        let glyph = (self.size * 0.46).clamp(9.0, 16.0);
        ui.add_enabled_ui(self.enabled, |ui| {
            let (rect, resp) = stable(ui, egui::Vec2::splat(self.size), self.label);
            if ui.is_rect_visible(rect) {
                paint_round(ui, t, rect, &resp, self.selected);
                icons::paint(ui.painter(), rect.center(), self.icon, glyph, t.accent_text);
            }
            describe(&resp, Role::Button, self.label);
            tooltip(resp, self.tip.unwrap_or(self.label), self.shortcut)
        })
        .inner
    }
}

/// Round background behind neighbouring buttons.
pub fn group<R>(ui: &mut Ui, t: &Theme, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let height = ui.available_height().min(34.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(PILL), t.field);
    let inner = rect.shrink2(vec2(GROUP_PAD, 0.0));
    let builder = egui::UiBuilder::new()
        .id_salt("group")
        .max_rect(inner)
        .layout(egui::Layout::left_to_right(egui::Align::Center));
    let mut child = ui.new_child(builder);
    child.spacing_mut().item_spacing.x = 0.0;
    add(&mut child)
}

pub const GROUP_PAD: f32 = 5.0;

const SEGMENT: f32 = 40.0;

pub fn segments_width(n: usize) -> f32 {
    n as f32 * SEGMENT + 6.0
}

/// One of several choices next to each other, for example the view. Returns the one that was clicked.
pub fn segments(
    ui: &mut Ui,
    t: &Theme,
    items: &[(Icon, &str, &str)],
    current: Option<usize>,
    enabled: bool,
) -> Option<usize> {
    const WIDTH: f32 = SEGMENT;
    let mut clicked = None;
    let width = segments_width(items.len());
    let (rect, _) =
        ui.allocate_exact_size(vec2(width, ui.available_height().min(34.0)), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(PILL), t.field);
    ui.add_enabled_ui(enabled, |ui| {
        for (n, (icon, label, keys)) in items.iter().enumerate() {
            let min = rect.min + vec2(3.0 + n as f32 * WIDTH, 3.0);
            let r = Rect::from_min_size(min, vec2(WIDTH, rect.height() - 6.0));
            let id = ui.make_persistent_id(("segment", label));
            let resp = ui.interact(r, id, Sense::click());
            let on = fade(ui, id.with("on"), enabled && current == Some(n));
            if on > 0.0 {
                let fill = t.accent_text.gamma_multiply(on);
                ui.painter().rect_filled(r, CornerRadius::same(PILL), fill);
            } else {
                paint_round(ui, t, r, &resp, false);
            }
            focus_ring(ui, t, r, &resp, CornerRadius::same(PILL));
            let ink = if on > 0.5 {
                t.on_accent_text
            } else {
                t.text_dim
            };
            icons::paint(ui.painter(), r.center(), *icon, 14.0, ink);
            describe_selected(&resp, Role::RadioButton, current == Some(n), label);
            if resp.clicked() {
                clicked = Some(n);
            }
            tooltip(resp, label, keys);
        }
    });
    clicked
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
        ui.painter().line(points, Stroke::new(2.0, t.accent_text));
        animate(ui.ctx());
    }
    resp.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, tr("Loading")));
    resp
}

/// Thin progress bar; a wandering block while the share is unknown.
pub fn progress(ui: &mut Ui, t: &Theme, share: Option<f32>, moving: bool) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let r = CornerRadius::same(3);
    ui.painter().rect_filled(rect, r, t.track());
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
            .rect_filled(fill, r, if moving { t.accent_text } else { t.text_dim });
    }
    let value = f64::from(share.unwrap_or(0.0)) * 100.0;
    resp.widget_info(|| {
        let mut info = WidgetInfo::labeled(Role::ProgressIndicator, true, tr("Progress"));
        info.value = Some(value);
        info
    });
}

pub fn tooltip(resp: Response, label: &str, shortcut: &str) -> Response {
    let text = if shortcut.is_empty() {
        label.to_owned()
    } else {
        format!("{label} ({})", combos::shown(shortcut))
    };
    resp.clone()
        .on_disabled_hover_text(&text)
        .on_hover_text(text)
}

/// Round button with a glyph and a caption, optionally with a drop-down arrow.
pub struct TextButton<'a> {
    pub icon: Option<Icon>,
    pub text: &'a str,
    pub tip: &'a str,
    pub shortcut: &'a str,
    pub enabled: bool,
    pub arrow: bool,
    /// Filled with the accent colour.
    pub primary: bool,
}

impl TextButton<'_> {
    fn font(&self, ui: &Ui) -> FontId {
        if self.primary {
            super::fonts::medium(13.5)
        } else {
            body(ui)
        }
    }
    pub fn width(&self, ui: &Ui) -> f32 {
        let icon = if self.icon.is_some() { 23.0 } else { 0.0 };
        let arrow = if self.arrow { 16.0 } else { 0.0 };
        34.0 + icon + text_width(ui, self.text, self.font(ui)) + arrow
    }
    pub fn show(self, ui: &mut Ui, t: &Theme, height: f32) -> Response {
        let width = self.width(ui);
        let font = self.font(ui);
        ui.add_enabled_ui(self.enabled, |ui| {
            let (rect, resp) = stable(ui, vec2(width, height), self.text);
            if ui.is_rect_visible(rect) {
                let radius = CornerRadius::same(PILL);
                let (fill, ink, mark) = if self.primary {
                    (t.accent, t.on_accent, t.on_accent)
                } else {
                    (t.field, t.text, t.accent_text)
                };
                ui.painter().rect_filled(rect, radius, fill);
                if self.primary {
                    // Slightly lighter under the pointer.
                    let hover = fade(ui, resp.id, resp.hovered());
                    let light = t.on_accent.gamma_multiply(0.12 * hover);
                    ui.painter().rect_filled(rect, radius, light);
                    if resp.has_focus() {
                        let ring = Stroke::new(1.5, t.accent_text);
                        ui.painter().rect_stroke(
                            rect.expand(2.0),
                            radius,
                            ring,
                            StrokeKind::Inside,
                        );
                    }
                } else {
                    paint_round(ui, t, rect, &resp, false);
                }
                let y = rect.center().y;
                let mut x = rect.left() + 17.0;
                if let Some(icon) = self.icon {
                    icons::paint(ui.painter(), pos2(x + 7.0, y), icon, 14.0, mark);
                    x += 23.0;
                }
                line(ui, pos2(x, y), self.text, font, ink, f32::INFINITY);
                if self.arrow {
                    let at = pos2(rect.right() - 18.0, y);
                    icons::paint(ui.painter(), at, Icon::ChevronDown, 8.0, ink);
                }
            }
            describe(&resp, Role::Button, self.text);
            let tip = if self.tip.is_empty() {
                self.text
            } else {
                self.tip
            };
            tooltip(resp, tip, self.shortcut)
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

/// Contents of a menu. One that is higher than the window can be scrolled; otherwise its last entries would be out of reach.
pub fn menu_body<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    // Frame of the menu and a little air.
    let room = (ui.ctx().content_rect().height() - 24.0).max(MENU_ROW);
    ui.spacing_mut().item_spacing.y = 1.0;
    egui::ScrollArea::vertical()
        .max_height(room)
        .min_scrolled_height(room)
        .show(ui, add)
        .inner
}

/// Menu below a button; a click on the button opens it.
pub fn drop_down<R>(resp: &Response, add: impl FnOnce(&mut Ui) -> R) {
    egui::Popup::menu(resp).show(|ui| menu_body(ui, add));
}

/// Menu for a right click.
pub fn context_menu<R>(resp: &Response, add: impl FnOnce(&mut Ui) -> R) {
    egui::Popup::context_menu(resp).show(|ui| menu_body(ui, add));
}

/// Height of a menu entry.
pub const MENU_ROW: f32 = 32.0;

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
        let shortcut = combos::shown(self.shortcut);
        let text_w = text_width(ui, self.text, font.clone());
        let hint_w = if shortcut.is_empty() {
            0.0
        } else {
            text_width(ui, &shortcut, small(ui)) + 24.0
        };
        let arrow_w = if self.arrow { 20.0 } else { 0.0 };
        let wanted = (36.0 + text_w + hint_w + arrow_w + 14.0).min(440.0);
        let width = if ui.is_sizing_pass() {
            wanted
        } else {
            wanted.max(ui.available_width().min(460.0))
        };
        let height = MENU_ROW;
        ui.add_enabled_ui(self.enabled, |ui| {
            let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
            if ui.is_rect_visible(rect) {
                // The entry under the pointer or with the keyboard focus is filled, as in any menu.
                let on = resp.hovered() || resp.has_focus();
                if on {
                    ui.painter().rect_filled(rect, t.radius(), t.selected);
                }
                let y = rect.center().y;
                let pick = |normal| if on { t.on_accent } else { normal };
                let color = pick(if self.danger { t.danger } else { t.text });
                let mark = pick(if self.danger { t.danger } else { t.accent_text });
                let glyph = pos2(rect.left() + 17.0, y);
                match self.mark {
                    Mark::Check(true) => icons::paint(ui.painter(), glyph, Icon::Check, 12.0, mark),
                    Mark::Radio(true) => {
                        ui.painter().circle_filled(glyph, 3.0, mark);
                    }
                    _ => {
                        if let Some(icon) = self.icon {
                            icons::paint(ui.painter(), glyph, icon, 15.0, mark);
                        }
                    }
                }
                let room = rect.width() - 36.0 - hint_w - arrow_w - 8.0;
                line(
                    ui,
                    pos2(rect.left() + 36.0, y),
                    self.text,
                    font,
                    color,
                    room,
                );
                let faint = pick(t.text_faint);
                if !shortcut.is_empty() {
                    let right = pos2(rect.right() - 12.0, y);
                    ui.painter()
                        .text(right, Align2::RIGHT_CENTER, &*shortcut, small(ui), faint);
                }
                if self.arrow {
                    let at = pos2(rect.right() - 13.0, y);
                    icons::paint(ui.painter(), at, Icon::ChevronRight, 9.0, faint);
                }
            }
            match self.mark {
                Mark::Check(on) => describe_selected(&resp, Role::MenuItemCheckBox, on, self.text),
                Mark::Radio(on) => describe_selected(&resp, Role::MenuItemRadio, on, self.text),
                Mark::None => describe(&resp, Role::MenuItem, self.text),
            }
            if resp.gained_focus() {
                resp.scroll_to_me(None);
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
            egui::containers::menu::SubMenu::new().show(ui, &resp, |ui| menu_body(ui, content));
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
        .hline(rect.x_range(), rect.center().y, Stroke::new(1.0, t.line));
}

/// One of our own pictures, exactly as large as `rect`.
pub fn picture(ui: &Ui, images: &mut ImageCache, rect: Rect, pic: Pic) {
    if let Some(tex) = images.picture(pic, px(ui, rect.height())) {
        draw_texture(ui, &tex, rect);
    }
}

/// The same on the selection colour.
pub fn picture_on_selection(ui: &Ui, images: &mut ImageCache, rect: Rect, pic: Pic) {
    let edge = px(ui, rect.height());
    if let Some(tex) = images.picture_on_selection(pic, edge) {
        let more = outline_width(edge) as f32 / ui.pixels_per_point();
        draw_texture(ui, &tex, rect.expand(more));
    }
}

/// Picture of a file or of what the shell has for it; ours until that is there.
pub fn file_image(ui: &Ui, images: &mut ImageCache, rect: Rect, key: &ImageKey, ours: Pic) {
    match images.get(key) {
        Some(Some(tex)) => {
            draw_texture(ui, &tex, rect);
        }
        _ => picture(ui, images, rect, ours),
    }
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

/// Disk usage; changes its colour when nearly full. `on_selection`: painted on the selection colour.
pub fn usage_bar(ui: &Ui, t: &Theme, rect: Rect, used: f32, on_selection: bool) {
    let used = used.clamp(0.0, 1.0);
    let r = CornerRadius::same(PILL);
    let (track, fill) = match (on_selection, used > 0.9) {
        (true, _) => (t.on_accent.gamma_multiply(0.3), t.on_accent),
        (_, true) => (t.track(), t.warning),
        _ => (t.track(), t.accent_text),
    };
    ui.painter().rect_filled(rect, r, track);
    if used > 0.0 {
        let width = (rect.width() * used).max(rect.height());
        let bar = Rect::from_min_size(rect.min, vec2(width, rect.height()));
        ui.painter().rect_filled(bar, r, fill);
    }
}

/// Pill with an accent-coloured fill: the default button of a dialog.
pub fn primary_button(ui: &mut Ui, t: &Theme, text: &str, enabled: bool) -> Response {
    dialog_button(ui, text, enabled, Some((t.accent, t.on_accent)))
}

pub fn danger_button(ui: &mut Ui, t: &Theme, text: &str, enabled: bool) -> Response {
    dialog_button(ui, text, enabled, Some((t.danger, t.on_danger)))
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
    let mut button = egui::Button::new(rich)
        .min_size(vec2(92.0, 34.0))
        .corner_radius(PILL);
    if let Some((fill, _)) = colors {
        button = button.fill(fill);
    }
    let resp = ui.add_enabled(enabled, button);
    if resp.has_focus() {
        let ring = resp.rect.expand(2.0);
        ui.painter().rect_stroke(
            ring,
            CornerRadius::same(PILL),
            Stroke::new(1.5, ui.visuals().selection.stroke.color),
            StrokeKind::Inside,
        );
    }
    note_focus(&resp);
    resp
}

/// Clickable rounded tag.
pub fn chip(ui: &mut Ui, t: &Theme, text: &str, tip: &str) -> Response {
    let width = text_width(ui, text, small(ui)) + 22.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(PILL), t.field);
    paint_round(ui, t, rect, &resp, false);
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
            .font(super::fonts::medium(11.5))
            .color(t.text_faint),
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

/// As much of a path as fits into `width`, shortened in the middle.
pub fn fitting_path(ui: &Ui, path: &str, font: &FontId, width: f32) -> String {
    let wide = |text: &str| text_width(ui, text, font.clone());
    let all = wide(path);
    if all <= width {
        return path.to_owned();
    }
    let count = path.chars().count();
    let mut chars = (count as f32 * width / all) as usize;
    loop {
        let text = short_path(path, chars.max(8));
        if chars <= 8 || wide(&text) <= width {
            return text;
        }
        chars -= 1;
    }
}

/// Square with a tick (`round`: a dot) and a caption. Returns true when it was clicked.
fn choice(ui: &mut Ui, t: &Theme, on: bool, mixed: bool, round: bool, text: &str) -> Response {
    const BOX: f32 = 18.0;
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), body(ui), t.text);
    // Some air at the end keeps neighbours in a row apart.
    let size = vec2(BOX + 9.0 + galley.size().x + 10.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let role = if round {
        Role::RadioButton
    } else {
        Role::CheckBox
    };
    describe_selected(&resp, role, on, text);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let square = Rect::from_center_size(
        pos2(rect.left() + BOX / 2.0, rect.center().y),
        egui::Vec2::splat(BOX),
    );
    let radius = CornerRadius::same(if round { PILL } else { 5 });
    let p = ui.painter();
    let filled = on || mixed;
    let edge = if resp.has_focus() {
        Stroke::new(1.5, if filled { t.text } else { t.accent_text })
    } else if filled {
        Stroke::NONE
    } else if resp.hovered() {
        Stroke::new(1.0, t.text)
    } else {
        Stroke::new(1.0, t.text_faint)
    };
    let fill = if filled { t.accent } else { t.field };
    p.rect(square, radius, fill, edge, StrokeKind::Inside);
    let c = square.center();
    if mixed {
        p.hline(c.x - 4.0..=c.x + 4.0, c.y, Stroke::new(2.0, t.on_accent));
    } else if on && round {
        p.circle_filled(c, 3.5, t.on_accent);
    } else if on {
        icons::paint(p, c, Icon::Check, 11.0, t.on_accent);
    }
    let at = pos2(
        square.right() + 9.0,
        rect.center().y - galley.size().y / 2.0,
    );
    p.galley(at, galley, t.text);
    resp
}

pub fn check(ui: &mut Ui, t: &Theme, on: &mut bool, text: &str) -> Response {
    let mut resp = choice(ui, t, *on, false, false, text);
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    resp
}

/// Check box for several things that do not agree; a click switches all of them on.
pub fn check_mixed(ui: &mut Ui, t: &Theme, on: &mut bool, mixed: bool, text: &str) -> Response {
    let mut resp = choice(ui, t, *on, mixed, false, text);
    if resp.clicked() {
        *on = mixed || !*on;
        resp.mark_changed();
    }
    resp
}

pub fn radio<V: PartialEq>(ui: &mut Ui, t: &Theme, now: &mut V, value: V, text: &str) {
    if choice(ui, t, *now == value, false, true, text).clicked() {
        *now = value;
    }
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
