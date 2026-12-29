//! Small drawing helpers: text with elision, pictures, badges.
use crate::chrome::Theme;
use crate::pictures::Pic;
use crate::state::ImageCache;
use eframe::egui::text::{LayoutJob, LayoutSection, TextFormat, TextWrapping};
use eframe::egui::{
    Align, Color32, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureHandle,
    pos2, vec2,
};
use eframe::epaint::RectShape;
use fx_core::Entry;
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

/// Paint a picture into `rect`, pixel by pixel when it has the right size.
pub fn picture(p: &Painter, tex: &TextureHandle, rect: Rect, opacity: f32) {
    let uv = Rect::from_min_size(pos2(0.0, 0.0), vec2(1.0, 1.0));
    let r = place(p, tex, rect);
    p.image(tex.id(), r, uv, Color32::WHITE.gamma_multiply(opacity));
}

/// Thumbnail with rounded corners and a hairline around it.
pub fn thumbnail(p: &Painter, tex: &TextureHandle, rect: Rect, opacity: f32, theme: &Theme) {
    let r = place(p, tex, rect);
    let radius = (r.width().min(r.height()) / 6.0).min(6.0) as u8;
    let white = Color32::WHITE.gamma_multiply(opacity);
    let uv = Rect::from_min_size(pos2(0.0, 0.0), vec2(1.0, 1.0));
    p.add(RectShape::filled(r, radius, white).with_texture(tex.id(), uv));
    let edge = Stroke::new(1.0, theme.line.gamma_multiply(opacity));
    p.rect_stroke(r, radius, edge, StrokeKind::Outside);
}

/// Centred in `rect` on whole pixels, with the original proportions and never blown up.
fn place(p: &Painter, tex: &TextureHandle, rect: Rect) -> Rect {
    let size = tex.resolution_vec2();
    let ppp = p.pixels_per_point();
    let scale = (rect.width() / size.x.max(1.0))
        .min(rect.height() / size.y.max(1.0))
        .min(1.0 / ppp);
    let min = rect.center() - size * scale / 2.0;
    let snap = |v: f32| (v * ppp).round() / ppp;
    Rect::from_min_size(pos2(snap(min.x), snap(min.y)), size * scale)
}

/// Small pictures in the lower corners of an icon: links, and items whose content is not on this PC.
pub fn badges(p: &Painter, images: &mut ImageCache, icon: Rect, e: &Entry, theme: &Theme) {
    let mut badge = |pic: Pic, right: bool| {
        let s = (icon.width() * 0.42).clamp(10.0, 32.0);
        let x = if right {
            icon.right() - s * 0.9
        } else {
            icon.left() - s * 0.1
        };
        let r = Rect::from_min_size(pos2(x, icon.bottom() - s * 0.95), vec2(s, s));
        let px = (s * p.pixels_per_point()).round() as u32;
        if let Some(tex) = images.picture(pic, px) {
            // The cloud is as blue as the folders behind it.
            if pic == Pic::Cloud {
                p.circle_filled(r.center(), s * 0.56, theme.raised);
            }
            picture(p, &tex, r, 1.0);
        }
    };
    if e.is_link() || e.ext().eq_ignore_ascii_case("lnk") {
        badge(Pic::Link, false);
    }
    if e.is_cloud_only() {
        badge(Pic::Cloud, true);
    }
}

/// `on_selection`: painted on the selection colour.
pub fn check_box(p: &Painter, rect: Rect, on: bool, on_selection: bool, theme: &Theme) {
    let r = Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
    if !on {
        let edge = Stroke::new(1.0, theme.text_faint);
        p.rect(r, 5, theme.field, edge, StrokeKind::Inside);
        return;
    }
    let (fill, ink) = if on_selection {
        (theme.on_accent, theme.selected)
    } else {
        (theme.accent, theme.on_accent)
    };
    p.rect_filled(r, 5, fill);
    let points = vec![
        r.min + vec2(4.0, 8.2),
        r.min + vec2(7.0, 11.2),
        r.min + vec2(12.0, 5.2),
    ];
    p.add(Shape::line(points, Stroke::new(1.8, ink)));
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
