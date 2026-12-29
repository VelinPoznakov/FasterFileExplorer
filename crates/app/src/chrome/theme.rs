//! Colours, fonts and egui style, following the system's dark mode and accent colour.
use super::icons;
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontInsert,
    FontTweak, Margin, Shadow, Stroke, TextStyle, vec2,
};
use fx_core::settings::{Settings, ThemeChoice};
use parking_lot::Mutex;
use std::sync::Arc;

/// Colours and metrics used by both sides.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    pub accent: Color32,
    /// Window / chrome background.
    pub bg: Color32,
    /// File list background.
    pub surface: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub selected_inactive: Color32,
    pub danger: Color32,
    pub row_height: f32,
    pub rounding: u8,
    /// Toolbar layer: the active tab, navigation row and command bar.
    pub panel: Color32,
    /// Menus, dialogs and cards.
    pub raised: Color32,
    /// Text field background.
    pub field: Color32,
    /// Readable text on `accent`.
    pub on_accent: Color32,
}

/// What Windows says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemLook {
    pub dark: bool,
    pub accent: (u8, u8, u8),
}

impl SystemLook {
    pub fn read() -> Self {
        Self {
            dark: fx_shell::system::dark_mode(),
            accent: fx_shell::system::accent_color(),
        }
    }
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

/// The user's accent colour, moved towards white/black until it is readable on `on`.
fn readable_accent(accent: Color32, on: Color32, dark: bool) -> Color32 {
    let target = if dark { Color32::WHITE } else { Color32::BLACK };
    (0..=20)
        .map(|i| mix(accent, target, i as f32 * 0.05))
        .find(|&c| contrast(c, on) >= 4.5)
        .unwrap_or(target)
}

impl Theme {
    pub fn new(settings: &Settings, system: SystemLook) -> Self {
        let g = Color32::from_gray;
        let dark = match settings.theme {
            ThemeChoice::System => system.dark,
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
        };
        let (r, gr, b) = system.accent;
        let base = Color32::from_rgb(r, gr, b);
        let surface = if dark { g(25) } else { g(255) };
        let accent = readable_accent(base, if dark { g(44) } else { g(250) }, dark);
        let on_accent = if contrast(accent, Color32::BLACK) > contrast(accent, Color32::WHITE) {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        let row_height = if settings.compact { 22.0 } else { 28.0 };
        if dark {
            Self {
                dark,
                accent,
                on_accent,
                surface,
                bg: g(32),
                panel: g(42),
                raised: g(44),
                field: g(30),
                border: g(60),
                text: g(242),
                text_dim: g(170),
                hover: g(52),
                selected: mix(surface, accent, 0.26),
                selected_inactive: g(58),
                danger: Color32::from_rgb(255, 120, 110),
                row_height,
                rounding: 4,
            }
        } else {
            Self {
                dark,
                accent,
                on_accent,
                surface,
                bg: g(238),
                panel: g(249),
                raised: g(252),
                field: g(255),
                border: g(218),
                text: g(26),
                text_dim: g(95),
                hover: g(233),
                selected: mix(surface, accent, 0.2),
                selected_inactive: g(222),
                danger: Color32::from_rgb(190, 35, 25),
                row_height,
                rounding: 4,
            }
        }
    }

    pub fn radius(&self) -> CornerRadius {
        CornerRadius::same(self.rounding)
    }

    /// Hovered colour on top of `panel`/`raised`.
    pub fn hover_strong(&self) -> Color32 {
        if self.dark {
            Color32::from_gray(62)
        } else {
            Color32::from_gray(228)
        }
    }
}

/// Install colours and metrics into egui.
pub fn apply(ctx: &egui::Context, theme: &Theme, compact: bool) {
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
        // Whoever created the context may have switched blinking off (tests do).
        v.text_cursor.blink = style.visuals.text_cursor.blink;
        let r = theme.radius();
        let line = Stroke::new(1.0, theme.border);
        let ink = Stroke::new(1.0, theme.text);
        let control = if theme.dark {
            Color32::from_gray(56)
        } else {
            Color32::from_gray(254)
        };
        let pressed = if theme.dark {
            Color32::from_gray(48)
        } else {
            Color32::from_gray(224)
        };
        let w = &mut v.widgets;
        for vis in [
            &mut w.noninteractive,
            &mut w.inactive,
            &mut w.hovered,
            &mut w.active,
            &mut w.open,
        ] {
            vis.corner_radius = r;
            vis.expansion = 0.0;
            vis.fg_stroke = ink;
            vis.bg_stroke = line;
            vis.bg_fill = control;
            vis.weak_bg_fill = control;
        }
        w.noninteractive.bg_fill = theme.raised;
        w.noninteractive.weak_bg_fill = theme.raised;
        w.hovered.bg_fill = theme.hover_strong();
        w.hovered.weak_bg_fill = theme.hover_strong();
        w.active.bg_fill = pressed;
        w.active.weak_bg_fill = pressed;
        // Also the look of a widget with keyboard focus, so it must be clearly visible.
        w.active.bg_stroke = Stroke::new(1.0, theme.accent);
        v.selection.bg_fill = mix(theme.field, theme.accent, 0.45);
        v.selection.stroke = ink;
        v.hyperlink_color = theme.accent;
        v.weak_text_color = Some(theme.text_dim);
        v.extreme_bg_color = theme.field;
        v.text_edit_bg_color = Some(theme.field);
        v.faint_bg_color = theme.hover;
        v.error_fg_color = theme.danger;
        v.panel_fill = theme.bg;
        v.window_fill = theme.raised;
        v.window_stroke = line;
        v.window_corner_radius = CornerRadius::same(8);
        v.menu_corner_radius = CornerRadius::same(8);
        let shade = if theme.dark { 110 } else { 45 };
        v.popup_shadow = Shadow {
            offset: [0, 6],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(shade),
        };
        v.window_shadow = Shadow {
            offset: [0, 12],
            blur: 32,
            spread: 0,
            color: Color32::from_black_alpha(shade),
        };
        style.visuals = v;

        let body = if compact { 12.5 } else { 13.0 };
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Body, FontId::proportional(body)),
            (TextStyle::Button, FontId::proportional(body)),
            (TextStyle::Heading, FontId::proportional(18.0)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
        ]
        .into();
        let s = &mut style.spacing;
        s.item_spacing = vec2(6.0, if compact { 3.0 } else { 5.0 });
        s.button_padding = vec2(10.0, if compact { 3.0 } else { 5.0 });
        s.interact_size = vec2(32.0, if compact { 22.0 } else { 28.0 });
        s.menu_margin = Margin::same(4);
        s.icon_width = 16.0;
        style.interaction.selectable_labels = false;
        style.interaction.tooltip_delay = 0.45;
    });
}

pub const MEDIUM: &str = "medium";

/// Heavier cut of the UI font, for headings and active items.
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}

fn system_font(file: &str) -> Option<Vec<u8>> {
    let dir = std::env::var_os("WINDIR")?;
    std::fs::read(std::path::Path::new(&dir).join("Fonts").join(file)).ok()
}

/// The fonts needed for the first frame. The large fallbacks for other scripts are installed by [`LazyFallback`] when a
/// character needs them, so they cost neither start-up time nor memory otherwise.
pub fn install_fonts(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    let base = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut medium = base.clone();
    if let Some(bytes) = system_font("SegUIVar.ttf").or_else(|| system_font("segoeui.ttf")) {
        let regular = FontData::from_owned(bytes);
        // The variable font contains every weight; the static one ignores the coordinate.
        let tweak = FontTweak {
            coords: egui::epaint::text::VariationCoords::new([(b"wght", 600.0)]),
            ..Default::default()
        };
        defs.font_data
            .insert("ui-medium".into(), Arc::new(regular.clone().tweak(tweak)));
        defs.font_data.insert("ui".into(), Arc::new(regular));
        defs.families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "ui".into());
        medium.insert(0, "ui-medium".into());
    }
    defs.families
        .insert(FontFamily::Name(MEDIUM.into()), medium);
    if let Some(bytes) = system_font("consola.ttf").or_else(|| system_font("CascadiaMono.ttf")) {
        // The default instance of the variable font is heavier than normal text.
        let regular = FontTweak {
            coords: egui::epaint::text::VariationCoords::new([(b"wght", 400.0)]),
            ..Default::default()
        };
        let font = FontData::from_owned(bytes).tweak(regular);
        defs.font_data.insert("mono".into(), Arc::new(font));
        defs.families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "mono".into());
    }
    let mut icon_family = base;
    let icon_font = fx_shell::system::icon_font();
    icons::set_available(icon_font.is_some());
    if let Some(bytes) = icon_font {
        defs.font_data
            .insert("icons".into(), Arc::new(FontData::from_owned(bytes)));
        icon_family.insert(0, "icons".into());
    }
    defs.families
        .insert(FontFamily::Name(icons::FAMILY.into()), icon_family);
    ctx.set_fonts(defs);
    ctx.set_font_providers(vec![Arc::new(LazyFallback {
        ctx: ctx.clone(),
        started: Mutex::new(false),
    })]);
}

/// Loads the fallback fonts for other scripts on a worker the first time any character is missing.
struct LazyFallback {
    ctx: egui::Context,
    started: Mutex<bool>,
}

impl egui::FontProvider for LazyFallback {
    fn font_for(&self, _request: &egui::FallbackRequest<'_>) -> Option<FontInsert> {
        let mut started = self.started.lock();
        if !std::mem::replace(&mut *started, true) {
            let ctx = self.ctx.clone();
            // Called while egui holds its lock: only start the thread here, touch the context from there.
            let _ = std::thread::Builder::new()
                .name("chrome-fonts".into())
                .spawn(move || {
                    for (name, bytes) in fx_shell::system::ui_fonts().into_iter().skip(1) {
                        let families = [
                            FontFamily::Proportional,
                            FontFamily::Name(MEDIUM.into()),
                            FontFamily::Monospace,
                        ]
                        .into_iter()
                        .map(|family| egui::epaint::text::InsertFontFamily {
                            family,
                            priority: egui::epaint::text::FontPriority::Lowest,
                        })
                        .collect();
                        ctx.add_font(FontInsert::new(
                            &name,
                            FontData::from_owned(bytes),
                            families,
                        ));
                    }
                    ctx.request_repaint();
                });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accent_is_readable_in_both_modes() {
        for accent in [
            (0, 0, 0),
            (255, 255, 255),
            (0, 120, 212),
            (255, 185, 0),
            (90, 0, 20),
        ] {
            for choice in [ThemeChoice::Light, ThemeChoice::Dark] {
                let s = Settings {
                    theme: choice,
                    ..Default::default()
                };
                let t = Theme::new(
                    &s,
                    SystemLook {
                        dark: false,
                        accent,
                    },
                );
                assert!(contrast(t.accent, t.panel) >= 4.4, "{accent:?} {choice:?}");
                assert!(
                    contrast(t.on_accent, t.accent) >= 4.5,
                    "{accent:?} {choice:?}"
                );
                assert!(contrast(t.text, t.selected) >= 4.5, "{accent:?} {choice:?}");
                assert!(contrast(t.text_dim, t.bg) >= 4.5, "{accent:?} {choice:?}");
            }
        }
    }
}
