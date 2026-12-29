//! Inline rename box.
use super::body::Frame;
use super::ops::{self, OpInner};
use super::util::{pos_of, recount};
use super::{Then, View, grid, layout, merge};
use crate::state::{LoadState, Pane};
use eframe::egui::text::{CCursor, CCursorRange, CharIndex};
use eframe::egui::{
    self, Align2, Id, Key, Modifiers, Rect, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2,
};
use fx_core::Location;
use fx_core::ops::OpRequest;
use fx_core::rename::{stem_range, validate_name};
use fx_core::text::same_name;

pub struct RenameBox {
    pub idx: u32,
    text: String,
    error: Option<String>,
    /// Not shown yet: takes the focus and selects the stem in its first frame.
    fresh: bool,
}

pub fn allowed(pane: &Pane) -> bool {
    pane.load != LoadState::Loading
        && match pane.location() {
            Location::Folder(dir) => !super::loader::is_server(dir),
            Location::Search { .. } => true,
            _ => false,
        }
}

pub fn begin(pane: &mut Pane, idx: u32) {
    // Right after creating a folder the listing may still be loading in a big folder.
    if matches!(
        pane.location(),
        Location::Folder(_) | Location::Search { .. }
    ) && let Some(e) = pane.entries.get(idx as usize)
    {
        pane.inner.rename = Some(RenameBox {
            idx,
            text: e.name.to_string(),
            error: None,
            fresh: true,
        });
        pane.inner.reveal = Some(idx);
        pane.inner.rename_wait = None;
    }
}

/// Explorer drops surrounding spaces and trailing dots silently.
fn clean(text: &str) -> &str {
    text.trim().trim_end_matches(['.', ' '])
}

fn check(pane: &Pane, idx: u32, text: &str) -> Option<String> {
    let name = clean(text);
    if let Err(e) = validate_name(name) {
        return Some(e.to_string());
    }
    let me = pane.entries.get(idx as usize)?;
    let taken = |(i, e): (usize, &fx_core::Entry)| {
        i != idx as usize && e.parent == me.parent && same_name(&e.name, name)
    };
    let taken = pane.entries.iter().enumerate().any(taken);
    taken.then(|| "There is already an item with this name.".to_owned())
}

enum End {
    Commit,
    Cancel,
    /// Commit and go on with the next (or previous) item.
    Next(bool),
}

pub fn show(v: &mut View, ui: &mut Ui, f: &Frame) {
    let Some(mut rb) = v.pane.inner.rename.take() else {
        return;
    };
    let Some(rect) = pos_of(&v.pane.view, rb.idx).and_then(|p| f.rect(p)) else {
        // Filtered out or in a folded group. A brand-new item may only appear in the next view.
        if v.pane.inner.job.is_some() {
            v.pane.inner.rename = Some(rb);
        }
        return;
    };
    let id = Id::unique(("rename", v.pane.id));
    if !rect.intersects(f.view) {
        if rb.fresh {
            v.pane.inner.rename = Some(rb);
        } else {
            commit(v, &rb);
        }
        return;
    }
    let text_rect = grid::parts(f, rect).text;
    let width = ui
        .painter()
        .layout_no_wrap(rb.text.clone(), f.font.clone(), v.theme.text)
        .size()
        .x
        + 22.0;
    let height = f.text_height + 6.0;
    let edit = if layout::is_icon_grid(f.mode) {
        let w = width.clamp(
            rect.width().min(f.view.width()),
            f.view
                .width()
                .min(320.0)
                .max(rect.width().min(f.view.width())),
        );
        Rect::from_min_size(
            pos2(rect.center().x - w / 2.0, text_rect.top() - 2.0),
            vec2(w, height),
        )
    } else {
        let left = text_rect.left() - 5.0;
        let w = width
            .max(120.0)
            .min((f.view.right() - left - 4.0).max(60.0));
        Rect::from_center_size(pos2(left + w / 2.0, text_rect.center().y), vec2(w, height))
    };
    if rb.fresh {
        rb.fresh = false;
        let is_dir = v
            .pane
            .entries
            .get(rb.idx as usize)
            .is_some_and(|e| e.is_dir());
        let stem = stem_range(&rb.text, is_dir);
        let index = |byte: usize| {
            CCursor::new(CharIndex::from(
                rb.text.get(..byte).unwrap_or(&rb.text).chars().count(),
            ))
        };
        let mut state = egui::text_edit::TextEditState::default();
        state
            .cursor
            .set_char_range(Some(CCursorRange::two(index(stem.start), index(stem.end))));
        state.store(ui.ctx(), id);
        ui.memory_mut(|m| m.request_focus(id));
    }
    // Tab would otherwise move the keyboard focus to some button.
    let tab = ui.input_mut(|i| {
        if i.modifiers.shift && i.consume_key(Modifiers::SHIFT, Key::Tab) {
            Some(false)
        } else {
            i.consume_key(Modifiers::NONE, Key::Tab).then_some(true)
        }
    });
    ui.painter().rect_filled(edit, 2, v.theme.bg);
    let te = TextEdit::singleline(&mut rb.text)
        .id(id)
        .font(f.font.clone())
        .text_color(v.theme.text)
        .background_color(v.theme.bg)
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(5, 0)))
        .align(Align2::LEFT_CENTER)
        .min_size(edit.size())
        .lock_focus(true);
    let resp = ui.put(edit, te);
    if resp.changed() {
        rb.error = check(v.pane, rb.idx, &rb.text);
    }
    let color = if rb.error.is_some() {
        v.theme.danger
    } else {
        v.theme.accent
    };
    ui.painter()
        .rect_stroke(edit, 2, Stroke::new(1.5, color), StrokeKind::Outside);
    if let Some(error) = &rb.error {
        problem(v, ui, edit, error);
    }
    let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    let end = match tab {
        _ if escape => Some(End::Cancel),
        Some(forward) => Some(End::Next(forward)),
        None if resp.lost_focus() || enter => Some(End::Commit),
        None => None,
    };
    let Some(end) = end else {
        v.pane.inner.rename = Some(rb);
        return;
    };
    if matches!(end, End::Cancel) {
        ui.memory_mut(|m| m.surrender_focus(id));
        return;
    }
    if rb.error.is_some() && (enter || tab.is_some()) {
        // Stay here until the name is acceptable or the user gives up.
        ui.memory_mut(|m| m.request_focus(id));
        v.pane.inner.rename = Some(rb);
        return;
    }
    ui.memory_mut(|m| m.surrender_focus(id));
    let next = match end {
        End::Next(forward) => pos_of(&v.pane.view, rb.idx).and_then(|p| {
            let p = if forward {
                p.checked_add(1)?
            } else {
                p.checked_sub(1)?
            };
            v.pane.view.order.get(p as usize).copied()
        }),
        _ => None,
    };
    commit(v, &rb);
    if let Some(idx) = next {
        v.pane.selection.select_only(idx);
        recount(v.pane);
        begin(v.pane, idx);
        ui.ctx().request_repaint();
    }
}

/// Bubble with the reason why a name can't be used.
fn problem(v: &View, ui: &Ui, edit: Rect, text: &str) {
    let p = ui.ctx().layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        Id::unique("rename problem"),
    ));
    let font = egui::TextStyle::Body.resolve(ui.style());
    let g = p.layout(text.to_owned(), font, v.theme.text, 340.0);
    let size = g.size() + vec2(16.0, 10.0);
    let below = edit.bottom() + 6.0;
    let top = if below + size.y > ui.ctx().content_rect().bottom() {
        edit.top() - 6.0 - size.y
    } else {
        below
    };
    let r = Rect::from_min_size(pos2(edit.left(), top), size);
    p.rect(
        r,
        4,
        v.theme.bg,
        Stroke::new(1.0, v.theme.danger),
        StrokeKind::Inside,
    );
    p.galley(
        Align2::CENTER_CENTER.anchor_size(r.center(), g.size()).min,
        g,
        v.theme.text,
    );
}

fn commit(v: &mut View, rb: &RenameBox) {
    let name = clean(&rb.text).to_owned();
    let Some(e) = v.pane.entries.get(rb.idx as usize) else {
        return;
    };
    if name == *e.name || check(v.pane, rb.idx, &rb.text).is_some() {
        return;
    }
    let Some(path) = v.pane.path_of(rb.idx) else {
        return;
    };
    // Show the new name at once; the shell needs a moment.
    v.pane.inner.renaming.push((rb.idx, name.clone()));
    expect(v.pane, e_key(&path), merge::key(name.as_ref()));
    let request = OpRequest::Rename {
        renames: vec![(path, name)],
    };
    let inner = OpInner::for_pane(v.pane.id);
    let then: Then = Box::new(move |_, app| ops::start(app, "Rename".to_owned(), request, inner));
    let _ = v.st.tx.send(then);
}

fn e_key(path: &std::path::Path) -> std::ffi::OsString {
    merge::key(path.file_name().unwrap_or_default())
}

/// From now on an item disappearing as `old` and appearing as `new` counts as the same one.
pub fn expect(pane: &mut Pane, old: std::ffi::OsString, new: std::ffi::OsString) {
    const MAX: usize = 256;
    let list = &mut pane.inner.renames;
    if list.len() >= MAX {
        list.drain(..MAX / 2);
    }
    list.push((old, new));
}
