//! Where icon, name and check box are inside an item's cell, and painting of all views except Details.
use super::body::{Frame, ItemState};
use super::paint::{self, Text};
use super::rows::Row;
use super::{View, details, layout};
use eframe::egui::{Align, Galley, Painter, Rect, pos2, vec2};
use fx_core::Entry;
use fx_core::view::{Column, ViewMode};
use std::sync::Arc;

pub struct Parts {
    pub icon: Rect,
    /// Room for the name.
    pub text: Rect,
    pub check: Option<Rect>,
}

/// Width of the check box column of the Details view.
pub const CHECK: f32 = 22.0;

/// Background of a large icon.
pub fn tile(icon: Rect) -> Rect {
    icon.expand(layout::TILE_PAD)
}

pub fn parts(f: &Frame, cell: Rect) -> Parts {
    let icon = f.icon;
    let beside = |left: f32, gap: f32| {
        let left = left + if f.checks { 20.0 } else { 0.0 };
        let i = Rect::from_center_size(
            pos2(cell.left() + left + icon / 2.0, cell.center().y),
            vec2(icon, icon),
        );
        let t = Rect::from_min_max(
            pos2(i.right() + gap, cell.top()),
            pos2((cell.right() - 14.0).max(i.right() + gap), cell.bottom()),
        );
        (i, t)
    };
    let line = f.text_height;
    let (icon, text) = match f.mode {
        ViewMode::Details => {
            let (x, w) = f.name_column();
            let col =
                Rect::from_min_size(pos2(cell.left() + x, cell.top()), vec2(w, cell.height()));
            let i = Rect::from_center_size(
                pos2(col.left() + 12.0 + icon / 2.0, col.center().y),
                vec2(icon, icon),
            );
            (
                i,
                Rect::from_min_max(
                    pos2(i.right() + 12.0, col.top()),
                    pos2((col.right() - 6.0).max(i.right() + 12.0), col.bottom()),
                ),
            )
        }
        ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium => {
            let i = Rect::from_center_size(
                pos2(
                    cell.center().x,
                    cell.top() + layout::TILE_GAP + layout::TILE_PAD + icon / 2.0,
                ),
                vec2(icon, icon),
            );
            let t = Rect::from_min_size(
                pos2(cell.left() + 6.0, i.bottom() + layout::TILE_PAD + 5.0),
                vec2(cell.width() - 12.0, line * 2.0),
            );
            (i, t)
        }
        ViewMode::Small | ViewMode::List => beside(16.0, 10.0),
        ViewMode::Tiles => {
            let (i, t) = beside(16.0, 12.0);
            let top = cell.center().y - line * 1.5;
            (i, Rect::from_x_y_ranges(t.x_range(), top..=top + line))
        }
        ViewMode::Content => {
            let (i, t) = beside(22.0, 14.0);
            let top = cell.center().y - line;
            let width = (t.width() * 0.55).max(80.0_f32.min(t.width()));
            (
                i,
                Rect::from_min_size(pos2(t.left(), top), vec2(width, line)),
            )
        }
    };
    let check = f.checks.then(|| {
        if f.mode == ViewMode::Details {
            let min = cell.min + vec2(details::INSET + 6.0, 0.0);
            Rect::from_min_size(min, vec2(CHECK, cell.height()))
        } else {
            let left = pos2(cell.left() + 11.0, cell.center().y - 10.0);
            let min = if layout::is_icon_grid(f.mode) {
                tile(icon).min + vec2(3.0, 3.0)
            } else {
                left
            };
            Rect::from_min_size(min, vec2(20.0, 20.0))
        }
    });
    Parts { icon, text, check }
}

/// The part of `text` that a name of this width really covers.
pub fn label_area(mode: ViewMode, text: Rect, width: f32) -> Rect {
    if layout::is_icon_grid(mode) {
        return if width >= text.width() {
            text
        } else {
            Rect::from_center_size(text.center(), vec2(width + 8.0, text.height()))
        };
    }
    text.with_max_x((text.left() + width + 4.0).min(text.right()))
}

/// Returns true when the name is cut off.
#[expect(clippy::too_many_arguments)]
pub fn paint(
    v: &mut View,
    p: &Painter,
    f: &Frame,
    cell: Rect,
    e: &Entry,
    row: &Row,
    name: &str,
    st: &ItemState,
) -> bool {
    let grid = layout::is_icon_grid(f.mode);
    let parts = parts(f, cell);
    if grid {
        st.background(p, tile(parts.icon), 12, &v.theme);
    } else {
        let side = if f.mode == ViewMode::Content {
            details::INSET
        } else {
            details::INSET / 2.0
        };
        let rect = cell.shrink2(vec2(side, 1.0));
        st.background(p, rect, v.theme.rounding, &v.theme);
    }
    row.paint_icon(p, v.images, parts.icon, st.opacity(), st.strong(), &v.theme);
    paint::badges(p, v.images, parts.icon, e, &v.theme);
    let mut cut_off = false;
    if !st.renaming {
        // The name below a tile stands on the plain background.
        let color = if grid {
            v.theme.text.gamma_multiply(st.opacity())
        } else {
            st.ink(&v.theme, v.theme.text)
        };
        let dots = paint::fitting(row.tags, parts.text.width());
        let (g, some_missing) = row.name(
            p,
            Text {
                text: name,
                font: f.name_font(st.strong() && !grid),
                color,
                width: parts.text.width() - paint::dots_width(dots),
                rows: if grid { 2 } else { 1 },
                align: if grid { Align::Center } else { Align::Min },
                mark: f.mark(name, &v.theme),
            },
        );
        cut_off = some_missing;
        let area = if grid {
            parts.text.with_max_y(parts.text.top() + g.size().y)
        } else {
            parts.text
        };
        if dots == 0 {
            paint::text_in(p, area, g, v.theme.text);
        } else {
            paint_with_dots(p, area, g, row, dots, st, v);
        }
    }
    match f.mode {
        ViewMode::Tiles => {
            let below = |n: f32| parts.text.translate(vec2(0.0, f.text_height * n));
            let second = if e.parent.is_some() {
                row.cell(Column::Folder, e)
            } else {
                row.cell(Column::Type, e)
            };
            detail(v, p, f, row, 1, below(1.0), second, Align::Min, st);
            if !e.is_dir() {
                detail(v, p, f, row, 2, below(2.0), row.size(e), Align::Min, st);
            }
        }
        ViewMode::Content => {
            let below = parts.text.translate(vec2(0.0, f.text_height));
            let second = if e.parent.is_some() {
                row.cell(Column::Folder, e)
            } else {
                row.cell(Column::Type, e)
            };
            detail(v, p, f, row, 1, below, second, Align::Min, st);
            let right = Rect::from_min_max(
                pos2(parts.text.right() + 12.0, parts.text.top()),
                pos2(cell.right() - 22.0, parts.text.bottom()),
            );
            detail(
                v,
                p,
                f,
                row,
                2,
                right,
                row.cell(Column::Modified, e),
                Align::Max,
                st,
            );
            if !e.is_dir() {
                detail(
                    v,
                    p,
                    f,
                    row,
                    3,
                    right.translate(vec2(0.0, f.text_height)),
                    row.size(e),
                    Align::Max,
                    st,
                );
            }
        }
        _ => {}
    }
    if let Some(c) = parts.check.filter(|_| st.selected || st.hovered) {
        paint::check_box(p, c, st.selected, st.strong() && !grid, &v.theme);
    }
    cut_off
}

/// The dots stand behind the last line of the name; both together keep their place in the middle below a large icon.
fn paint_with_dots(
    p: &Painter,
    area: Rect,
    name: Arc<Galley>,
    row: &Row,
    dots: usize,
    st: &ItemState,
    v: &View,
) {
    let mut area = area;
    if name.job.halign == Align::Center {
        area = area.translate(vec2(-paint::dots_width(dots) / 2.0, 0.0));
    }
    let last = name.rows.last().map(|r| r.rect());
    let painted = paint::text_in(p, area, name.clone(), v.theme.text);
    let end = last.map_or(painted.right_center(), |line| {
        line.right_center() + (painted.min - name.rect.min)
    });
    paint::dots(p, row.tags, dots, end, st, &v.theme);
}

#[expect(clippy::too_many_arguments)]
fn detail(
    v: &View,
    p: &Painter,
    f: &Frame,
    row: &Row,
    slot: usize,
    rect: Rect,
    text: &str,
    align: Align,
    st: &ItemState,
) {
    if rect.width() < 12.0 || text.is_empty() {
        return;
    }
    let color = st.ink(&v.theme, v.theme.text_dim);
    let g = row.text(
        p,
        slot,
        Text {
            text,
            font: f.font.clone(),
            color,
            width: rect.width(),
            rows: 1,
            align,
            mark: None,
        },
    );
    paint::text_in(p, rect, g, color);
}
