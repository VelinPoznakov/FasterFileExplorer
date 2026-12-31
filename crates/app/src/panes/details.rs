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
use fx_core::i18n::tr;
use fx_core::settings::Settings;
use fx_core::view::Column;
use fx_core::{Entry, Location, format};

pub const HEADER: f32 = 36.0;
/// Free space left and right of the rows, so that the rounded selection floats.
pub const INSET: f32 = 10.0;
/// Text starts this far inside its cell.
const PAD: f32 = 12.0;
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
        Column::Name => tr("Name"),
        Column::Modified => tr("Date modified"),
        Column::Type => tr("Kind"),
        Column::Size => tr("Size"),
        Column::Created => tr("Date created"),
        Column::Folder if bin => tr("Original location"),
        Column::Folder => tr("Folder"),
        Column::Deleted => tr("Date deleted"),
        Column::Attributes => tr("Attributes"),
    }
}

pub fn default_width(col: Column) -> f32 {
    match col {
        Column::Name => AUTO,
        Column::Folder => 260.0,
        Column::Type => 160.0,
        Column::Modified | Column::Created | Column::Deleted => 150.0,
        Column::Size | Column::Attributes => 90.0,
    }
}

/// Width of the Name column in new settings. As long as nobody has changed it, the column takes all the room that is left.
const AUTO: f32 = 320.0;
/// Below this the other columns give way, down to their own least width.
const GOOD_NAME: f32 = 260.0;
const MIN_NAME: f32 = 150.0;

/// The user's columns plus those that the current location needs, for a list of the given width.
pub fn columns(v: &View, width: f32) -> Vec<(Column, f32)> {
    let mut out = chosen(v);
    let auto = |&(c, w): &(Column, f32)| c == Column::Name && w == AUTO;
    if let Some(name) = out.iter().position(auto) {
        let checks = if v.settings.show_checkboxes {
            CHECK
        } else {
            0.0
        };
        let room = width - 2.0 * INSET - checks;
        // Narrow window: everything gives way a little before the list has to scroll sideways.
        let sum = |of: &dyn Fn(Column, f32) -> f32| -> f32 {
            let others = out.iter().filter(|(c, _)| *c != Column::Name);
            others.map(|&(c, w)| of(c, w)).sum()
        };
        let (least, wish) = (sum(&|c, w| w.min(least_width(c))), sum(&|_, w| w));
        let share = ((room - GOOD_NAME - least) / (wish - least).max(1.0)).clamp(0.0, 1.0);
        let mut left = room;
        for (c, w) in out.iter_mut().filter(|(c, _)| *c != Column::Name) {
            let least = w.min(least_width(*c));
            *w = (least + (*w - least) * share).floor();
            left -= *w;
        }
        out[name].1 = left.floor().max(MIN_NAME);
    }
    out
}

/// Where a column that gives way stops: a date with time still fits.
fn least_width(col: Column) -> f32 {
    match col {
        Column::Modified | Column::Created | Column::Deleted => 128.0,
        Column::Folder => 130.0,
        Column::Type => 92.0,
        Column::Name | Column::Size | Column::Attributes => 84.0,
    }
}

fn chosen(v: &View) -> Vec<(Column, f32)> {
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
        Column::Type => crate::kinds::of(e),
        Column::Size => {
            if e.is_dir() {
                String::new()
            } else {
                format::size(e.size)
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
    let extra = if col == Column::Name { 64.0 } else { 40.0 };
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
    // Air above and below.
    let rect = Rect::from_min_max(rect.min + vec2(0.0, 4.0), rect.max - vec2(0.0, 2.0));
    let mut ui = ui.new_child(egui::UiBuilder::new().id_salt("header").max_rect(rect));
    ui.set_clip_rect(clip);
    let p = ui.painter().clone();
    let bin = *v.pane.location() == Location::RecycleBin;
    let base = Id::unique(("header", v.pane.id));
    let background = ui.interact(rect, base, Sense::CLICK);
    background.context_menu(|ui| menu(ui, v));
    let mut x = rect.left() + INSET - scroll;
    if checks {
        let all =
            !v.pane.view.order.is_empty() && v.pane.selection.len() == v.pane.view.order.len();
        let r = Rect::from_min_size(pos2(x + 6.0, rect.top()), vec2(CHECK, rect.height()));
        paint::check_box(&p, r, all, false, &v.theme);
        let sense = if v.live { Sense::CLICK } else { Sense::hover() };
        let every = ui.interact(r, base.with("all"), sense);
        every.widget_info(|| {
            let role = egui::accesskit::Role::CheckBox;
            egui::WidgetInfo::selected(role, true, all, tr("Select all"))
        });
        if every.clicked() {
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
            v.theme.text_faint
        };
        let font = if sorted {
            crate::chrome::medium(12.5)
        } else {
            egui::FontId::proportional(12.5)
        };
        let room = cell.shrink2(vec2(PAD, 0.0));
        let right = col == Column::Size;
        let arrow = if sorted { 14.0 } else { 0.0 };
        let text = Text {
            text: title(col, bin),
            font,
            color,
            width: room.width() - arrow,
            rows: 1,
            align: if right { Align::Max } else { Align::Min },
            mark: None,
        };
        let area = paint::text_in(&p, room, galley(&p, text), color);
        if sorted {
            // Beside the title, towards the free side.
            let x = if right {
                area.left() - 9.0
            } else {
                area.right() + 9.0
            };
            sort_arrow(&p, pos2(x, room.center().y), sort.descending, v);
        }
    }
    // The handles lie on top of the neighbouring cells.
    let near = ui.rect_contains_pointer(rect);
    let mut x = start;
    for &(col, width) in columns {
        x += width;
        let handle = Rect::from_center_size(pos2(x, rect.center().y), vec2(9.0, rect.height()));
        if near {
            let line = Stroke::new(1.0, v.theme.track());
            p.vline(x - 0.5, rect.y_range().shrink(7.0), line);
        }
        if !v.live {
            continue;
        }
        let r = ui.interact(handle, base.with((col, "size")), Sense::CLICK | Sense::DRAG);
        if r.hovered() || r.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeColumn);
        }
        if r.drag_started() || r.double_clicked() {
            // From now on the widths are the user's: all as they are on the screen, or the others would move.
            for &(c, w) in columns {
                let w = if w == AUTO { w - 1.0 } else { w };
                set_width(v.settings, v.st, c, w);
            }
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
    p.add(egui::Shape::line(
        points,
        Stroke::new(1.5, v.theme.accent_text),
    ));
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
    p.vline(line, rect.y_range(), Stroke::new(2.0, v.theme.accent_text));
    let ghost = Rect::from_center_size(
        pos2(at.x, rect.center().y),
        vec2(120.0, rect.height() - 4.0),
    );
    p.rect_filled(ghost, v.theme.rounding, v.theme.raised);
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
    use crate::chrome::{Mark, MenuItem};
    let t = v.theme;
    if MenuItem::new(None, tr("Size all columns to fit"))
        .show(ui, &t)
        .clicked()
    {
        v.actions.push(Action::AutoSizeColumns);
    }
    crate::chrome::menu_separator(ui, &t);
    for col in ALL {
        let on = v.settings.columns.iter().any(|(c, _)| *c == col);
        if MenuItem::new(None, title(col, false))
            .mark(Mark::Check(on))
            .enabled(col != Column::Name)
            .show(ui, &t)
            .clicked()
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
        Rect::from_x_y_ranges(left + INSET..=right - INSET, rect.y_range()).shrink2(vec2(0.0, 0.5)),
        v.theme.rounding,
        &v.theme,
    );
    let parts = grid::parts(f, rect);
    let mut cut_off = false;
    let mut x = rect.left() + INSET + if f.checks { CHECK } else { 0.0 };
    for &(col, width) in f.columns {
        let cell = Rect::from_min_size(pos2(x, rect.top()), vec2(width, rect.height()));
        x += width;
        if cell.right() < f.view.left() || cell.left() > f.view.right() {
            continue;
        }
        if col == Column::Name {
            row.paint_icon(p, v.images, parts.icon, st.opacity(), st.strong(), &v.theme);
            paint::badges(p, v.images, parts.icon, e, &v.theme);
            if !st.renaming {
                let color = st.ink(&v.theme, v.theme.text);
                let mark = f.mark(name, &v.theme);
                let dots = paint::fitting(row.tags, parts.text.width());
                let (g, some_missing) = row.name(
                    p,
                    Text {
                        text: name,
                        font: f.name_font(st.strong()),
                        color,
                        width: parts.text.width() - paint::dots_width(dots),
                        rows: 1,
                        align: Align::Min,
                        mark,
                    },
                );
                cut_off = some_missing;
                let area = paint::text_in(p, parts.text, g, color);
                if dots > 0 {
                    paint::dots(p, row.tags, dots, area.right_center(), st, &v.theme);
                }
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
        let color = st.ink(&v.theme, v.theme.text_dim);
        let room = cell.shrink2(vec2(PAD, 0.0));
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
        paint::check_box(p, c, st.selected, st.strong(), &v.theme);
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
        Some(size) => format::size(size),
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
