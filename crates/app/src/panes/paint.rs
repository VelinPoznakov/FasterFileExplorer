//! Small drawing helpers: text with elision, stand-in icons, overlays.
use crate::chrome::Theme;
use eframe::egui::text::{LayoutJob, LayoutSection, TextFormat, TextWrapping};
use eframe::egui::{
    Align, Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke, StrokeKind,
    pos2, vec2,
};
use std::ops::Range;
use std::sync::Arc;

pub struct Text<'a> {
    pub text: &'a str,
    pub font: FontId,
    pub color: Color32,
    pub width: f32,
    pub rows: usize,
    pub align: Align,
    /// Byte range to emphasise (filter match) and its background.
    pub mark: Option<(Range<usize>, Color32)>,
}

pub fn galley(p: &Painter, t: Text) -> Arc<Galley> {
    let format = TextFormat {
        font_id: t.font,
        color: t.color,
        ..Default::default()
    };
    let mut sections = Vec::with_capacity(3);
    let mut add = |r: Range<usize>, background: Color32| {
        if !r.is_empty() {
            let format = TextFormat {
                background,
                ..format.clone()
            };
            sections.push(LayoutSection {
                leading_space: 0.0,
                wrap_indent: 0.0,
                byte_range: r.start.into()..r.end.into(),
                format,
            });
        }
    };
    match t.mark {
        Some((m, color)) if m.end <= t.text.len() => {
            add(0..m.start, Color32::TRANSPARENT);
            add(m.clone(), color);
            add(m.end..t.text.len(), Color32::TRANSPARENT);
        }
        _ => add(0..t.text.len(), Color32::TRANSPARENT),
    }
    p.layout_job(LayoutJob {
        text: t.text.to_owned(),
        sections,
        wrap: TextWrapping {
            max_width: t.width.max(1.0),
            max_rows: t.rows,
            break_anywhere: t.rows == 1,
            overflow_character: Some('…'),
        },
        break_on_newline: false,
        halign: t.align,
        ..Default::default()
    })
}

/// Paint one or more lines inside `rect`: vertically centred, horizontally as laid out. Returns the painted area.
pub fn text_in(p: &Painter, rect: Rect, g: Arc<Galley>, color: Color32) -> Rect {
    let x = match g.job.halign {
        Align::Min => rect.left(),
        Align::Center => rect.center().x,
        Align::Max => rect.right(),
    };
    let pos = pos2(x, rect.center().y - g.size().y / 2.0);
    let area = g.rect.translate(pos.to_vec2());
    p.galley(pos, g, color);
    area
}

/// Shown until the real icon has been loaded.
pub fn stand_in(p: &Painter, rect: Rect, folder: bool, opacity: f32) {
    let s = rect.width().min(rect.height());
    let r = Rect::from_center_size(rect.center(), vec2(s, s));
    let at = |x: f32, y: f32| pos2(r.left() + x * s, r.top() + y * s);
    let radius = CornerRadius::same((s * 0.07).clamp(1.0, 12.0) as u8);
    if folder {
        let back = Color32::from_rgb(222, 165, 45).gamma_multiply(opacity);
        let front = Color32::from_rgb(255, 208, 90).gamma_multiply(opacity);
        p.rect_filled(
            Rect::from_min_max(at(0.06, 0.16), at(0.46, 0.5)),
            radius,
            back,
        );
        p.rect_filled(
            Rect::from_min_max(at(0.06, 0.24), at(0.94, 0.84)),
            radius,
            back,
        );
        p.rect_filled(
            Rect::from_min_max(at(0.06, 0.34), at(0.94, 0.86)),
            radius,
            front,
        );
    } else {
        let page = Rect::from_min_max(at(0.18, 0.06), at(0.82, 0.94));
        let fill = Color32::from_rgb(242, 244, 247).gamma_multiply(opacity);
        let line = Color32::from_rgb(150, 158, 168).gamma_multiply(opacity);
        p.rect(
            page,
            radius,
            fill,
            Stroke::new((s / 32.0).clamp(1.0, 3.0), line),
            StrokeKind::Inside,
        );
        for i in 0..3 {
            let y = 0.34 + 0.16 * i as f32;
            p.line_segment(
                [at(0.3, y), at(0.7, y)],
                Stroke::new((s / 32.0).clamp(1.0, 4.0), line),
            );
        }
    }
}

/// Small arrow in the lower left corner of an icon.
pub fn link_overlay(p: &Painter, icon: Rect) {
    let s = (icon.width() * 0.34).clamp(7.0, 22.0);
    let r = Rect::from_min_size(pos2(icon.left(), icon.bottom() - s), vec2(s, s));
    p.rect(
        r,
        1,
        Color32::WHITE,
        Stroke::new(0.5, Color32::GRAY),
        StrokeKind::Inside,
    );
    let stroke = Stroke::new((s / 8.0).max(1.0), Color32::from_rgb(20, 100, 200));
    let (a, b) = (
        r.min + vec2(s * 0.25, s * 0.75),
        r.min + vec2(s * 0.75, s * 0.25),
    );
    p.line_segment([a, b], stroke);
    p.line_segment([b, b - vec2(s * 0.4, 0.0)], stroke);
    p.line_segment([b, b + vec2(0.0, s * 0.4)], stroke);
}

/// Small cloud: the content is not on this PC.
pub fn cloud_overlay(p: &Painter, icon: Rect) {
    let s = (icon.width() * 0.42).clamp(8.0, 26.0);
    let r = Rect::from_min_size(
        pos2(icon.right() - s, icon.bottom() - s * 0.7),
        vec2(s, s * 0.7),
    );
    for (grow, color) in [
        (s * 0.07, Color32::WHITE),
        (0.0, Color32::from_rgb(40, 130, 220)),
    ] {
        let base = r.bottom() - s * 0.2;
        p.circle_filled(pos2(r.left() + s * 0.24, base), s * 0.18 + grow, color);
        p.circle_filled(
            pos2(r.left() + s * 0.5, base - s * 0.14),
            s * 0.24 + grow,
            color,
        );
        p.circle_filled(
            pos2(r.left() + s * 0.77, base - s * 0.02),
            s * 0.2 + grow,
            color,
        );
        let bar = Rect::from_min_max(
            pos2(r.left() + s * 0.24, base),
            pos2(r.left() + s * 0.77, base + s * 0.18),
        );
        p.rect_filled(bar.expand(grow), 0, color);
    }
}

pub fn check_box(p: &Painter, rect: Rect, on: bool, theme: &Theme) {
    let r = Rect::from_center_size(rect.center(), vec2(15.0, 15.0));
    if on {
        p.rect_filled(r, 3, theme.accent);
        let points = vec![
            r.min + vec2(3.5, 7.5),
            r.min + vec2(6.5, 10.5),
            r.min + vec2(11.5, 4.5),
        ];
        p.add(Shape::line(
            points,
            Stroke::new(
                1.8,
                if theme.dark {
                    Color32::BLACK
                } else {
                    Color32::WHITE
                },
            ),
        ));
    } else {
        p.rect(
            r,
            3,
            theme.surface,
            Stroke::new(1.0, theme.text_dim),
            StrokeKind::Inside,
        );
    }
}

/// `open`: pointing down, else to the right.
pub fn chevron(p: &Painter, c: Pos2, open: bool, color: Color32) {
    let s = 3.5;
    let points = if open {
        vec![
            c + vec2(-s, -s / 2.0),
            c + vec2(0.0, s / 2.0),
            c + vec2(s, -s / 2.0),
        ]
    } else {
        vec![
            c + vec2(-s / 2.0, -s),
            c + vec2(s / 2.0, 0.0),
            c + vec2(-s / 2.0, s),
        ]
    };
    p.add(Shape::line(points, Stroke::new(1.5, color)));
}
