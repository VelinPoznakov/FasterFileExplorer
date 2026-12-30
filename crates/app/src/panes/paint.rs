//! Small drawing helpers: text with elision, pictures, badges.
use super::body::ItemState;
use crate::chrome::Theme;
use crate::pictures::Pic;
use crate::state::{ImageCache, Pane};
use eframe::egui::text::{LayoutJob, LayoutSection, TextFormat, TextWrapping};
use eframe::egui::{
    Align, Color32, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureHandle,
    pos2, vec2,
};
use eframe::epaint::RectShape;
use eframe::epaint::text::Glyph;
use fx_core::tags::TagSet;
use fx_core::{Entry, Location};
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

/// A name on one line, shortened in the middle if necessary: its end tells apart what a camera or a scanner has numbered,
/// and shows the type. `true` = not all of it can be seen.
pub fn name(p: &Painter, t: Text) -> (Arc<Galley>, bool) {
    if t.rows != 1 || t.mark.is_some() {
        let g = galley(p, t);
        let elided = g.elided;
        return (g, elided);
    }
    let (text, width, font) = (t.text, t.width, t.font.clone());
    let line = |text: &str, width: f32| {
        let (font, color, align) = (t.font.clone(), t.color, t.align);
        let (rows, mark) = (1, None);
        galley(
            p,
            Text {
                text,
                font,
                color,
                width,
                rows,
                align,
                mark,
            },
        )
    };
    let whole = line(text, f32::INFINITY);
    if whole.size().x <= width {
        return (whole, false);
    }
    let dots = p.layout_no_wrap("…".to_owned(), font, t.color).size().x;
    let glyphs = whole
        .rows
        .first()
        .map(|r| r.glyphs.as_slice())
        .unwrap_or_default();
    let mut room = width - dots;
    // Next to each other the two parts may be a little wider than in the whole.
    for _ in 0..3 {
        let Some(short) = shorten(text, glyphs, room) else {
            break;
        };
        let g = line(&short, f32::INFINITY);
        if g.size().x <= width {
            return (g, true);
        }
        room -= g.size().x - width + 0.5;
    }
    (line(text, width), true)
}

/// Keep the start and the end of `text` within `room`. `None` if that would not leave enough to be recognised.
fn shorten(text: &str, glyphs: &[Glyph], room: f32) -> Option<String> {
    /// Of the room, for the end of the name.
    const END: f32 = 0.4;
    /// Characters of the name in front of the extension.
    const LEAST: usize = 3;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if glyphs.len() != chars.len() {
        return None;
    }
    let right = glyphs.last().map(|g| g.pos.x + g.advance_width)?;
    // Where a name may be cut: not in front of something that belongs to the character before.
    let cut = |i: usize| {
        let joined = |c: char| matches!(c, '\u{200d}' | '\u{fe00}'..='\u{fe0f}' | '\u{300}'..='\u{36f}' | '\u{1f3fb}'..='\u{1f3ff}');
        !joined(chars[i].1) && chars[i - 1].1 != '\u{200d}'
    };
    let dot = chars
        .iter()
        .rposition(|(_, c)| *c == '.')
        .filter(|&i| i > 0)
        .unwrap_or(chars.len());
    let wanted = dot.saturating_sub(LEAST);
    let from = |i: usize| right - glyphs[i].pos.x;
    let mut end = (1..chars.len()).find(|&i| from(i) <= room * END && cut(i))?;
    if end > wanted {
        // A long extension may have more, but not most of the room.
        end = (wanted.max(1)..=dot.min(chars.len() - 1))
            .find(|&i| from(i) <= room * 0.6 && cut(i))?;
    }
    let left = room - from(end);
    let head = (1..end)
        .rev()
        .find(|&i| glyphs[i].pos.x <= left && cut(i))?;
    if head < LEAST {
        return None;
    }
    let (head, end) = (
        text[..chars[head].0].trim_end(),
        text[chars[end].0..].trim_start(),
    );
    Some(format!("{head}…{end}"))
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

const DOT: f32 = 9.0;
const DOT_STEP: f32 = 11.0;
/// Between the name and the first dot.
const DOT_GAP: f32 = 7.0;

/// Room for the dots of so many tags, with the gap in front of them.
pub fn dots_width(count: usize) -> f32 {
    match count {
        0 => 0.0,
        n => DOT_GAP + DOT + (n - 1) as f32 * DOT_STEP,
    }
}

/// What the dots in this list need beside the longest name.
pub fn dots_room(pane: &mut Pane) -> f32 {
    let inner = &pane.inner;
    if inner.tags.is_empty() {
        return 0.0;
    }
    if let Some(room) = inner.dots {
        return room;
    }
    let most = match pane.location() {
        Location::Folder(dir) => {
            let depth = dir.components().count() + 1;
            let below = inner.tags.list(Some(dir));
            let here = below.filter(|(path, _)| path.components().count() == depth);
            here.map(|(_, set)| set.len()).max().unwrap_or(0)
        }
        Location::Search { .. } => 1,
        _ => 0,
    };
    let room = dots_width(most);
    pane.inner.dots = Some(room);
    room
}

/// As many of the tags as fit beside a name that has this much room, which stays legible.
pub fn fitting(tags: TagSet, room: f32) -> usize {
    let fits = |n: &usize| dots_width(*n) <= room * 0.4;
    (1..=tags.len()).take_while(fits).last().unwrap_or(0)
}

/// The first `count` tags as coloured dots behind a name that ends at `right`.
pub fn dots(p: &Painter, tags: TagSet, count: usize, right: Pos2, st: &ItemState, theme: &Theme) {
    let mut center = pos2(right.x + DOT_GAP + DOT / 2.0, right.y);
    for tag in tags.iter().take(count) {
        let color = theme.tag(tag).gamma_multiply(st.opacity());
        p.circle_filled(center, DOT / 2.0, color);
        if st.selected {
            // Some of the colours come close to that of the selection.
            let ring = Stroke::new(1.0, st.ink(theme, theme.text));
            p.circle_stroke(center, DOT / 2.0, ring);
        }
        center.x += DOT_STEP;
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui;

    fn shown(ctx: &egui::Context, text: &str, width: f32) -> (String, bool) {
        let mut out = Default::default();
        let mut output = ctx.run_ui(Default::default(), |ui| {
            let t = Text {
                text,
                font: FontId::proportional(14.0),
                color: Color32::BLACK,
                width,
                rows: 1,
                align: Align::Min,
                mark: None,
            };
            let (g, cut_off) = name(ui.painter(), t);
            assert!(
                g.size().x <= width.max(20.0) + 0.6,
                "{text}: {}",
                g.size().x
            );
            let chars = g.rows.iter().flat_map(|r| r.glyphs.iter().map(|g| g.chr));
            out = (chars.collect(), cut_off);
        });
        output.textures_delta.clear();
        out
    }

    #[test]
    fn long_names_keep_their_end() {
        let ctx = egui::Context::default();
        let short = "IMG_0001.jpg";
        assert_eq!(shown(&ctx, short, 300.0), (short.to_owned(), false));
        for (text, end) in [
            (
                "Minutes of the yearly meeting of the committee, part 12.docx",
                "12.docx",
            ),
            (
                "Протокол от годишното събрание на комисията, част 12.docx",
                "12.docx",
            ),
            (
                "a very long name without any extension at all but with number 77",
                " 77",
            ),
            (
                "Something with a rather unusual ending.configuration",
                "ing.configuration",
            ),
        ] {
            let (now, cut_off) = shown(&ctx, text, 200.0);
            let (head, tail) = now.split_once('…').unwrap();
            assert!(
                cut_off && text.starts_with(head) && text.ends_with(tail),
                "{now}"
            );
            assert!(tail.ends_with(end), "{now}");
            assert!(head.chars().count() >= 3, "{now}");
        }
    }

    #[test]
    fn hopeless_cases_lose_their_end() {
        let ctx = egui::Context::default();
        for (text, width) in [
            ("notes.averyveryveryverylongextensionthatneverends", 120.0),
            ("Minutes of the yearly meeting.docx", 30.0),
            ("Minutes of the yearly meeting.docx", 1.0),
        ] {
            let (now, cut_off) = shown(&ctx, text, width);
            assert!(cut_off && now.ends_with('…'), "{now}");
        }
    }

    #[test]
    fn characters_made_of_several_parts_stay_whole() {
        let ctx = egui::Context::default();
        let text = "e\u{301}".repeat(60) + ".txt";
        for width in 60..200 {
            let (now, _) = shown(&ctx, &text, width as f32);
            assert!(!now.contains("…\u{301}"), "{now}");
        }
    }
}
