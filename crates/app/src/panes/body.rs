//! Draws one list: scrolling, visible items, group headers, messages.
use super::layout::{self, Layout, Metrics};
use super::paint::{self, Text, galley};
use super::rows::Source;
use super::util::pos_of;
use super::{View, details, dnd, grid, input, rename, sync};
use crate::Action;
use crate::chrome::Theme;
use crate::state::LoadState;
use eframe::egui::{
    self, Align, Color32, FontId, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, TextStyle, Ui,
    pos2, vec2,
};
use fx_core::query::{Matcher, Query};
use fx_core::text::{find_folded, search_key};
use fx_core::view::{Column, ViewMode};
use fx_core::{Entry, Location};
use std::time::{Duration, Instant};

/// Geometry and constants of the list in this frame.
pub struct Frame<'a> {
    pub layout: &'a Layout,
    pub mode: ViewMode,
    /// Item area on screen.
    pub view: Rect,
    pub origin: Pos2,
    /// Scroll position (x, y).
    pub offset: (f64, f64),
    pub columns: &'a [(Column, f32)],
    pub checks: bool,
    pub font: FontId,
    pub text_height: f32,
    /// Case-folded texts to emphasise in names.
    pub marks: &'a [String],
}

impl Frame<'_> {
    pub fn rect(&self, pos: u32) -> Option<Rect> {
        self.layout.rect(pos, self.origin, self.offset)
    }
    /// Left edge (relative to the row) and width of the Name column.
    pub fn name_column(&self) -> (f32, f32) {
        let mut x = if self.checks { grid::CHECK } else { 0.0 };
        for (col, w) in self.columns {
            if *col == Column::Name {
                return (x, *w);
            }
            x += w;
        }
        (0.0, 200.0)
    }
    pub fn mark(&self, name: &str, theme: &Theme) -> Option<(std::ops::Range<usize>, Color32)> {
        let range = self.marks.iter().find_map(|m| find_folded(name, m))?;
        Some((range, theme.accent.gamma_multiply(0.35)))
    }
}

pub struct ItemState {
    pub selected: bool,
    pub focused: bool,
    pub hovered: bool,
    /// Hidden or cut.
    pub dim: bool,
    pub renaming: bool,
    /// Selection colour of the pane with the focus.
    pub active: bool,
}

impl ItemState {
    pub fn opacity(&self) -> f32 {
        if self.dim { 0.5 } else { 1.0 }
    }
    pub fn text_color(&self, t: &Theme) -> Color32 {
        t.text.gamma_multiply(self.opacity())
    }
    pub fn background(&self, p: &Painter, rect: Rect, t: &Theme) {
        if self.selected {
            let base = if self.active {
                t.selected
            } else {
                t.selected_inactive
            };
            p.rect_filled(rect, t.rounding, base);
            if self.hovered {
                p.rect_filled(rect, t.rounding, t.hover.gamma_multiply(0.4));
            }
        } else if self.hovered {
            p.rect_filled(rect, t.rounding, t.hover);
        }
        if self.focused && self.active {
            p.rect_stroke(
                rect,
                t.rounding,
                Stroke::new(1.0, t.text_dim),
                StrokeKind::Inside,
            );
        }
    }
}

pub fn overlays(p: &Painter, icon: Rect, e: &Entry) {
    if e.is_link() {
        paint::link_overlay(p, icon);
    }
    if e.is_cloud_only() {
        paint::cloud_overlay(p, icon);
    }
}

pub fn show(v: &mut View, ui: &mut Ui, rect: Rect) {
    if let LoadState::Failed(text) = &v.pane.load {
        let text = text.clone();
        failure(v, ui, rect, &text);
        return;
    }
    if v.pane.load == LoadState::Loading && v.pane.entries.is_empty() {
        let Some(mut ghost) = v.pane.inner.ghost.take_if(|g| Instant::now() < g.until) else {
            v.pane.inner.ghost = None;
            list(v, ui, rect);
            return;
        };
        // Show the previous folder a moment longer instead of flashing an empty one.
        let mut swap = |v: &mut View| {
            std::mem::swap(&mut v.pane.entries, &mut ghost.entries);
            std::mem::swap(&mut v.pane.view, &mut ghost.view);
            std::mem::swap(&mut v.pane.folder_view, &mut ghost.folder_view);
            std::mem::swap(&mut v.dir, &mut ghost.dir);
            std::mem::swap(&mut v.archive, &mut ghost.archive);
            v.pane.inner.rows.clear();
        };
        let scroll_to = v.pane.inner.scroll_to.replace(ghost.offset);
        swap(v);
        v.live = false;
        list(v, ui, rect);
        v.live = true;
        swap(v);
        v.pane.inner.scroll_to = scroll_to;
        v.pane.inner.offset = (0.0, 0.0);
        v.pane.inner.top = None;
        ui.ctx()
            .request_repaint_after(ghost.until.saturating_duration_since(Instant::now()));
        v.pane.inner.ghost = Some(ghost);
        return;
    }
    if v.pane.inner.shown_view.as_ref() != Some(&v.pane.folder_view) {
        v.pane.inner.shown_view = Some(v.pane.folder_view.clone());
    }
    list(v, ui, rect);
}

/// Texts to highlight: the filter, or the plain words of a search.
fn marks(v: &mut View) -> Vec<String> {
    let source = match v.pane.location() {
        Location::Search { query, .. } => query.clone(),
        _ => v.pane.filter.clone(),
    };
    if source.is_empty() {
        return Vec::new();
    }
    if let Some((_, marks)) = v.pane.inner.marks.as_ref().filter(|(s, _)| *s == source) {
        return marks.clone();
    }
    let marks: Vec<String> = if matches!(v.pane.location(), Location::Search { .. }) {
        let plain = |t: fx_core::query::Term| match t.matcher {
            Matcher::Contains(s) if !t.negate => Some(s),
            _ => None,
        };
        Query::parse(&source, fx_core::format::now_filetime(), 0)
            .terms
            .into_iter()
            .filter_map(plain)
            .collect()
    } else if source.contains(['*', '?']) {
        Vec::new()
    } else {
        vec![search_key(&source)]
    };
    v.pane.inner.marks = Some((source, marks.clone()));
    marks
}

fn list(v: &mut View, ui: &mut Ui, rect: Rect) {
    let mode = v.pane.folder_view.mode;
    let columns = details::columns(v);
    let mut view = rect;
    if mode == ViewMode::Details {
        view.min.y += details::HEADER;
    }
    if !view.is_positive() {
        return;
    }
    if v.live {
        input::wheel(v, ui, view);
    }
    let checks = v.settings.show_checkboxes;
    let text_height = ui.text_style_height(&TextStyle::Body);
    let metrics = Metrics {
        size: view.size(),
        row: v.theme.row_height,
        text: text_height,
        list_width: list_width(v, ui, checks),
        details_width: columns.iter().map(|(_, w)| w).sum::<f32>()
            + if checks { grid::CHECK } else { 0.0 }
            + 8.0,
    };
    let collapsed = &v.pane.inner.collapsed;
    let layout = Layout::new(
        mode,
        v.pane.view.order.len(),
        &v.pane.view.groups,
        &|g| collapsed.contains(g),
        metrics,
    );
    let marks = marks(v);
    let mut f = Frame {
        layout: &layout,
        mode,
        view,
        origin: view.min,
        offset: v.pane.inner.offset,
        columns: &columns,
        checks,
        font: TextStyle::Body.resolve(ui.style()),
        text_height,
        marks: &marks,
    };
    if v.live && v.keys {
        input::keyboard(v, ui, &f);
    }
    let mut area = egui::ScrollArea::new([
        mode == ViewMode::Details || layout.horizontal,
        !layout.horizontal,
    ])
    .id_salt("list")
    .auto_shrink(false)
    .content_margin(egui::Margin::ZERO);
    let target = scroll_target(v, &f);
    if let Some((x, y)) = target {
        area = area.scroll_offset(vec2(x as f32, y as f32));
    }
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
    child.set_clip_rect(view.intersect(ui.clip_rect()));
    if layout.horizontal {
        child.style_mut().always_scroll_the_only_direction = true;
    }
    // Bouncing at the ends would pull back a position that lies beyond the end of the *previous* content, e.g. when going
    // back from a small folder into a long one that had been scrolled down.
    child.spacing_mut().scroll.kinetic.rubber_band = false;
    let out = area.show_viewport(&mut child, |ui, viewport| {
        ui.expand_to_include_rect(Rect::from_min_size(
            ui.max_rect().min,
            layout.content_size(),
        ));
        // The content is drawn relative to the visible area, exact to the pixel however long the list is.
        let ppp = f64::from(ui.pixels_per_point());
        let snap = |o: f32| (f64::from(o) * ppp).round() / ppp;
        f.offset = (snap(viewport.min.x), snap(viewport.min.y));
        items(v, ui, &f);
    });
    let offset = out.state.clamped_offset();
    if v.live {
        let (x, y) = (f64::from(offset.x), f64::from(offset.y));
        let before = v.pane.inner.offset;
        let main = |(x, y): (f64, f64)| if layout.horizontal { x } else { y };
        let page = if layout.horizontal {
            view.width()
        } else {
            view.height()
        };
        // Otherwise the list has become shorter, which is not the user's doing.
        let still_possible = main(before) <= (layout.total - f64::from(page)).max(0.0) + 1.0;
        if target.is_none() && still_possible && (main((x, y)) - main(before)).abs() > 0.5 {
            v.pane.inner.user_moved();
        }
        v.pane.inner.offset = (x, y);
        v.pane.inner.body = Some(view);
    }
    if mode == ViewMode::Details {
        let header = rect.with_max_y(view.top());
        details::header(v, ui, header, &columns, f.offset.0 as f32, checks);
    }
    v.pane.inner.layout = Some(layout);
    message(v, ui, view);
}

/// Column width of the List view, estimated from the longest name.
fn list_width(v: &mut View, ui: &Ui, checks: bool) -> f32 {
    if !matches!(v.pane.folder_view.mode, ViewMode::List | ViewMode::Small) {
        return 200.0;
    }
    let entries = &v.pane.entries;
    let longest = |order: &[u32]| {
        order
            .iter()
            .filter_map(|&i| entries.get(i as usize))
            .map(|e| e.name.chars().count())
            .max()
            .unwrap_or(0)
    };
    let chars = *v
        .pane
        .inner
        .list_chars
        .get_or_insert_with(|| longest(&v.pane.view.order));
    let em = ui.fonts_mut(|f| f.glyph_width(&TextStyle::Body.resolve(ui.style()), 'n'));
    let extra = if checks { 62.0 } else { 44.0 };
    (chars as f32 * em + extra).clamp(130.0, 380.0)
}

/// Where to scroll before drawing: requested position, stable view after a refresh, item to reveal.
fn scroll_target(v: &mut View, f: &Frame) -> Option<(f64, f64)> {
    let inner = &mut v.pane.inner;
    let mut target = inner.scroll_to.take();
    if !v.live {
        return target;
    }
    let (page, main) = if f.layout.horizontal {
        (f.view.width(), f.offset.0)
    } else {
        (f.view.height(), f.offset.1)
    };
    let page = f64::from(page);
    let set = |m: f64| {
        if f.layout.horizontal {
            (m, f.offset.1)
        } else {
            (f.offset.0, m)
        }
    };
    let max = (f.layout.total - page).max(0.0);
    let place = |idx: u32| pos_of(&v.pane.view, idx).and_then(|p| f.layout.place(p));
    if let Some((idx, delta)) = inner.anchor.take()
        && target.is_none()
        && let Some((m, _)) = place(idx)
        && (m - delta - main).abs() > 0.5
    {
        target = Some(set((m - delta).clamp(0.0, max)));
    }
    if let Some((m, _)) = inner.reveal.take().and_then(place) {
        let now = target.map_or(main, |t| if f.layout.horizontal { t.0 } else { t.1 });
        let line = f64::from(if f.layout.horizontal {
            f.layout.cell.x
        } else {
            f.layout.cell.y
        });
        // The first line of a group brings its header along.
        let head = if m <= f64::from(f.layout.head) && !f.layout.horizontal {
            m
        } else {
            0.0
        };
        if m - head < now {
            target = Some(set(m - head));
        } else if m + line > now + page {
            target = Some(set((m + line - page).min(m).clamp(0.0, max)));
        }
    }
    target
}

fn items(v: &mut View, ui: &mut Ui, f: &Frame) {
    let id = egui::Id::unique(("pane items", v.pane.id));
    // Not focusable: keyboard input goes to the pane whenever no other widget has the focus.
    let sense = match v.live {
        true if ui.input(|i| i.any_touches()) => Sense::CLICK,
        true => Sense::CLICK | Sense::DRAG,
        false => Sense::hover(),
    };
    let resp = ui.interact(f.view, id, sense);
    let hover = if v.live {
        input::pointer(v, ui, &resp, f)
    } else {
        None
    };
    let p = ui.painter().clone();
    let (start, page) = if f.layout.horizontal {
        (f.offset.0, f.view.width())
    } else {
        (f.offset.1, f.view.height())
    };
    let main = start..start + f64::from(page);
    let visible = f.layout.visible_items(main.clone());
    if v.live {
        let first = visible.first().map(|r| r.start).filter(|_| start > 0.0);
        v.pane.inner.top = first.and_then(|pos| {
            Some((
                *v.pane.view.order.get(pos as usize)?,
                f.layout.place(pos)?.0 - start,
            ))
        });
    }
    if f.layout.grouped {
        for block in f.layout.visible_blocks(main) {
            group_header(v, ui, f, block);
        }
    }
    let dir = v.dir.clone();
    let src = Source {
        dir: dir.as_deref(),
        archive: v.archive,
        show_ext: v.settings.show_extensions,
        px: (layout::icon_size(f.mode) * ui.pixels_per_point())
            .round()
            .max(1.0) as u32,
        thumbs: layout::icon_size(f.mode) >= 32.0,
    };
    let window_active = ui.input(|i| i.focused);
    let entries = v.pane.entries.clone();
    let wanted_click = accessible_click(ui);
    let count = visible.iter().map(|r| r.len()).sum();
    v.pane.inner.rows.begin_frame(&p, count, src);
    for pos in visible.into_iter().flatten() {
        let Some(&idx) = v.pane.view.order.get(pos as usize) else {
            break;
        };
        let (Some(e), Some(rect)) = (entries.get(idx as usize), f.rect(pos)) else {
            continue;
        };
        let row = v.pane.inner.rows.get(idx, e, src);
        let selected = v.live && v.pane.selection.contains(idx);
        let cut =
            v.st.cut
                .as_ref()
                .is_some_and(|c| !v.archive && c.contains(&e.path(src.dir.unwrap_or("".as_ref()))));
        let st = ItemState {
            selected,
            focused: v.live && v.pane.selection.focus == Some(idx) && !v.pane.selection.is_empty(),
            hovered: hover == Some(pos),
            dim: cut || e.is_hidden(),
            renaming: v.pane.inner.rename.as_ref().is_some_and(|r| r.idx == idx),
            active: v.active && (window_active || v.pane.inner.rename.is_some()),
        };
        let renamed = v
            .pane
            .inner
            .renaming
            .iter()
            .find(|(i, _)| *i == idx)
            .map(|(_, n)| n.clone());
        let name = renamed.as_deref().unwrap_or(&row.name);
        let cut_off = if f.mode == ViewMode::Details {
            details::row(v, &p, f, rect, e, &row, name, &st)
        } else {
            grid::paint(v, &p, f, rect, e, &row, name, &st)
        };
        let item = ui.interact(rect, id.with(idx), Sense::hover());
        item.widget_info(|| {
            egui::WidgetInfo::selected(egui::accesskit::Role::ListItem, true, selected, &*e.name)
        });
        if v.live && wanted_click.is_some_and(|w| w == item.id.accesskit_id()) {
            v.pane.inner.new_selection();
            v.pane.selection.select_only(idx);
            super::util::recount(v.pane);
        }
        if cut_off && st.hovered && !v.st.dragging() {
            item.on_hover_text(&*e.name);
        }
    }
    if v.live {
        dnd::pane_zones(v, ui, f);
        rename::show(v, ui, f);
        if let Some(r) = input::marquee_rect(v.pane, ui, f) {
            let stroke = Stroke::new(1.0, v.theme.accent);
            p.rect(
                r,
                0,
                v.theme.accent.gamma_multiply(0.18),
                stroke,
                StrokeKind::Inside,
            );
        }
    }
}

/// Node that a screen reader asked to activate in this frame.
fn accessible_click(ui: &Ui) -> Option<egui::accesskit::NodeId> {
    ui.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::AccessKitActionRequest(r)
                if r.action == egui::accesskit::Action::Click =>
            {
                Some(r.target_node)
            }
            _ => None,
        })
    })
}

fn group_header(v: &View, ui: &Ui, f: &Frame, block: usize) {
    let Some(rect) = f.layout.header_rect(block, f.origin, f.offset) else {
        return;
    };
    let Some(group) = v.pane.view.groups.get(block) else {
        return;
    };
    // The label stays readable while its columns or rows scroll by.
    let left = rect.left().max(f.view.left());
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let open = !v.pane.inner.collapsed.contains(&group.label);
    if ui.rect_contains_pointer(rect) {
        p.rect_filled(rect.shrink(2.0), v.theme.rounding, v.theme.hover);
    }
    paint::chevron(
        &p,
        pos2(left + 14.0, rect.center().y),
        open,
        v.theme.text_dim,
    );
    let text = format!(
        "{} ({})",
        group.label,
        fx_core::format::count(u64::from(group.len))
    );
    let width = (rect.right() - left - 40.0).max(20.0);
    let g = galley(
        &p,
        Text {
            text: &text,
            font: f.font.clone(),
            color: v.theme.accent,
            width,
            rows: 1,
            align: Align::Min,
            mark: None,
        },
    );
    let area = paint::text_in(
        &p,
        Rect::from_min_max(pos2(left + 26.0, rect.top()), rect.max),
        g,
        v.theme.accent,
    );
    let line = Stroke::new(1.0, v.theme.border);
    p.hline(
        area.right() + 10.0..=rect.right() - 10.0,
        rect.center().y,
        line,
    );
    let r = ui.interact(
        rect,
        egui::Id::unique(("group", v.pane.id, &group.label)),
        Sense::hover(),
    );
    r.widget_info(|| egui::WidgetInfo::selected(egui::accesskit::Role::Heading, true, open, &text));
}

/// Hint in an empty list.
fn message(v: &View, ui: &Ui, view: Rect) {
    if !v.pane.view.order.is_empty() {
        return;
    }
    let age = v.pane.inner.load.as_ref().map(|l| l.started.elapsed());
    let text = match (v.pane.location(), age) {
        (Location::Search { .. }, Some(_)) => {
            format!(
                "Searching… {} items checked",
                fx_core::format::count(v.pane.scanned)
            )
        }
        // Don't flash a message for folders that load at once.
        (_, Some(age)) => {
            const PATIENCE: Duration = Duration::from_millis(400);
            if age < PATIENCE {
                ui.ctx().request_repaint_after(PATIENCE - age);
                return;
            }
            "Loading…".to_owned()
        }
        _ if v.pane.inner.job.is_some() => return,
        _ if !v.pane.filter.is_empty() => format!("No items match “{}”.", v.pane.filter),
        (Location::Search { .. }, _) => "No items match your search.".to_owned(),
        (Location::RecycleBin, _) => "The Recycle Bin is empty.".to_owned(),
        _ if !v.pane.entries.is_empty() => "All items in this folder are hidden.".to_owned(),
        _ => "This folder is empty.".to_owned(),
    };
    let color = v.theme.text_dim;
    let text = Text {
        text: &text,
        font: TextStyle::Body.resolve(ui.style()),
        color,
        width: view.width() - 24.0,
        rows: 2,
        align: Align::Center,
        mark: None,
    };
    let p = ui.painter();
    paint::text_in(
        p,
        Rect::from_min_size(view.min + vec2(12.0, 24.0), vec2(view.width() - 24.0, 40.0)),
        galley(p, text),
        color,
    );
}

fn failure(v: &mut View, ui: &mut Ui, rect: Rect, text: &str) {
    use super::loader::FailKind;
    let kind = v.pane.inner.fail.as_ref().map(|f| f.kind);
    let title = match kind {
        Some(FailKind::NotFound) => "Folder not found",
        Some(FailKind::Denied) => "Access denied",
        Some(FailKind::Disconnected) => "Location not available",
        _ => "Can't show this location",
    };
    let area = Rect::from_center_size(
        pos2(rect.center().x, rect.top() + rect.height() * 0.35),
        vec2(rect.width().min(460.0), 160.0),
    );
    ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new(title).size(20.0).color(v.theme.text));
            ui.add_space(6.0);
            ui.label(egui::RichText::new(text).color(v.theme.text_dim));
            ui.add_space(12.0);
            if ui.button("Try again").clicked() {
                sync::start_load(ui.ctx(), v.settings, v.pane);
            }
            if kind != Some(FailKind::Denied)
                && v.pane.location().parent().is_some()
                && ui.button("Go to the nearest folder").clicked()
            {
                v.st.go_to_nearest(ui.ctx(), v.pane);
            }
            if v.pane.history.can_back() && ui.button("Back").clicked() {
                v.actions.push(Action::Back);
            }
        });
    });
}
