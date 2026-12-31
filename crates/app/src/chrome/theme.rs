//! Colours and egui style. The tokens are described in design/DESIGN.md; no other module contains colour values.
use eframe::egui::{
    self, Color32, CornerRadius, FontId, Id, Margin, Shadow, Stroke, TextStyle, vec2,
};
use fx_core::kind::FileKind;
use fx_core::settings::{Settings, ThemeChoice};
use fx_core::tags::Tag;

/// Colours and metrics used by both sides.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    /// File list, window.
    pub bg: Color32,
    /// Sidebar and title bar.
    pub sidebar: Color32,
    /// Path, search, button groups, text fields, cards.
    pub field: Color32,
    /// Active tab, menus, dialogs, toasts.
    pub raised: Color32,
    /// Rows and buttons under the pointer.
    pub hover: Color32,
    /// Hairlines.
    pub line: Color32,
    pub text: Color32,
    /// Other columns, inactive tabs.
    pub text_dim: Color32,
    /// Section titles, status bar, hints.
    pub text_faint: Color32,
    /// Primary button.
    pub accent: Color32,
    /// Icons on buttons, links, focus ring, progress.
    pub accent_text: Color32,
    /// Text on `accent` and `selected`.
    pub on_accent: Color32,
    /// Text on a fill of `accent_text`.
    pub on_accent_text: Color32,
    pub selected: Color32,
    /// Selection in the inactive pane or window.
    pub selected_inactive: Color32,
    /// Destructive actions, errors.
    pub danger: Color32,
    pub on_danger: Color32,
    /// Conflicts, nearly full drives.
    pub warning: Color32,
    pub row_height: f32,
    /// Radius of rows, tabs and sidebar items.
    pub rounding: u8,
}

/// What Windows says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemLook {
    pub dark: bool,
    pub accent: (u8, u8, u8),
    pub animations: bool,
}

impl SystemLook {
    pub fn read() -> Self {
        Self {
            dark: fx_shell::system::dark_mode(),
            accent: fx_shell::system::accent_color(),
            animations: crate::native::animations(),
        }
    }
}

/// `0xRRGGBB`
const fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

fn luminance(c: Color32) -> f32 {
    let f = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
}

/// WCAG contrast ratio, 1..=21.
fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `color` moved towards `target` until it is readable on all of `on`.
fn readable(color: Color32, target: Color32, on: &[Color32]) -> Color32 {
    (0..=40)
        .map(|i| mix(color, target, i as f32 * 0.025))
        .find(|&c| on.iter().all(|&b| contrast(c, b) >= 4.5))
        .unwrap_or(target)
}

impl Theme {
    fn dark() -> Self {
        Self {
            dark: true,
            bg: rgb(0x071b2a),
            sidebar: rgb(0x0c2a3f),
            field: rgb(0x0f3047),
            raised: rgb(0x12364e),
            hover: rgb(0x0f2f46),
            line: rgb(0x12344b),
            text: rgb(0xeaf4fa),
            text_dim: rgb(0x9dbccd),
            text_faint: rgb(0x7fa6bf),
            accent: rgb(0x1a76ca),
            accent_text: rgb(0x62cdff),
            on_accent: Color32::WHITE,
            on_accent_text: rgb(0x071b2a),
            selected: rgb(0x1769bd),
            selected_inactive: rgb(0x17405c),
            danger: rgb(0xff7d7d),
            on_danger: rgb(0x071b2a),
            warning: rgb(0xffcb57),
            row_height: 34.0,
            rounding: 9,
        }
    }

    fn light() -> Self {
        Self {
            dark: false,
            bg: Color32::WHITE,
            sidebar: rgb(0xf2f7fb),
            field: rgb(0xeaf2f8),
            raised: Color32::WHITE,
            hover: rgb(0xeef5fa),
            line: rgb(0xdbe7f0),
            text: rgb(0x0b2537),
            text_dim: rgb(0x4b6a7f),
            text_faint: rgb(0x527087),
            accent: rgb(0x1a76ca),
            accent_text: rgb(0x1769bd),
            on_accent: Color32::WHITE,
            on_accent_text: Color32::WHITE,
            selected: rgb(0x1a76ca),
            selected_inactive: rgb(0xd5e6f3),
            danger: rgb(0xc9303f),
            on_danger: Color32::WHITE,
            warning: rgb(0x9a6200),
            row_height: 34.0,
            rounding: 9,
        }
    }

    /// Bright enough on dark and dark enough on light backgrounds to be told apart.
    pub fn tag(&self, tag: Tag) -> Color32 {
        let (on_dark, on_light) = match tag {
            Tag::Red => (0xff6259, 0xe5383b),
            Tag::Orange => (0xffa033, 0xf07d00),
            Tag::Yellow => (0xffd84d, 0xe0ac00),
            Tag::Green => (0x4fd169, 0x2ba84a),
            Tag::Blue => (0x4f9dff, 0x1f7ae0),
            Tag::Purple => (0xc77dff, 0x9b51d0),
            Tag::Grey => (0xa3adb5, 0x808a92),
        };
        rgb(if self.dark { on_dark } else { on_light })
    }

    pub fn new(settings: &Settings, system: SystemLook) -> Self {
        let dark = match settings.theme {
            ThemeChoice::System => system.dark,
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
        };
        let mut t = if dark { Self::dark() } else { Self::light() };
        if settings.use_system_accent {
            let (r, g, b) = system.accent;
            let own = Color32::from_rgb(r, g, b);
            t.accent = readable(own, Color32::BLACK, &[t.on_accent]);
            t.selected = t.accent;
            let away = if dark { Color32::WHITE } else { Color32::BLACK };
            t.accent_text = readable(own, away, &[t.bg, t.sidebar, t.field, t.raised, t.hover]);
        }
        if settings.compact {
            t.row_height = 26.0;
        }
        t
    }

    pub fn radius(&self) -> CornerRadius {
        CornerRadius::same(self.rounding)
    }

    /// A button under the pointer, on any background.
    pub fn tint(&self) -> Color32 {
        // Weak enough to keep every text on it readable.
        if self.dark {
            self.accent_text.gamma_multiply(0.10)
        } else {
            self.text_faint.gamma_multiply(0.07)
        }
    }

    /// The track behind a progress or usage bar.
    pub fn track(&self) -> Color32 {
        self.accent_text.gamma_multiply(0.22)
    }

    /// Block that stands for a file of this kind, for `text` on it.
    pub fn block(&self, kind: FileKind) -> Color32 {
        let (dark, light) = match kind {
            FileKind::Image => (0x2a7148, 0x7ccb98),
            FileKind::Video => (0x7349a8, 0xb99fe8),
            FileKind::Audio => (0xa03f6c, 0xec9cc0),
            FileKind::Document => (0x1d69ab, 0x8dbdf0),
            FileKind::Archive => (0x8a5a10, 0xecc06a),
            FileKind::Code => (0x126d6f, 0x77cfcd),
            FileKind::Executable => (0xa44833, 0xf09e86),
            _ => (0x4d6072, 0xb4c4d1),
        };
        rgb(if self.dark { dark } else { light })
    }

    /// Block that stands for a folder; each one stands out from the one it is in.
    pub fn folder_block(&self, depth: u8) -> Color32 {
        let strength = 0.08 * f32::from(depth.min(2));
        mix(self.field, self.text_faint, strength)
    }

    /// Dims the window behind a dialog.
    pub fn veil(&self) -> Color32 {
        Color32::from_black_alpha(if self.dark { 130 } else { 70 })
    }

    pub fn shadow(&self) -> Shadow {
        Shadow {
            offset: [0, 8],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(if self.dark { 130 } else { 46 }),
        }
    }
}

/// Hover and selection fades.
pub const FADE: f32 = 0.12;

/// Install colours and metrics into egui.
pub fn apply(ctx: &egui::Context, theme: &Theme, compact: bool, animations: bool) {
    // Whoever created the context may have switched animations off for good (tests do).
    let still = ctx.global_style().animation_time == 0.0;
    let id = Id::unique("fx-never-animate");
    let never = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(id, || still));
    let which = if theme.dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    };
    ctx.set_theme(which);
    ctx.style_mut_of(which, |style| {
        let mut v = if theme.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        // The same goes for the blinking text cursor.
        v.text_cursor.blink = style.visuals.text_cursor.blink;
        v.text_cursor.stroke = Stroke::new(1.5, theme.accent_text);
        let ink = Stroke::new(1.0, theme.text);
        let w = &mut v.widgets;
        for vis in [
            &mut w.noninteractive,
            &mut w.inactive,
            &mut w.hovered,
            &mut w.active,
            &mut w.open,
        ] {
            vis.corner_radius = CornerRadius::same(8);
            vis.expansion = 0.0;
            vis.fg_stroke = ink;
            vis.bg_stroke = Stroke::NONE;
            vis.bg_fill = theme.field;
            vis.weak_bg_fill = theme.field;
        }
        w.noninteractive.bg_stroke = Stroke::new(1.0, theme.line);
        w.noninteractive.bg_fill = theme.raised;
        w.noninteractive.weak_bg_fill = theme.raised;
        // The outline makes check boxes and fields visible on any background.
        w.inactive.bg_stroke = Stroke::new(1.0, theme.text_faint.gamma_multiply(0.45));
        for vis in [&mut w.hovered, &mut w.open] {
            vis.bg_stroke = Stroke::new(1.0, theme.text_faint);
        }
        // Also the look of a widget with keyboard focus, so it must be clearly visible.
        w.active.bg_stroke = Stroke::new(1.5, theme.accent_text);
        // Selected text is written in `accent_text` on this.
        let strength = if theme.dark { 0.25 } else { 0.14 };
        v.selection.bg_fill = theme.accent_text.gamma_multiply(strength);
        v.selection.stroke = Stroke::new(1.5, theme.accent_text);
        v.hyperlink_color = theme.accent_text;
        v.weak_text_color = Some(theme.text_dim);
        v.extreme_bg_color = theme.field;
        v.text_edit_bg_color = Some(theme.field);
        v.faint_bg_color = theme.hover;
        v.error_fg_color = theme.danger;
        v.warn_fg_color = theme.warning;
        v.panel_fill = theme.bg;
        v.window_fill = theme.raised;
        v.window_stroke = Stroke::new(1.0, theme.line);
        v.window_corner_radius = CornerRadius::same(DIALOG_RADIUS);
        v.menu_corner_radius = CornerRadius::same(MENU_RADIUS);
        v.popup_shadow = theme.shadow();
        v.window_shadow = theme.shadow();
        style.visuals = v;

        style.text_styles = [
            (TextStyle::Small, FontId::proportional(12.5)),
            (TextStyle::Body, FontId::proportional(13.5)),
            (TextStyle::Button, FontId::proportional(13.5)),
            (TextStyle::Heading, super::fonts::medium(20.0)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = vec2(8.0, if compact { 4.0 } else { 6.0 });
        s.button_padding = vec2(14.0, if compact { 3.0 } else { 6.0 });
        s.interact_size = vec2(34.0, if compact { 26.0 } else { 32.0 });
        s.menu_margin = Margin::same(6);
        s.icon_width = 18.0;
        s.icon_spacing = 8.0;
        s.scroll.bar_width = 8.0;
        s.scroll.floating_width = 4.0;
        s.scroll.bar_inner_margin = 2.0;
        s.scroll.bar_outer_margin = 2.0;
        s.scroll.foreground_color = true;
        s.scroll.active_background_opacity = 0.0;
        s.scroll.interact_background_opacity = 0.25;
        s.scroll.active_handle_opacity = 0.35;
        s.scroll.interact_handle_opacity = 0.7;
        style.animation_time = if animations && !never { FADE } else { 0.0 };
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.45;
    });
}

pub const MENU_RADIUS: u8 = 12;
pub const DIALOG_RADIUS: u8 = 14;
pub const CARD_RADIUS: u8 = 14;

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<(String, Theme)> {
        let mut out = Vec::new();
        for theme in [ThemeChoice::Light, ThemeChoice::Dark] {
            for (own, accent) in [
                (false, (0, 0, 0)),
                (true, (0, 0, 0)),
                (true, (255, 255, 255)),
                (true, (0, 120, 212)),
                (true, (255, 185, 0)),
                (true, (90, 0, 20)),
            ] {
                let s = Settings {
                    theme,
                    use_system_accent: own,
                    ..Default::default()
                };
                let system = SystemLook {
                    dark: false,
                    accent,
                    animations: true,
                };
                out.push((
                    format!("{theme:?} {own} {accent:?}"),
                    Theme::new(&s, system),
                ));
            }
        }
        out
    }

    #[test]
    fn every_text_is_readable() {
        for (name, t) in all() {
            let surfaces = [
                ("bg", t.bg),
                ("sidebar", t.sidebar),
                ("field", t.field),
                ("raised", t.raised),
                ("hover", t.hover),
            ];
            let inks = [
                ("text", t.text),
                ("text_dim", t.text_dim),
                ("text_faint", t.text_faint),
                ("accent_text", t.accent_text),
                ("danger", t.danger),
                ("warning", t.warning),
            ];
            let mut pairs = Vec::new();
            for (ink_name, ink) in inks {
                for (on_name, on) in surfaces {
                    pairs.push((ink_name, ink, on_name, on));
                }
            }
            pairs.extend([
                ("on_accent", t.on_accent, "accent", t.accent),
                ("on_accent", t.on_accent, "selected", t.selected),
                (
                    "on_accent_text",
                    t.on_accent_text,
                    "accent_text",
                    t.accent_text,
                ),
                ("on_danger", t.on_danger, "danger", t.danger),
                ("text", t.text, "selected_inactive", t.selected_inactive),
            ]);
            // Buttons and rows under the pointer.
            let tint = |on: Color32| on.blend(t.tint());
            for (on_name, on) in surfaces {
                pairs.push(("text", t.text, on_name, tint(on)));
                pairs.push(("text_dim", t.text_dim, on_name, tint(on)));
            }
            pairs.extend(FileKind::ALL.map(|k| ("text", t.text, k.label(), t.block(k))));
            pairs.extend([0, 1, 2].map(|d| ("text", t.text, "folder", t.folder_block(d))));
            for (ink_name, ink, on_name, on) in pairs {
                let c = contrast(ink, on);
                assert!(c >= 4.5, "{name}: {ink_name} on {on_name} is only {c:.2}");
            }
        }
    }

    #[test]
    fn the_blue_is_fixed_unless_asked_otherwise() {
        let system = SystemLook {
            dark: true,
            accent: (200, 0, 0),
            animations: true,
        };
        let own = Theme::new(&Settings::default(), system);
        assert_eq!(own.accent, rgb(0x1a76ca));
        let s = Settings {
            use_system_accent: true,
            ..Default::default()
        };
        assert!(Theme::new(&s, system).accent.r() > 150);
    }
}
