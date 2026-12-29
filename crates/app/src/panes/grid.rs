//! Where icon, name and check box are inside an item's cell, and painting of all views except Details.
use super::body::{Frame, ItemState};
use super::paint::{self, Text};
use super::rows::Row;
use super::{View, layout};
use eframe::egui::{Align, Color32, Painter, Rect, pos2, vec2};
use fx_core::Entry;
use fx_core::view::{Column, ViewMode};

pub struct Parts {
    pub icon: Rect,
    /// Room for the name.
    pub text: Rect,
    pub check: Option<Rect>,
}

/// Width of the check box column of the Details view.
pub const CHECK: f32 = 24.0;

pub fn parts(f: &Frame, cell: Rect) -> Parts {
    let icon = layout::icon_size(f.mode);
    let beside = |left: f32, gap: f32| {
        let left = left + if f.checks { 18.0 } else { 0.0 };
        let i = Rect::from_center_size(
            pos2(cell.left() + left + icon / 2.0, cell.center().y),
            vec2(icon, icon),
        );
        let t = Rect::from_min_max(
            pos2(i.right() + gap, cell.top()),
            pos2((cell.right() - 6.0).max(i.right() + gap), cell.bottom()),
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
                pos2(col.left() + 8.0 + icon / 2.0, col.center().y),
                vec2(icon, icon),
            );
            (
                i,
                Rect::from_min_max(
                    pos2(i.right() + 7.0, col.top()),
                    pos2((col.right() - 6.0).max(i.right() + 7.0), col.bottom()),
                ),
            )
        }
        ViewMode::ExtraLarge | ViewMode::Large | ViewMode::Medium => {
            let i = Rect::from_center_size(
                pos2(cell.center().x, cell.top() + 8.0 + icon / 2.0),
                vec2(icon, icon),
            );
            let t = Rect::from_min_size(
                pos2(cell.left() + 6.0, i.bottom() + 4.0),
                vec2(cell.width() - 12.0, line * 2.0),
            );
            (i, t)
        }
        ViewMode::Small | ViewMode::List => beside(8.0, 7.0),
        ViewMode::Tiles => {
            let (i, t) = beside(8.0, 10.0);
            let top = cell.center().y - line * 1.5;
            (i, Rect::from_x_y_ranges(t.x_range(), top..=top + line))
        }
        ViewMode::Content => {
            let (i, t) = beside(10.0, 12.0);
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
            Rect::from_min_size(cell.min, vec2(CHECK, cell.height()))
        } else {
            let left = pos2(cell.left() + 3.0, cell.center().y - 10.0);
            let min = if layout::is_icon_grid(f.mode) {
                cell.min + vec2(4.0, 4.0)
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
    let inner = if layout::is_icon_grid(f.mode) {
        cell.shrink(2.0)
    } else {
        cell.shrink2(vec2(2.0, 0.5))
    };
    st.background(p, inner, &v.theme);
    let parts = parts(f, cell);
    row.paint_icon(p, v.images, parts.icon, st.opacity());
    super::body::overlays(p, parts.icon, e);
    let mut cut_off = false;
    if !st.renaming {
        let grid = layout::is_icon_grid(f.mode);
        let g = row.text(
            p,
            0,
            Text {
                text: name,
                font: f.font.clone(),
                color: st.text_color(&v.theme),
                width: parts.text.width(),
                rows: if grid { 2 } else { 1 },
                align: if grid { Align::Center } else { Align::Min },
                mark: f.mark(name, &v.theme),
            },
        );
        cut_off = g.elided;
        let area = if grid {
            parts.text.with_max_y(parts.text.top() + g.size().y)
        } else {
            parts.text
        };
        paint::text_in(p, area, g, v.theme.text);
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
                pos2(cell.right() - 14.0, parts.text.bottom()),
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
        paint::check_box(p, c, st.selected, &v.theme);
    }
    cut_off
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
    let color: Color32 = v.theme.text_dim.gamma_multiply(st.opacity());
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
