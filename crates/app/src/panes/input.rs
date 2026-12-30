//! Mouse and keyboard on the item area: selection, marquee, starting drags, opening, type-ahead.
use super::body::Frame;
use super::layout::{Hit, Step};
use super::util::{pos_of, recount, starts_with};
use super::{View, grid, rename};
use crate::Action;
use crate::state::Pane;
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, Rect, Ui, pos2, vec2};
use fx_core::selection::Selection;
use fx_core::view::ViewMode;
use fx_core::{Entry, Location};

/// Movement in points that turns a press into a drag.
const DRAG_DISTANCE: f32 = 5.0;
/// Typed letters within this time (seconds) form one prefix.
const TYPE_TIMEOUT: f64 = 1.0;

/// The primary button went down on the list.
pub struct Press {
    at: Pos2,
    content: (f64, f64),
    idx: Option<u32>,
    /// On the icon or name, i.e. a drag moves the item instead of starting a marquee.
    grab: bool,
    /// On the name of the only selected item: a slow second click renames.
    rename: bool,
    was_selected: bool,
    dragging: bool,
    /// Selection before the press changed it: what a marquee adds to.
    before: Selection,
}

impl Press {
    /// The listing changed: follow the item. `None` if it is gone.
    pub fn remap(mut self, map: &dyn Fn(u32) -> Option<u32>) -> Option<Self> {
        if let Some(idx) = self.idx {
            self.idx = Some(map(idx)?);
        }
        self.before.remap(map);
        Some(self)
    }
}

pub struct Marquee {
    origin: (f64, f64),
    pub base: Selection,
    toggle: bool,
}

#[derive(Default)]
pub struct TypeAhead {
    text: String,
    at: f64,
}

/// What is under a point.
struct Probe {
    hit: Hit,
    idx: Option<u32>,
    check: bool,
    icon: bool,
    label: bool,
}

fn probe(v: &View, ui: &Ui, f: &Frame, at: Pos2) -> Probe {
    let (main, cross) = f.layout.to_content(at, f.origin, f.offset);
    let mut out = Probe {
        hit: f.layout.hit(main, cross),
        idx: None,
        check: false,
        icon: false,
        label: false,
    };
    let Hit::Item(pos) = out.hit else { return out };
    let Some((idx, rect)) = v
        .pane
        .view
        .order
        .get(pos as usize)
        .copied()
        .zip(f.rect(pos))
    else {
        out.hit = Hit::Empty;
        return out;
    };
    let parts = grid::parts(f, rect);
    out.check = parts.check.is_some_and(|c| c.contains(at));
    out.icon = parts.icon.expand(3.0).contains(at);
    let name = v.pane.entries.get(idx as usize).map_or("", |e| {
        super::rows::display_name(e, v.settings.show_extensions)
    });
    let g =
        ui.painter()
            .layout_no_wrap(name.to_owned(), f.font.clone(), egui::Color32::PLACEHOLDER);
    out.label = grid::label_area(f.mode, parts.text, g.size().x).contains(at);
    // The gaps between big icons belong to the background.
    if super::layout::is_icon_grid(f.mode) && !rect.shrink(4.0).contains(at) {
        out.hit = Hit::Empty;
        return out;
    }
    out.idx = Some(idx);
    out
}

/// Returns the view position under the pointer, for hover effects.
pub fn pointer(v: &mut View, ui: &Ui, resp: &egui::Response, f: &Frame) -> Option<u32> {
    let (at, pressed, down, released, mods, time) = ui.input(|i| {
        let p = &i.pointer;
        let b = PointerButton::Primary;
        (
            p.interact_pos(),
            p.button_pressed(b),
            p.button_down(b),
            p.button_released(b),
            i.modifiers,
            i.time,
        )
    });
    // Fingers scroll instead of dragging; tapping works like clicking.
    let touch = ui.input(|i| i.any_touches());
    if let Some(at) = at {
        if pressed && (resp.is_pointer_button_down_on() || resp.clicked()) {
            press(v, ui, f, at, mods);
        }
        if down && !touch {
            drag(v, ui, f, at, mods);
        }
        if released && let Some(p) = v.pane.inner.press.take_if(|p| !p.dragging) {
            click(v, ui, &p, mods, resp.double_clicked(), time);
        }
        if resp.secondary_clicked() {
            context_menu(v, ui, f, at, mods.shift);
        }
        if resp.middle_clicked() {
            middle_click(v, ui, f, at);
        }
    }
    if !down {
        v.pane.inner.press = None;
        v.pane.inner.marquee = None;
    }
    slow_click_rename(v, ui, time);
    let hover = ui
        .input(|i| i.pointer.hover_pos())
        .filter(|_| resp.contains_pointer() && v.pane.inner.marquee.is_none())?;
    match probe(v, ui, f, hover) {
        Probe {
            hit: Hit::Item(pos),
            label,
            icon,
            ..
        } => {
            if v.settings.single_click_open && (label || icon) && !v.st.dragging() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            Some(pos)
        }
        _ => None,
    }
}

fn press(v: &mut View, ui: &Ui, f: &Frame, at: Pos2, mods: Modifiers) {
    let probe = probe(v, ui, f, at);
    let content = f.layout.to_content(at, f.origin, f.offset);
    let inner = &mut v.pane.inner;
    inner.new_selection();
    inner.marquee = None;
    let mut p = Press {
        at,
        content,
        idx: probe.idx,
        grab: probe.icon || probe.label,
        rename: false,
        was_selected: false,
        dragging: false,
        before: v.pane.selection.clone(),
    };
    let sel = &mut v.pane.selection;
    match (probe.hit, probe.idx) {
        (Hit::Item(_), Some(idx)) => {
            p.was_selected = sel.contains(idx);
            if probe.check {
                sel.toggle(idx);
                // Fully handled; neither a click nor a drag follows.
                recount(v.pane);
                return;
            }
            p.rename = p.was_selected && sel.len() == 1 && probe.label && v.active;
            if mods.shift {
                sel.select_range(&v.pane.view.order, idx, mods.command);
            } else if mods.command {
                if !p.was_selected {
                    sel.toggle(idx);
                }
            } else if !p.was_selected {
                sel.select_only(idx);
            }
        }
        (Hit::Header(block), _) => {
            header_click(v, f, block, at, mods);
            return;
        }
        _ => {
            if !mods.command && !mods.shift {
                sel.clear();
            }
        }
    }
    recount(v.pane);
    v.pane.inner.press = Some(p);
}

/// The chevron folds the group; the rest of the header selects its items.
fn header_click(v: &mut View, f: &Frame, block: usize, at: Pos2, mods: Modifiers) {
    let Some(rect) = f.layout.header_rect(block, f.origin, f.offset) else {
        return;
    };
    let Some(group) = v.pane.view.groups.get(block) else {
        return;
    };
    if at.x < rect.left().max(f.origin.x) + 26.0 {
        toggle_group(v.pane, block);
        return;
    }
    let items = v
        .pane
        .view
        .order
        .get(group.start as usize..(group.start + group.len) as usize)
        .unwrap_or_default();
    if !mods.command {
        v.pane.selection.clear();
    }
    for &i in items {
        v.pane.selection.insert(i);
    }
    v.pane.selection.focus = items.first().copied();
    v.pane.selection.anchor = items.first().copied();
    recount(v.pane);
}

pub fn toggle_group(pane: &mut Pane, block: usize) {
    let Some(group) = pane.view.groups.get(block) else {
        return;
    };
    if !pane.inner.collapsed.remove(&group.label) {
        pane.inner.collapsed.insert(group.label.clone());
    }
}

fn drag(v: &mut View, ui: &Ui, f: &Frame, at: Pos2, mods: Modifiers) {
    if let Some(p) = v
        .pane
        .inner
        .press
        .as_mut()
        .filter(|p| !p.dragging && p.at.distance(at) > DRAG_DISTANCE)
    {
        p.dragging = true;
        let (idx, grab, origin) = (p.idx, p.grab || p.was_selected, p.content);
        let before = std::mem::take(&mut p.before);
        if let Some(idx) = idx.filter(|_| grab) {
            if !v.pane.selection.contains(idx) {
                v.pane.selection.toggle(idx);
                recount(v.pane);
            }
            // Items of an archive or the Recycle Bin are not ordinary files that could be moved around.
            if matches!(
                v.pane.location(),
                Location::Folder(_) | Location::Search { .. }
            ) {
                v.st.dnd.start(ui.ctx(), v.pane.selected_paths());
            }
        } else {
            let keep = mods.command || mods.shift;
            let base = if keep { before } else { Selection::new() };
            v.pane.inner.marquee = Some(Marquee {
                origin,
                base,
                toggle: mods.command,
            });
        }
    }
    if let Some(m) = v.pane.inner.marquee.take() {
        let (a, b) = (m.origin, f.layout.to_content(at, f.origin, f.offset));
        let main = a.0.min(b.0)..a.0.max(b.0).max(a.0.min(b.0) + 0.1);
        let cross = a.1.min(b.1)..a.1.max(b.1).max(a.1.min(b.1) + 0.1);
        let margin = if super::layout::is_icon_grid(f.mode) {
            8.0
        } else {
            0.0
        };
        let hits: Vec<u32> = f
            .layout
            .in_rect(main, cross, margin)
            .into_iter()
            .filter_map(|pos| v.pane.view.order.get(pos as usize).copied())
            .collect();
        v.pane.selection.set_marquee(&m.base, &hits, m.toggle);
        recount(v.pane);
        v.pane.inner.marquee = Some(m);
        auto_scroll(v.pane, ui, f, at, 0.0);
    }
}

/// Rectangle being dragged open, on screen.
pub fn marquee_rect(pane: &Pane, ui: &Ui, f: &Frame) -> Option<Rect> {
    let m = pane.inner.marquee.as_ref()?;
    let from = f
        .layout
        .to_screen(m.origin.0, m.origin.1, f.origin, f.offset);
    let to = ui.input(|i| i.pointer.interact_pos())?;
    // Keep the numbers small: the origin can be a million points away after auto-scrolling.
    let view = f.view.expand(10.0);
    let clamp = |p: Pos2| {
        pos2(
            p.x.clamp(view.left(), view.right()),
            p.y.clamp(view.top(), view.bottom()),
        )
    };
    Some(Rect::from_two_pos(clamp(from), clamp(to)))
}

/// Scroll while the pointer is near (`inset` points inside) or beyond an edge, faster the further out it is.
pub fn auto_scroll(pane: &mut Pane, ui: &Ui, f: &Frame, at: Pos2, inset: f32) {
    let view = f.view.shrink(inset);
    let beyond = |p: f32, min: f32, max: f32| if p < min { p - min } else { (p - max).max(0.0) };
    let (d, extent) = if f.layout.horizontal {
        (beyond(at.x, view.left(), view.right()), f.view.width())
    } else {
        (beyond(at.y, view.top(), view.bottom()), f.view.height())
    };
    if d == 0.0 {
        return;
    }
    let dt = ui.input(|i| i.stable_dt).min(0.1);
    let delta = f64::from((d.signum() * 120.0 + d * 14.0).clamp(-6000.0, 6000.0) * dt);
    let max = (f.layout.total - f64::from(extent)).max(0.0);
    let (x, y) = f.offset;
    let to = if f.layout.horizontal {
        ((x + delta).clamp(0.0, max), y)
    } else {
        (x, (y + delta).clamp(0.0, max))
    };
    if to != f.offset {
        pane.inner.scroll_to = Some(to);
        ui.ctx().request_repaint();
    }
}

fn click(v: &mut View, ui: &Ui, p: &Press, mods: Modifiers, double: bool, time: f64) {
    let before = std::mem::replace(&mut v.pane.inner.clicked, p.idx);
    let Some(idx) = p.idx else { return };
    let double = double && before == Some(idx);
    // The item counts that was pressed, even if a refresh has moved it away from under the pointer since.
    if mods.shift {
        return;
    }
    if mods.command {
        // Deselecting waits for the release, because the press may start a Ctrl+drag of the selection.
        if p.was_selected {
            v.pane.selection.toggle(idx);
            recount(v.pane);
        }
        return;
    }
    if p.was_selected && (v.pane.selection.len() > 1 || !v.pane.selection.contains(idx)) {
        v.pane.selection.select_only(idx);
        recount(v.pane);
    }
    if double || (v.settings.single_click_open && p.grab) {
        v.actions.push(Action::OpenSelection);
    } else if p.rename && !v.settings.single_click_open && rename::allowed(v.pane) {
        let wait = ui.ctx().options(|o| o.input_options.max_double_click_delay) + 0.1;
        v.pane.inner.rename_wait = Some((idx, time + wait));
    }
}

/// The second click on a name renames, unless it turns out to be a double click.
fn slow_click_rename(v: &mut View, ui: &Ui, time: f64) {
    let Some((idx, at)) = v.pane.inner.rename_wait else {
        return;
    };
    if !v.active || v.pane.selection.len() != 1 || !v.pane.selection.contains(idx) {
        v.pane.inner.rename_wait = None;
    } else if time >= at {
        v.pane.inner.rename_wait = None;
        v.pane.inner.user_moved();
        rename::begin(v.pane, idx);
    } else {
        ui.ctx().request_repaint_after_secs((at - time) as f32);
    }
}

fn context_menu(v: &mut View, ui: &Ui, f: &Frame, at: Pos2, extended: bool) {
    let probe = probe(v, ui, f, at);
    match probe.idx {
        Some(idx) if v.pane.selection.contains(idx) => v.pane.selection.focus = Some(idx),
        Some(idx) => {
            v.pane.inner.new_selection();
            v.pane.selection.select_only(idx);
        }
        None => {
            v.pane.inner.new_selection();
            v.pane.selection.clear();
        }
    }
    recount(v.pane);
    v.pane.inner.rename_wait = None;
    let background = probe.idx.is_none();
    v.actions.push(if extended {
        Action::NativeMenu {
            pos: at,
            background,
            extended: true,
        }
    } else {
        Action::ContextMenu {
            pos: at,
            background,
        }
    });
}

fn middle_click(v: &mut View, ui: &Ui, f: &Frame, at: Pos2) {
    let Some(idx) = probe(v, ui, f, at).idx else {
        return;
    };
    if let Some(loc) = v
        .pane
        .entries
        .get(idx as usize)
        .and_then(|e| folder_location(v.pane, e))
    {
        v.actions.push(Action::NavigateNewTab(loc, false));
    }
}

/// Where opening this entry leads, if it is a folder.
pub fn folder_location(pane: &Pane, e: &Entry) -> Option<Location> {
    if !e.is_dir() {
        return None;
    }
    match pane.location() {
        Location::Archive { zip, inner } => Some(Location::Archive {
            zip: zip.clone(),
            inner: join_inner(inner, &e.name),
        }),
        Location::RecycleBin => None,
        loc => Some(Location::Folder(
            e.path(loc.folder().unwrap_or(std::path::Path::new(""))),
        )),
    }
}

pub fn join_inner(inner: &str, name: &str) -> String {
    if inner.is_empty() {
        name.to_owned()
    } else {
        format!("{inner}/{name}")
    }
}

/// Ctrl + wheel walks through the view modes, from the smallest to the largest.
pub fn wheel(v: &mut View, ui: &Ui, area: Rect) {
    const MODES: [ViewMode; 8] = [
        ViewMode::Content,
        ViewMode::Tiles,
        ViewMode::Details,
        ViewMode::List,
        ViewMode::Small,
        ViewMode::Medium,
        ViewMode::Large,
        ViewMode::ExtraLarge,
    ];
    if !ui.rect_contains_pointer(area) {
        return;
    }
    let notches: f32 = ui.input(|i| {
        let wheel = |e: &Event| match e {
            Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } if modifiers.command => Some(match unit {
                egui::MouseWheelUnit::Point => delta.y / 50.0,
                egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => delta.y,
            }),
            _ => None,
        };
        i.events.iter().filter_map(wheel).sum()
    });
    if notches == 0.0 {
        return;
    }
    v.pane.inner.wheel += notches;
    let steps = v.pane.inner.wheel.trunc();
    v.pane.inner.wheel -= steps;
    let at = MODES
        .iter()
        .position(|m| *m == v.pane.folder_view.mode)
        .unwrap_or(2) as i32;
    let to = (at + steps as i32).clamp(0, MODES.len() as i32 - 1);
    if to != at {
        // The wheel works on the pane under the pointer, which need not be the active one.
        v.pane.folder_view.mode = MODES[to as usize];
        super::exec::remember_view(v.settings, v.pane);
        v.pane.inner.reveal = v.pane.selection.focus;
    }
}

pub fn keyboard(v: &mut View, ui: &Ui, f: &Frame) {
    let (events, time) = ui.input(|i| (i.events.clone(), i.time));
    let page = if f.layout.horizontal {
        f.view.width()
    } else {
        f.view.height()
    };
    for event in events {
        match event {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if !modifiers.alt || erases(key, modifiers) => {
                key_down(v, f, key, modifiers, page, time)
            }
            Event::Text(text) => type_ahead(v, &text, time),
            _ => {}
        }
    }
}

/// The key that is called "Delete" on a Mac: with Command it moves to the Trash, with Option as well it deletes at once.
fn erases(key: Key, mods: Modifiers) -> bool {
    cfg!(target_os = "macos") && key == Key::Backspace && mods.command && !mods.shift
}

fn key_down(v: &mut View, f: &Frame, key: Key, mods: Modifiers, page: f32, time: f64) {
    let step = match key {
        Key::ArrowUp => Step::Up,
        Key::ArrowDown => Step::Down,
        Key::ArrowLeft => Step::Left,
        Key::ArrowRight => Step::Right,
        Key::PageUp => Step::PageUp,
        Key::PageDown => Step::PageDown,
        Key::Home => Step::Home,
        Key::End => Step::End,
        _ => {
            command_key(v, f, key, mods, time);
            return;
        }
    };
    let focus = v.pane.selection.focus.and_then(|i| pos_of(&v.pane.view, i));
    let target = match focus {
        Some(pos) => f.layout.step(pos, step, page),
        None if step == Step::End => f.layout.last(),
        None => f.layout.first(),
    };
    let Some(&idx) = target.and_then(|p| v.pane.view.order.get(p as usize)) else {
        return;
    };
    go_to(v.pane, idx, mods);
}

/// Move the focus; Shift extends the selection, Ctrl leaves it alone.
fn go_to(pane: &mut Pane, idx: u32, mods: Modifiers) {
    let sel = &mut pane.selection;
    if mods.shift {
        sel.select_range(&pane.view.order, idx, mods.command);
        sel.focus = Some(idx);
    } else if mods.command {
        sel.focus = Some(idx);
    } else {
        sel.select_only(idx);
    }
    pane.inner.reveal = Some(idx);
    pane.inner.new_selection();
    recount(pane);
}

fn command_key(v: &mut View, f: &Frame, key: Key, mods: Modifiers, time: f64) {
    let plain = !mods.any();
    match key {
        Key::Enter if mods.command => v.actions.push(Action::OpenSelectionNewTab),
        Key::Enter => v.actions.push(Action::OpenSelection),
        Key::Backspace if plain => v.actions.push(Action::Back),
        Key::Backspace if erases(key, mods) => v.actions.push(if mods.alt {
            Action::DeletePermanently
        } else {
            Action::Delete
        }),
        Key::Escape if plain && !v.pane.filter.is_empty() => {
            v.actions.push(Action::SetFilter(String::new()))
        }
        Key::F2 if plain => v.actions.push(Action::Rename),
        Key::Delete if mods.shift => v.actions.push(Action::DeletePermanently),
        Key::Delete if plain || mods.command => v.actions.push(Action::Delete),
        Key::Menu => keyboard_menu(v, f, false),
        Key::F10 if mods.shift => keyboard_menu(v, f, true),
        Key::Space if !typing(&v.pane.inner.typed, time) => {
            let Some(idx) = v.pane.selection.focus else {
                return;
            };
            v.pane.inner.new_selection();
            if mods.command {
                v.pane.selection.toggle(idx);
            } else if !v.pane.selection.contains(idx) {
                v.pane.selection.select_only(idx);
            }
            recount(v.pane);
        }
        _ => {}
    }
}

/// At the selected item. `native`: the menu of Windows itself.
fn keyboard_menu(v: &mut View, f: &Frame, native: bool) {
    let background = v.pane.selection.is_empty();
    let focus = v
        .pane
        .selection
        .focus
        .or_else(|| v.pane.selection.iter().next());
    let item = focus
        .filter(|_| !background)
        .and_then(|i| pos_of(&v.pane.view, i))
        .and_then(|p| f.rect(p));
    let pos = match item.map(|r| r.intersect(f.view)).filter(Rect::is_positive) {
        Some(r) => r.min + vec2(24.0_f32.min(r.width()), r.height() * 0.7),
        None => f.view.min + vec2(24.0, 24.0),
    };
    v.actions.push(if native {
        Action::NativeMenu {
            pos,
            background,
            extended: false,
        }
    } else {
        Action::ContextMenu { pos, background }
    });
}

fn typing(t: &TypeAhead, time: f64) -> bool {
    !t.text.is_empty() && time - t.at < TYPE_TIMEOUT
}

/// Jump to the next item starting with what was typed; repeating one letter walks through its items.
fn type_ahead(v: &mut View, text: &str, time: f64) {
    let typed = &mut v.pane.inner.typed;
    if !typing(typed, time) {
        typed.text.clear();
        if text.trim().is_empty() {
            return;
        }
    }
    typed.text.push_str(&fx_core::text::search_key(text));
    typed.at = time;
    let mut letters = typed.text.chars();
    let first = letters.next();
    let repeated = letters.all(|c| Some(c) == first);
    let word = typed.text.clone();
    let from = v.pane.selection.focus.and_then(|i| pos_of(&v.pane.view, i));
    let single: String = first.into_iter().collect();
    // A longer word may still fit the item we are on; a single (or repeated) letter always moves on.
    let found = if repeated {
        let whole = if word.chars().count() > 1 {
            search_from(v.pane, &word, from, 0)
        } else {
            None
        };
        whole.or_else(|| search_from(v.pane, &single, from, 1))
    } else {
        search_from(v.pane, &word, from, 0)
    };
    if let Some(idx) = found {
        go_to(v.pane, idx, Modifiers::NONE);
    }
}

fn search_from(pane: &Pane, prefix: &str, from: Option<u32>, skip: usize) -> Option<u32> {
    let order = &pane.view.order;
    let start = from.map_or(0, |p| p as usize + skip);
    let matches = |&&i: &&u32| {
        pane.entries
            .get(i as usize)
            .is_some_and(|e| starts_with(&e.name, prefix))
    };
    let (before, after) = order.split_at(start.min(order.len()));
    after
        .iter()
        .find(matches)
        .or_else(|| before.iter().find(matches))
        .copied()
}
