//! The Details view: column header (sort, resize, reorder, choose) and rows.
use super::body::{Frame, ItemState};
use super::grid::{self, CHECK};
use super::paint::{self, Text, galley};
use super::rows::Row;
use super::util::paced_wake;
use super::{PanesState, View};
use crate::Action;
use crate::state::Pane;
use eframe::egui::{
    self, Align, CursorIcon, Id, Painter, PointerButton, Rect, Sense, Stroke, TextStyle, Ui, pos2,
    vec2,
};
use fx_core::settings::Settings;
use fx_core::view::Column;
use fx_core::{Entry, Location, format};

pub const HEADER: f32 = 28.0;
const MIN_WIDTH: f32 = 44.0;
const MAX_WIDTH: f32 = 1600.0;

pub const ALL: [Column; 6] = [
    Column::Name,
    Column::Modified,
    Column::Type,
    Column::Size,
    Column::Created,
    Column::Attributes,
];

pub fn title(col: Column, bin: bool) -> &'static str {
    match col {
        Column::Name => "Name",
        Column::Modified => "Date modified",
        Column::Type => "Type",
        Column::Size => "Size",
        Column::Created => "Date created",
        Column::Folder if bin => "Original location",
        Column::Folder => "Folder",
        Column::Deleted => "Date deleted",
        Column::Attributes => "Attributes",
    }
}

pub fn default_width(col: Column) -> f32 {
    match col {
        Column::Name => 320.0,
        Column::Folder => 260.0,
        Column::Type => 160.0,
        Column::Modified | Column::Created | Column::Deleted => 150.0,
        Column::Size | Column::Attributes => 90.0,
    }
}

/// The user's columns plus those that the current location needs.
pub fn columns(v: &View) -> Vec<(Column, f32)> {
    let mut out: Vec<(Column, f32)> = Vec::with_capacity(8);
    for &(col, w) in &v.settings.columns {
        let special = matches!(col, Column::Folder | Column::Deleted);
        if !special && !out.iter().any(|(c, _)| *c == col) {
            out.push((col, w.clamp(MIN_WIDTH, MAX_WIDTH)));
        }
    }
    let name = match out.iter().position(|(c, _)| *c == Column::Name) {
        Some(i) => i,
        None => {
            out.insert(0, (Column::Name, default_width(Column::Name)));
            0
        }
    };
    match v.pane.location() {
        Location::RecycleBin => {
            out.insert(name + 1, (Column::Folder, v.st.folder_width));
            out.insert(name + 2, (Column::Deleted, v.st.deleted_width));
        }
        Location::Search { .. } => out.insert(name + 1, (Column::Folder, v.st.folder_width)),
        _ => {}
    }
    out
}

pub fn set_width(settings: &mut Settings, st: &mut PanesState, col: Column, width: f32) {
    let width = width.clamp(MIN_WIDTH, MAX_WIDTH);
    match col {
        Column::Folder => st.folder_width = width,
        Column::Deleted => st.deleted_width = width,
        _ => match settings.columns.iter_mut().find(|(c, _)| *c == col) {
            Some((_, w)) => *w = width,
            None => settings.columns.insert(0, (col, width)),
        },
    }
}

pub fn toggle(settings: &mut Settings, col: Column) {
    if matches!(col, Column::Name | Column::Folder | Column::Deleted) {
        return;
    }
    match settings.columns.iter().position(|(c, _)| *c == col) {
        Some(i) => {
            settings.columns.remove(i);
        }
        None => settings.columns.push((col, default_width(col))),
    }
}

/// Width that fits the content. Only the longest few texts are measured.
pub fn best_width(ui: &egui::Context, settings: &Settings, pane: &Pane, col: Column) -> f32 {
    let bin = *pane.location() == Location::RecycleBin;
    let text = |e: &Entry| match col {
        Column::Name => super::rows::display_name(e, settings.show_extensions).to_owned(),
        Column::Type => fx_shell::system::type_name(e.ext(), e.is_dir()),
        Column::Size => {
            if e.is_dir() {
                String::new()
            } else {
                format::size_kb(e.size)
            }
        }
        Column::Modified => fx_shell::system::format_time(e.modified),
        Column::Created => fx_shell::system::format_time(e.created),
        Column::Deleted => {
            fx_shell::system::format_time(e.recycle.as_ref().map_or(0, |r| r.deleted))
        }
        Column::Folder => match &e.recycle {
            Some(r) => r.original_dir.display().to_string(),
            None => e
                .parent
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        },
        Column::Attributes => "RHSACE".to_owned(),
    };
    let entries = pane
        .view
        .order
        .iter()
        .filter_map(|&i| pane.entries.get(i as usize));
    let mut texts: Vec<String> = match col {
        // Dates have practically the same length everywhere; formatting 100k of them would be a waste.
        Column::Modified | Column::Created | Column::Deleted | Column::Attributes => {
            entries.take(200).map(text).collect()
        }
        Column::Name => {
            let mut all: Vec<&Entry> = entries.collect();
            let few = all.len().min(64);
            if few > 0 {
                all.select_nth_unstable_by_key(few - 1, |e| std::cmp::Reverse(e.name.len()));
            }
            all[..few].iter().map(|e| text(e)).collect()
        }
        _ => entries.take(5000).map(text).collect(),
    };
    texts.sort_unstable_by_key(|t| std::cmp::Reverse(t.len()));
    texts.truncate(64);
    texts.push(title(col, bin).to_owned());
    let font = TextStyle::Body.resolve(&ui.global_style());
    let widest = ui.fonts_mut(|f| {
        texts
            .into_iter()
            .map(|t| {
                f.layout_no_wrap(t, font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
            })
            .fold(0.0, f32::max)
    });
    let extra = if col == Column::Name { 46.0 } else { 26.0 };
    (widest + extra).clamp(MIN_WIDTH, MAX_WIDTH)
}

pub fn header(
    v: &mut View,
    ui: &mut Ui,
    rect: Rect,
    columns: &[(Column, f32)],
    scroll: f32,
    checks: bool,
) {
    let clip = rect.intersect(ui.clip_rect());
    let mut ui = ui.new_child(egui::UiBuilder::new().id_salt("header").max_rect(rect));
    ui.set_clip_rect(clip);
    let p = ui.painter().clone();
    let bin = *v.pane.location() == Location::RecycleBin;
    p.hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        Stroke::new(1.0, v.theme.border),
    );
    let base = Id::unique(("header", v.pane.id));
    let background = ui.interact(rect, base, Sense::CLICK);
    background.context_menu(|ui| menu(ui, v));
    let mut x = rect.left() - scroll;
    if checks {
        let all =
            !v.pane.view.order.is_empty() && v.pane.selection.len() == v.pane.view.order.len();
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(CHECK, rect.height()));
        paint::check_box(&p, r, all, &v.theme);
        if v.live && ui.interact(r, base.with("all"), Sense::CLICK).clicked() {
            v.actions.push(if all {
                Action::SelectNone
            } else {
                Action::SelectAll
            });
        }
        x += CHECK;
    }
    let sort = v.pane.folder_view.sort;
    let start = x;
    for &(col, width) in columns {
        let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(width, rect.height()));
        x += width;
        let sense = if v.live {
            Sense::CLICK | Sense::DRAG
        } else {
            Sense::hover()
        };
        let r = ui.interact(cell, base.with(col), sense);
        r.widget_info(|| {
            egui::WidgetInfo::labeled(egui::accesskit::Role::ColumnHeader, true, title(col, bin))
        });
        r.context_menu(|ui| menu(ui, v));
        if r.hovered() || r.dragged() {
            p.rect_filled(
                cell.shrink2(vec2(1.0, 2.0)),
                v.theme.rounding,
                v.theme.hover,
            );
        }
        if r.clicked() {
            v.actions.push(Action::SortBy(col));
        }
        if r.drag_started_by(PointerButton::Primary) {
            v.pane.inner.drag_column = Some((col, 0.0));
        }
        let sorted = sort.column == col;
        let color = if sorted {
            v.theme.text
        } else {
            v.theme.text_dim
        };
        let room = cell.shrink2(vec2(8.0, 0.0));
        let align = if col == Column::Size {
            Align::Max
        } else {
            Align::Min
        };
        let arrow = if sorted { 14.0 } else { 0.0 };
        let text = Text {
            text: title(col, bin),
            font: TextStyle::Body.resolve(ui.style()),
            color,
            width: room.width() - arrow,
            rows: 1,
            align,
            mark: None,
        };
        let area = if align == Align::Max {
            room.with_max_x(room.right() - arrow)
        } else {
            room
        };
        paint::text_in(&p, area, galley(&p, text), color);
        if sorted {
            sort_arrow(
                &p,
                pos2(room.right() - 4.0, room.center().y),
                sort.descending,
                v,
            );
        }
    }
    // The handles lie on top of the neighbouring cells.
    let mut x = start;
    for &(col, width) in columns {
        x += width;
        let handle = Rect::from_center_size(pos2(x, rect.center().y), vec2(9.0, rect.height()));
        p.vline(
            x - 0.5,
            rect.y_range().shrink(6.0),
            Stroke::new(1.0, v.theme.border),
        );
        if !v.live {
            continue;
        }
        let r = ui.interact(handle, base.with((col, "size")), Sense::CLICK | Sense::DRAG);
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeColumn);
        }
        if r.double_clicked() {
            let best = best_width(ui.ctx(), v.settings, v.pane, col);
            set_width(v.settings, v.st, col, best);
        } else if let Some(at) = r
            .interact_pointer_pos()
            .filter(|_| r.dragged_by(PointerButton::Primary))
        {
            set_width(v.settings, v.st, col, at.x - (x - width));
        }
    }
    reorder(v, &ui, rect, columns, start);
}

fn sort_arrow(p: &Painter, c: egui::Pos2, down: bool, v: &View) {
    let d = if down { 1.0 } else { -1.0 };
    let points = vec![
        c + vec2(-3.5, -1.8 * d),
        c + vec2(0.0, 1.8 * d),
        c + vec2(3.5, -1.8 * d),
    ];
    p.add(egui::Shape::line(points, Stroke::new(1.5, v.theme.accent)));
}

fn reorder(v: &mut View, ui: &Ui, rect: Rect, columns: &[(Column, f32)], start: f32) {
    let Some((col, _)) = v.pane.inner.drag_column else {
        return;
    };
    let (at, down) = ui.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down()));
    let Some(at) = at else {
        v.pane.inner.drag_column = None;
        return;
    };
    let mut target = columns.len();
    let mut line = start;
    for (i, (_, w)) in columns.iter().enumerate() {
        if at.x < line + w / 2.0 {
            target = i;
            break;
        }
        line += w;
    }
    let p = ui.painter();
    p.vline(line, rect.y_range(), Stroke::new(2.0, v.theme.accent));
    let ghost = Rect::from_center_size(
        pos2(at.x, rect.center().y),
        vec2(120.0, rect.height() - 4.0),
    );
    p.rect_filled(
        ghost,
        v.theme.rounding,
        v.theme.selected.gamma_multiply(0.9),
    );
    p.text(
        ghost.center(),
        egui::Align2::CENTER_CENTER,
        title(col, false),
        TextStyle::Body.resolve(ui.style()),
        v.theme.text,
    );
    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    if down {
        return;
    }
    v.pane.inner.drag_column = None;
    // Columns of the location itself keep their place; the order of the others is remembered.
    let before = columns.get(target..).and_then(|rest| {
        rest.iter()
            .map(|(c, _)| *c)
            .find(|c| v.settings.columns.iter().any(|(s, _)| s == c))
    });
    move_column(v.settings, col, before);
}

/// Put `col` in front of `before`, or at the end.
fn move_column(settings: &mut Settings, col: Column, before: Option<Column>) {
    if before == Some(col) {
        return;
    }
    let Some(from) = settings.columns.iter().position(|(c, _)| *c == col) else {
        return;
    };
    let item = settings.columns.remove(from);
    let to = before
        .and_then(|b| settings.columns.iter().position(|(c, _)| *c == b))
        .unwrap_or(settings.columns.len());
    settings.columns.insert(to, item);
}

fn menu(ui: &mut Ui, v: &mut View) {
    if ui.button("Size all columns to fit").clicked() {
        v.actions.push(Action::AutoSizeColumns);
        ui.close();
    }
    ui.separator();
    for col in ALL {
        let mut on = v.settings.columns.iter().any(|(c, _)| *c == col);
        if ui
            .add_enabled(
                col != Column::Name,
                egui::Checkbox::new(&mut on, title(col, false)),
            )
            .changed()
        {
            v.actions.push(Action::ToggleColumn(col));
        }
    }
}

/// Returns true when the name is cut off.
#[expect(clippy::too_many_arguments)]
pub fn row(
    v: &mut View,
    p: &Painter,
    f: &Frame,
    rect: Rect,
    e: &Entry,
    row: &Row,
    name: &str,
    st: &ItemState,
) -> bool {
    let left = rect.left().max(f.view.left());
    let right = rect.right().min(f.view.right());
    st.background(
        p,
        Rect::from_x_y_ranges(left + 3.0..=right - 3.0, rect.y_range()).shrink2(vec2(0.0, 0.5)),
        &v.theme,
    );
    let parts = grid::parts(f, rect);
    let mut cut_off = false;
    let mut x = rect.left() + if f.checks { CHECK } else { 0.0 };
    for &(col, width) in f.columns {
        let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(width, rect.height()));
        x += width;
        if cell.right() < f.view.left() || cell.left() > f.view.right() {
            continue;
        }
        if col == Column::Name {
            row.paint_icon(p, v.images, parts.icon, st.opacity());
            super::body::overlays(p, parts.icon, e);
            if !st.renaming {
                let color = st.text_color(&v.theme);
                let mark = f.mark(name, &v.theme);
                let g = row.text(
                    p,
                    0,
                    Text {
                        text: name,
                        font: f.font.clone(),
                        color,
                        width: parts.text.width(),
                        rows: 1,
                        align: Align::Min,
                        mark,
                    },
                );
                cut_off = g.elided;
                paint::text_in(p, parts.text, g, color);
            }
            continue;
        }
        let folder_size;
        let text = if col == Column::Size && e.is_dir() {
            folder_size = folder_size_text(v, p, e);
            folder_size.as_str()
        } else {
            row.cell(col, e)
        };
        if text.is_empty() {
            continue;
        }
        let align = if col == Column::Size {
            Align::Max
        } else {
            Align::Min
        };
        let color = v.theme.text_dim.gamma_multiply(st.opacity());
        let room = cell.shrink2(vec2(8.0, 0.0));
        let g = row.text(
            p,
            col as usize,
            Text {
                text,
                font: f.font.clone(),
                color,
                width: room.width(),
                rows: 1,
                align,
                mark: None,
            },
        );
        paint::text_in(p, room, g, color);
    }
    if let Some(c) = parts.check.filter(|_| st.selected || st.hovered) {
        paint::check_box(p, c, st.selected, &v.theme);
    }
    cut_off
}

fn folder_size_text(v: &mut View, p: &Painter, e: &Entry) -> String {
    // Links would count the target's content a second time; archives and the Recycle Bin have no live folders.
    let wanted = v.settings.folder_sizes && v.live && !e.is_link() && !e.is_cloud_only();
    if !wanted
        || !matches!(
            v.pane.location(),
            Location::Folder(_) | Location::Search { .. }
        )
    {
        return String::new();
    }
    let path = e.path(v.dir.as_deref().unwrap_or("".as_ref()));
    match v.st.sizes.get(&path, || paced_wake(p.ctx())) {
        Some(size) => format::size_kb(size),
        None => "…".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_move_and_toggle() {
        let mut s = Settings::default();
        let order = |s: &Settings| s.columns.iter().map(|(c, _)| *c).collect::<Vec<_>>();
        move_column(&mut s, Column::Size, Some(Column::Modified));
        assert_eq!(
            order(&s),
            [Column::Name, Column::Size, Column::Modified, Column::Type]
        );
        move_column(&mut s, Column::Name, None);
        assert_eq!(
            order(&s),
            [Column::Size, Column::Modified, Column::Type, Column::Name]
        );
        toggle(&mut s, Column::Name);
        toggle(&mut s, Column::Type);
        toggle(&mut s, Column::Created);
        assert_eq!(
            order(&s),
            [
                Column::Size,
                Column::Modified,
                Column::Name,
                Column::Created
            ]
        );
    }
}
