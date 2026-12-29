//! Inline rename box.
use super::body::Frame;
use super::ops::{self, OpInner};
use super::util::{find_names, pos_of, recount};
use super::{Then, View, grid, layout, merge};
use crate::kinds;
use crate::state::{LoadState, Pane};
use eframe::egui::text::{CCursor, CCursorRange, CharIndex};
use eframe::egui::{
    self, Align2, Color32, Id, Key, Modifiers, Rect, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2,
};
use fx_core::i18n::{tr, trf};
use fx_core::ops::OpRequest;
use fx_core::rename::{stem_range, validate_name};
use fx_core::text::same_name;
use fx_core::{Entry, Location};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;

pub struct RenameBox {
    pub idx: u32,
    text: String,
    error: Option<String>,
    /// The name is allowed, but the file would become one of another type. Shown once; whoever goes on after that means it.
    warning: Option<String>,
    /// Just created by us: no program depends on its extension yet.
    created: bool,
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
            warning: None,
            created: false,
            fresh: true,
        });
        pane.inner.reveal = Some(idx);
        pane.inner.rename_wait = None;
    }
}

/// Let the user name something that has just been created.
pub fn begin_new(pane: &mut Pane, idx: u32) {
    begin(pane, idx);
    if let Some(rb) = &mut pane.inner.rename {
        rb.created = true;
    }
}

/// What to say when a file gets another extension than the known one it has.
fn type_change(e: &Entry, name: &str) -> Option<String> {
    let old = e.ext();
    if !kinds::is_known(old) {
        return None;
    }
    let new = match name.rfind('.') {
        Some(i) if i > 0 => &name[i + 1..],
        _ => "",
    };
    if new.to_lowercase() == old.to_lowercase() {
        return None;
    }
    Some(if new.is_empty() {
        trf(
            "Without “.{old}” at the end, programs may not be able to open this file any more. Press Enter again to rename it anyway, or Esc to keep the old name.",
            &[("old", &old)],
        )
    } else {
        trf(
            "With “.{new}” instead of “.{old}” at the end, programs may not be able to open this file any more. Press Enter again to rename it anyway, or Esc to keep the old name.",
            &[("old", &old), ("new", &new)],
        )
    })
}

/// True if the user has to be asked first. The question is on screen from then on.
fn must_ask(v: &View, rb: &mut RenameBox) -> bool {
    if rb.created || rb.warning.is_some() || rb.error.is_some() {
        return false;
    }
    let e = v.pane.entries.get(rb.idx as usize);
    rb.warning = e.and_then(|e| type_change(e, clean(&rb.text)));
    rb.warning.is_some()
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
    taken.then(|| tr("There is already an item with this name.").to_owned())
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
        } else if must_ask(v, &mut rb) {
            v.pane.inner.reveal = Some(rb.idx);
            v.pane.inner.rename = Some(rb);
            ui.ctx().request_repaint();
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
    ui.painter().rect_filled(edit, 6, v.theme.bg);
    let te = TextEdit::singleline(&mut rb.text)
        .id(id)
        .font(f.font.clone())
        .text_color(v.theme.text)
        .background_color(v.theme.bg)
        .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(5, 0)))
        .align(Align2::LEFT_CENTER)
        .min_size(edit.size())
        .lock_focus(true);
    // The usual height of controls is more than this box has.
    let usual = std::mem::replace(&mut ui.spacing_mut().interact_size.y, edit.height());
    let resp = ui.put(edit, te);
    ui.spacing_mut().interact_size.y = usual;
    if resp.changed() {
        rb.error = check(v.pane, rb.idx, &rb.text);
        rb.warning = None;
    }
    let color = if rb.error.is_some() {
        v.theme.danger
    } else {
        v.theme.accent_text
    };
    ui.painter()
        .rect_stroke(edit, 6, Stroke::new(1.5, color), StrokeKind::Outside);
    if let Some(text) = rb.error.as_ref().or(rb.warning.as_ref()) {
        problem(v, ui, edit, text, color);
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
    // A key held down is not a second answer.
    let held = rb.warning.is_some()
        && ui.input(|i| {
            let again = |e: &egui::Event| {
                matches!(
                    e,
                    egui::Event::Key {
                        key: Key::Enter | Key::Tab,
                        repeat: true,
                        ..
                    }
                )
            };
            i.events.iter().any(again)
        });
    if held || must_ask(v, &mut rb) {
        ui.memory_mut(|m| m.request_focus(id));
        v.pane.inner.rename = Some(rb);
        ui.ctx().request_repaint();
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

/// Bubble with the reason why a name can't be used, or should not.
fn problem(v: &View, ui: &Ui, edit: Rect, text: &str, color: Color32) {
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
    // For screen readers.
    let label = ui.interact(r, Id::unique("rename problem text"), egui::Sense::hover());
    label.widget_info(|| egui::WidgetInfo::labeled(egui::accesskit::Role::Label, true, text));
    p.rect(
        r,
        8,
        v.theme.raised,
        Stroke::new(1.0, color),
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
    expect(v.pane, e_key(&path), name.clone().into());
    let request = OpRequest::Rename {
        renames: vec![(path, name)],
    };
    let inner = OpInner::for_pane(v.pane.id);
    let then: Then =
        Box::new(move |_, app| ops::start(app, tr("Rename").to_owned(), request, inner));
    let _ = v.st.tx.send(then);
}

fn e_key(path: &std::path::Path) -> OsString {
    path.file_name().unwrap_or_default().to_owned()
}

/// A rename of ours: an item disappearing as `old` while `new` exists (or soon will) counts as the same one.
pub struct Expected {
    old: OsString,
    new: OsString,
    stage: Stage,
}

/// The folder is read again after the operation has finished. Once that result is shown, the names mean nothing any more:
/// an unrelated item must not inherit the selection. Clocks play no part, as a busy PC may take any time for each step.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Running,
    Finished,
    BeingRead,
}

pub fn expect(pane: &mut Pane, old: OsString, new: OsString) {
    let stage = Stage::Running;
    pane.inner.renames.push(Expected { old, new, stage });
}

/// An operation has finished, and the names it touched are waiting to be read again.
pub fn settle(pane: &mut Pane) {
    advance(pane, Stage::Running, Stage::Finished);
}

/// The names are being read now.
pub fn reading(pane: &mut Pane) {
    advance(pane, Stage::Finished, Stage::BeingRead);
}

fn advance(pane: &mut Pane, from: Stage, to: Stage) {
    for r in pane.inner.renames.iter_mut().filter(|r| r.stage == from) {
        r.stage = to;
    }
}

/// What was read has been taken over.
pub fn read(pane: &mut Pane) {
    let inner = &mut pane.inner;
    inner.renames.retain(|r| r.stage != Stage::BeingRead);
    inner
        .orphans
        .retain(|o| inner.renames.iter().any(|r| r.new == o.new));
}

/// State of an item between losing its old name and appearing under the new one. Folder changes are noticed name by name,
/// so there can be such a moment.
pub struct Orphan {
    new: OsString,
    selected: bool,
    focused: bool,
}

/// Before `pane.entries` is replaced: remember renamed items that `map` drops.
pub fn orphan(pane: &mut Pane, map: &[u32]) {
    let renames = &pane.inner.renames;
    if renames.is_empty() || !map.contains(&merge::GONE) {
        return;
    }
    let target: HashMap<&OsString, &OsString> = renames.iter().map(|r| (&r.old, &r.new)).collect();
    let gone = (0u32..)
        .zip(map)
        .filter(|(_, to)| **to == merge::GONE)
        .map(|(i, _)| i);
    for i in gone {
        let selected = pane.selection.contains(i);
        let focused = pane.selection.focus == Some(i);
        let Some(e) = pane.entries.get(i as usize).filter(|_| selected || focused) else {
            continue;
        };
        if let Some(new) = target.get(&e.os_name().to_owned()) {
            let new = (*new).clone();
            pane.inner.orphans.push(Orphan {
                new,
                selected,
                focused,
            });
        }
    }
}

/// After `pane.entries` was replaced: give selection and focus back to renamed items that are listed now.
pub fn adopt(pane: &mut Pane) {
    let orphans = &pane.inner.orphans;
    if orphans.is_empty() {
        return;
    }
    let keys: HashSet<OsString> = orphans.iter().map(|o| o.new.clone()).collect();
    for (i, name) in find_names(&pane.entries, &keys) {
        let Some(at) = pane.inner.orphans.iter().position(|o| o.new == *name) else {
            continue;
        };
        let o = pane.inner.orphans.swap_remove(at);
        if o.selected {
            pane.selection.insert(i);
        }
        if o.focused {
            pane.selection.focus = Some(i);
            pane.selection.anchor = Some(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::entry::ATTR_DIRECTORY;

    #[test]
    fn only_a_lost_or_changed_known_extension_is_worth_a_question() {
        let asks = |old: &str, attrs: u32, new: &str| {
            type_change(&Entry::new(old.as_ref(), attrs, 0, 0, 0), new).is_some()
        };
        for (old, new) in [
            ("photo.jpg", "photo.png"),
            ("photo.jpg", "photo"),
            ("photo.JPG", "photo.jp"),
            ("notes.txt", "notes.txt.bak"),
            ("notes.txt", "notes v1.2"),
            ("a.b.docx", "a.b"),
            ("run.exe", ".exe"),
        ] {
            assert!(asks(old, 0, new), "{old} -> {new}");
        }
        for (old, new) in [
            ("photo.jpg", "holiday.jpg"),
            ("photo.JPG", "photo.jpg"),
            ("release v1.2", "release v1.3"),
            ("release v1.2", "release"),
            ("README", "README.md"),
            (".gitignore", ".gitattributes"),
            (".txt", "txt"),
            ("x.unheardof", "x.txt"),
        ] {
            assert!(!asks(old, 0, new), "{old} -> {new}");
        }
        assert!(!asks("folder.jpg", ATTR_DIRECTORY, "folder"));
    }
}
