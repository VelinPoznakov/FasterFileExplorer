//! Draws one list: scrolling, visible items, group headers, messages.
use super::layout::{self, Layout, Metrics};
use super::paint::{self, Text, galley};
use super::rows::Source;
use super::util::pos_of;
use super::{View, columns, details, dnd, grid, input, rename, sync};
use crate::Action;
use crate::chrome::{self, Icon, Theme};
use crate::state::LoadState;
use eframe::egui::{
    self, Align, Color32, FontId, Painter, Pos2, Rect, Sense, Stroke, StrokeKind, TextStyle, Ui,
    pos2, vec2,
};
use fx_core::Location;
use fx_core::i18n::{tr, trf};
use fx_core::query::{Matcher, Query};
use fx_core::text::{find_folded, search_key};
use fx_core::view::{Column, ViewMode};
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
    /// Edge of the icons.
    pub icon: f32,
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
        let mut x = details::INSET + if self.checks { grid::CHECK } else { 0.0 };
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
        Some((range, theme.accent_text.gamma_multiply(0.35)))
    }
    pub fn name_font(&self, strong: bool) -> FontId {
        if strong {
            chrome::medium(self.font.size)
        } else {
            self.font.clone()
        }
    }
}

pub struct ItemState {
    pub selected: bool,
    /// 0..=1 while the background fades in or out.
    pub select_fade: f32,
    pub hover_fade: f32,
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
    /// Painted on the strong selection colour.
    pub fn strong(&self) -> bool {
        self.selected && self.active
    }
    /// Colour of a text that would be `normal` on the plain background.
    pub fn ink(&self, t: &Theme, normal: Color32) -> Color32 {
        let color = match (self.selected, self.active) {
            (true, true) => t.on_accent,
            (true, false) => t.text,
            _ => normal,
        };
        color.gamma_multiply(self.opacity())
    }
    pub fn background(&self, p: &Painter, rect: Rect, radius: u8, t: &Theme) {
        if self.hover_fade > 0.0 {
            p.rect_filled(rect, radius, t.hover.gamma_multiply(self.hover_fade));
        }
        if self.select_fade > 0.0 {
            let fill = if self.active {
                t.selected
            } else {
                t.selected_inactive
            };
            p.rect_filled(rect, radius, fill.gamma_multiply(self.select_fade));
        }
        if self.focused && self.active {
            // On the selection a ring in its own colour would be invisible.
            let color = if self.selected {
                t.on_accent.gamma_multiply(0.45)
            } else {
                t.accent_text
            };
            p.rect_stroke(rect, radius, Stroke::new(1.0, color), StrokeKind::Inside);
        }
    }
}

/// Fades the hover and the selection of single items; everything else changes at once.
#[derive(Clone, Copy, Default)]
struct Fade {
    now: Option<u32>,
    before: Option<u32>,
    since: f64,
}

impl Fade {
    /// `on`: the item to be shown fully. Returns how far the change is, 0..=1.
    fn turn(&mut self, ui: &Ui, on: Option<u32>) -> f32 {
        let time = f64::from(ui.style().animation_time);
        let now = ui.input(|i| i.time);
        if self.now != on {
            *self = Self {
                now: on,
                before: self.now,
                since: now,
            };
        }
        if time <= 0.0 || now - self.since >= time {
            self.before = None;
            return 1.0;
        }
        ui.ctx().request_repaint();
        let left = 1.0 - ((now - self.since) / time) as f32;
        1.0 - left * left
    }
    fn of(&self, item: u32, on: bool, done: f32) -> f32 {
        match item {
            _ if on && self.now == Some(item) => done,
            _ if on => 1.0,
            _ if self.before == Some(item) => 1.0 - done,
            _ => 0.0,
        }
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
    let columns = details::columns(v, rect.width());
    let mut view = rect;
    if mode == ViewMode::Details {
        view.min.y += details::HEADER;
    } else {
        view.min.y += 6.0;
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
        list_columns: columns::of(v, ui, view.size(), checks),
        details_width: columns.iter().map(|(_, w)| w).sum::<f32>()
            + if checks { grid::CHECK } else { 0.0 }
            + 2.0 * details::INSET,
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
        icon: layout::icon_size(mode, v.theme.row_height),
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

/// Room for an item of the Small view, estimated from the longest name.
fn list_width(v: &mut View, ui: &Ui, checks: bool) -> f32 {
    if v.pane.folder_view.mode != ViewMode::Small {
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
    let dots = paint::dots_room(v.pane);
    let extra = if checks { 84.0 } else { 64.0 } + dots;
    (chars as f32 * em + extra).clamp(150.0, 400.0)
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
    let span = |idx: u32| pos_of(&v.pane.view, idx).and_then(|p| f.layout.line_span(p));
    if let Some(line) = inner.reveal.take().and_then(span) {
        let (m, line) = (line.start, line.end - line.start);
        let now = target.map_or(main, |t| if f.layout.horizontal { t.0 } else { t.1 });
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
    let specials = v.images.specials.clone();
    let tags = v.pane.inner.tags.clone();
    let src = Source {
        dir: dir.as_deref(),
        archive: v.archive,
        show_ext: v.settings.show_extensions,
        px: (f.icon * ui.pixels_per_point()).round().max(1.0) as u32,
        thumbs: f.icon >= 32.0,
        specials: &specials,
        tags: &tags,
    };
    let window_active = ui.input(|i| i.focused);
    let entries = v.pane.entries.clone();
    let wanted_click = accessible_click(ui);
    let count = visible.iter().map(|r| r.len()).sum();
    v.pane.inner.rows.begin_frame(&p, count, src);
    let hovered = hover.and_then(|pos| v.pane.view.order.get(pos as usize).copied());
    let single = v.pane.selection.focus;
    let single = single.filter(|_| v.live && v.pane.selection.len() == 1);
    let count_selected = v.pane.selection.len();
    let fades = id.with("fades");
    let (mut hovering, mut selecting): (Fade, Fade) =
        ui.data(|d| d.get_temp(fades)).unwrap_or_default();
    let hover_done = hovering.turn(ui, hovered);
    let select_done = selecting.turn(ui, single);
    ui.data_mut(|d| d.insert_temp(fades, (hovering, selecting)));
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
            select_fade: selecting.of(idx, selected, select_done),
            hover_fade: hovering.of(idx, hovered == Some(idx), hover_done),
            // A single selected item needs no ring to be found.
            focused: v.live
                && v.pane.selection.focus == Some(idx)
                && (count_selected > 1
                    || !selected && (count_selected > 0 || v.pane.inner.handed_on)),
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
            let role = egui::accesskit::Role::ListItem;
            if row.tags.is_empty() {
                return egui::WidgetInfo::selected(role, true, selected, &*e.name);
            }
            let names = row.tags.iter().map(|t| tags.name(t));
            let all: Vec<String> = std::iter::once(e.name.to_string()).chain(names).collect();
            egui::WidgetInfo::selected(role, true, selected, all.join(", "))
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
            let stroke = Stroke::new(1.0, v.theme.accent_text);
            p.rect(
                r,
                4,
                v.theme.accent_text.gamma_multiply(0.18),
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
        let area = rect.shrink2(vec2(details::INSET, 2.0));
        p.rect_filled(area, v.theme.rounding, v.theme.hover);
    }
    paint::chevron(
        &p,
        pos2(left + details::INSET + 12.0, rect.center().y),
        open,
        v.theme.text_dim,
    );
    let text = format!(
        "{} ({})",
        group.label,
        fx_core::format::count(u64::from(group.len))
    );
    let width = (rect.right() - left - 60.0).max(20.0);
    let g = galley(
        &p,
        Text {
            text: &text,
            font: f.name_font(true),
            color: v.theme.text,
            width,
            rows: 1,
            align: Align::Min,
            mark: None,
        },
    );
    let area = paint::text_in(
        &p,
        Rect::from_min_max(pos2(left + details::INSET + 26.0, rect.top()), rect.max),
        g,
        v.theme.text,
    );
    let line = Stroke::new(1.0, v.theme.line);
    p.hline(
        area.right() + 10.0..=rect.right() - details::INSET - 10.0,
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

/// Hint in an empty list, with the next useful step.
fn message(v: &mut View, ui: &mut Ui, view: Rect) {
    if !v.pane.view.order.is_empty() {
        return;
    }
    let age = v.pane.inner.load.as_ref().map(|l| l.started.elapsed());
    let folder = matches!(v.pane.location(), Location::Folder(_));
    let (icon, text, button) = match (v.pane.location(), age) {
        (Location::Search { .. }, Some(_)) => {
            let checked = fx_core::format::count(v.pane.scanned);
            let text = trf("Searching… {n} items checked", &[("n", &checked)]);
            (Icon::Search, text, None)
        }
        // Don't flash a message for folders that load at once.
        (_, Some(age)) => {
            const PATIENCE: Duration = Duration::from_millis(400);
            if age < PATIENCE {
                ui.ctx().request_repaint_after(PATIENCE - age);
                return;
            }
            (Icon::Clock, tr("Loading…").to_owned(), None)
        }
        _ if v.pane.inner.job.is_some() => return,
        _ if !v.pane.filter.is_empty() => (
            Icon::Search,
            trf("No items match “{filter}”.", &[("filter", &v.pane.filter)]),
            Some((tr("Show all items"), Action::SetFilter(String::new()))),
        ),
        (Location::Search { .. }, _) => (
            Icon::Search,
            tr("No items match your search.").to_owned(),
            Some((tr("Change the search"), Action::FocusSearch)),
        ),
        (Location::RecycleBin, _) => (
            Icon::Delete,
            tr("The Recycle Bin is empty.").to_owned(),
            Some((tr("Go to Home"), Action::Navigate(Location::Home))),
        ),
        _ if !v.pane.entries.is_empty() => (
            Icon::Hidden,
            tr("All items in this folder are hidden.").to_owned(),
            Some((tr("Show hidden items"), Action::ToggleShowHidden)),
        ),
        _ => (
            Icon::Folder,
            tr("This folder is empty.").to_owned(),
            folder.then_some((tr("New folder"), Action::NewFolder)),
        ),
    };
    ui.scope_builder(notice_area(view, "message"), |ui| {
        ui.vertical_centered(|ui| {
            notice(v, ui, icon, None, &text);
            if let Some((label, action)) = button.filter(|_| v.live)
                && chrome::plain_button(ui, label)
            {
                v.actions.push(action);
            }
        });
    });
}

fn notice_area(view: Rect, salt: &str) -> egui::UiBuilder {
    let width = (view.width() - 24.0).clamp(10.0, 460.0);
    let height = 240.0_f32.min(view.height());
    let top = view.top() + ((view.height() - height) * 0.38).max(8.0);
    let min = pos2(view.center().x - width / 2.0, top);
    let area = Rect::from_min_size(min, vec2(width, height));
    egui::UiBuilder::new().id_salt(salt).max_rect(area)
}

/// Large faint icon and one sentence.
fn notice(v: &View, ui: &mut Ui, icon: Icon, title: Option<&str>, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), Sense::hover());
    let faint = v.theme.text_faint.gamma_multiply(0.7);
    chrome::paint_glyph(ui.painter(), rect.center(), icon, 48.0, faint);
    ui.add_space(4.0);
    if let Some(title) = title {
        ui.label(egui::RichText::new(title).heading().color(v.theme.text));
    }
    ui.label(egui::RichText::new(text).color(v.theme.text_dim));
    ui.add_space(8.0);
}

fn failure(v: &mut View, ui: &mut Ui, rect: Rect, text: &str) {
    use super::loader::FailKind;
    let kind = v.pane.inner.fail.as_ref().map(|f| f.kind);
    let (icon, title) = match kind {
        Some(FailKind::NotFound) => (Icon::Folder, tr("Folder not found")),
        Some(FailKind::Denied) => (Icon::Shield, tr("Access denied")),
        Some(FailKind::Disconnected) => (Icon::Network, tr("Location not available")),
        _ => (Icon::Warning, tr("Can't show this location")),
    };
    ui.scope_builder(notice_area(rect, "failure"), |ui| {
        ui.vertical_centered(|ui| {
            notice(v, ui, icon, Some(title), text);
            // Only on macOS, which keeps it from other programs.
            if *v.pane.location() == Location::RecycleBin
                && !cfg!(windows)
                && chrome::plain_button(ui, tr("Open in the Finder"))
            {
                v.actions.push(chrome::trash_in_finder());
            }
            if chrome::plain_button(ui, tr("Try again")) {
                sync::start_load(ui.ctx(), v.settings, v.pane);
            }
            if kind != Some(FailKind::Denied)
                && v.pane.location().parent().is_some()
                && chrome::plain_button(ui, tr("Go to the nearest folder"))
            {
                v.st.go_to_nearest(ui.ctx(), v.pane);
            }
            if v.pane.history.can_back() && chrome::plain_button(ui, tr("Back")) {
                v.actions.push(Action::Back);
            }
        });
    });
}
