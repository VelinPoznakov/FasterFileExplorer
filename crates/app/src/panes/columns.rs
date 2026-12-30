//! Widths of the columns in the List view: each one is as wide as its longest name.
use super::View;
use super::{layout, paint};
use eframe::egui::{FontId, TextStyle, Ui, Vec2};
use fx_core::Entry;
use fx_core::view::ViewMode;
use rayon::prelude::*;
use std::collections::HashSet;
use std::sync::Arc;

const WIDTHS: std::ops::RangeInclusive<f32> = 150.0..=400.0;

/// What the result depends on, apart from entries and view: `sync::view_changed` drops it when those change.
#[derive(PartialEq)]
struct Key {
    /// While the previous folder is still on display, its list is another one.
    order: (usize, usize),
    rows: u32,
    checks: bool,
    font: FontId,
    ppp: f32,
    collapsed: HashSet<String>,
}

pub struct Columns {
    key: Key,
    starts: Arc<[f64]>,
}

/// Start of every column, and the end of the last one.
pub fn of(v: &mut View, ui: &Ui, size: Vec2, checks: bool) -> Arc<[f64]> {
    if v.pane.folder_view.mode != ViewMode::List {
        return Arc::default();
    }
    let dots = paint::dots_room(v.pane);
    let font = TextStyle::Body.resolve(ui.style());
    let (view, inner) = (&v.pane.view, &mut v.pane.inner);
    let rows = layout::list_rows(size, !view.groups.is_empty(), v.theme.row_height);
    let order = (view.order.as_ptr() as usize, view.order.len());
    let ppp = ui.pixels_per_point();
    if let Some(c) = &inner.columns {
        let k = &c.key;
        let same = (k.order, k.rows, k.checks, k.ppp) == (order, rows, checks, ppp);
        if same && k.font == font && k.collapsed == inner.collapsed {
            return c.starts.clone();
        }
    }
    let glyphs = Glyphs::new(ui, &font);
    let collapsed = |g: &str| inner.collapsed.contains(g);
    let lines = layout::list_lines(view.order.len(), &view.groups, &collapsed, rows);
    let extra = if checks { 84.0 } else { 64.0 } + dots;
    let entries: &[Entry] = &v.pane.entries;
    let width = |line: &std::ops::Range<u32>| {
        let items = view.order.get(line.start as usize..line.end as usize);
        let names = items.unwrap_or_default().iter();
        let names = names.filter_map(|&i| entries.get(i as usize));
        let longest = names.map(|e| glyphs.width(&e.name)).fold(0.0, f32::max);
        (longest + extra)
            .ceil()
            .clamp(*WIDTHS.start(), *WIDTHS.end())
    };
    // Some 100,000 names take a few milliseconds on one core.
    let widths: Vec<f32> = lines.par_iter().with_min_len(64).map(width).collect();
    let mut starts = Vec::with_capacity(widths.len() + 1);
    let mut at = 0.0;
    starts.push(at);
    for w in widths {
        at += f64::from(w);
        starts.push(at);
    }
    let starts: Arc<[f64]> = starts.into();
    let key = Key {
        order,
        rows,
        checks,
        font,
        ppp,
        collapsed: inner.collapsed.clone(),
    };
    inner.columns = Some(Columns {
        key,
        starts: starts.clone(),
    });
    starts
}

/// Widths of the usual letters, so that names can be measured without laying them out.
struct Glyphs {
    ascii: [f32; 128],
    cyrillic: [f32; 96],
    em: f32,
}

impl Glyphs {
    fn new(ui: &Ui, font: &FontId) -> Self {
        ui.fonts_mut(|f| {
            let mut of = |c: u32| char::from_u32(c).map_or(0.0, |c| f.glyph_width(font, c));
            Self {
                ascii: std::array::from_fn(|n| if n < 32 { 0.0 } else { of(n as u32) }),
                cyrillic: std::array::from_fn(|n| of(0x400 + n as u32)),
                em: of(u32::from('m')),
            }
        })
    }

    fn width(&self, name: &str) -> f32 {
        let of = |c: char| match c as usize {
            n @ 0..128 => self.ascii[n],
            n @ 0x400..0x460 => self.cyrillic[n - 0x400],
            // Chinese, Japanese, Korean, pictures.
            0x1100.. => self.em * 1.3,
            _ => self.em,
        };
        name.chars().map(of).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, Color32};

    #[test]
    fn names_fit_and_little_room_is_left() {
        let ctx = egui::Context::default();
        let mut seen = 0;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = TextStyle::Body.resolve(ui.style());
            let glyphs = Glyphs::new(ui, &font);
            for name in [
                "IMG_20240102_103015.jpg",
                "WWWWWWWWWWWW MMMMMM.TXT",
                "iiiillll.i",
                "Договор за наем (копие).docx",
            ] {
                let galley = ui
                    .painter()
                    .layout_no_wrap(name.into(), font.clone(), Color32::WHITE);
                let (ours, real) = (glyphs.width(name), galley.size().x);
                assert!(
                    ours > real - 1.5 && ours < real * 1.06 + 2.0,
                    "{name} {ours} {real}"
                );
                seen += 1;
            }
        })
        .textures_delta
        .clear();
        assert!(seen >= 4);
    }
}
