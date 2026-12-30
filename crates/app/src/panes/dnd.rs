//! Drag & drop: our own drags inside the window, files dragged in from other programs, and handing drags over to OLE.
use super::body::Frame;
use super::layout::Hit;
use super::{View, input, nav, ops, paint};
use crate::Action;
use crate::chrome::Theme;
use crate::state::{App, wake};
use eframe::egui::{
    self, Align2, CursorIcon, Id, LayerId, Modifiers, Order, Painter, Pos2, Rect, Stroke,
    StrokeKind, Ui, pos2, vec2,
};
use fx_core::Location;
use fx_core::i18n::{msg, tr_msg, trf, trn};
use fx_core::location::{is_same_or_inside, same_path};
use fx_core::text::name_key;
use fx_shell::drag::{DragResult, DropAction, DropEvent, DropTarget};
use fx_shell::images::ImageKey;
use parking_lot::Mutex;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;

const SPRING_DELAY: f64 = 0.8;

/// Relation between the dragged items and a possible target; expensive for many items, so kept while the target stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Verdict {
    /// The target is one of the items or lies inside one of them.
    into_itself: bool,
    /// Everything is in the target folder already.
    same_folder: bool,
    same_volume: bool,
}

fn judge(paths: &[PathBuf], dest: &Path) -> Verdict {
    Verdict {
        into_itself: paths.iter().any(|p| is_same_or_inside(dest, p)),
        same_folder: paths
            .iter()
            .all(|p| p.parent().is_some_and(|d| same_path(d, dest))),
        same_volume: paths.iter().all(|p| same_volume(p, dest)),
    }
}

/// Same drive letter or share; on macOS the same folder in /Volumes, or neither in one of them.
pub fn same_volume(a: &Path, b: &Path) -> bool {
    if cfg!(target_os = "macos") {
        let volume = |p: &Path| {
            let rest = p.strip_prefix("/Volumes").ok()?;
            Some(rest.components().next()?.as_os_str().to_owned())
        };
        return volume(a) == volume(b);
    }
    let prefix = |p: &Path| match p.components().next() {
        Some(Component::Prefix(p)) => Some(match p.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                (d.to_ascii_uppercase().to_string(), String::new())
            }
            Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => (
                name_key(&server.to_string_lossy()),
                name_key(&share.to_string_lossy()),
            ),
            _ => (p.as_os_str().to_string_lossy().into_owned(), String::new()),
        }),
        _ => None,
    };
    prefix(a) == prefix(b)
}

/// State of Control, Shift and Alt, or of the keys that do the same in the Finder.
fn keys(mods: Modifiers) -> (bool, bool, bool) {
    #[cfg(target_os = "macos")]
    return fx_shell::drag::keys(mods.alt, mods.command);
    #[cfg(not(target_os = "macos"))]
    (mods.command, mods.shift, mods.alt)
}

fn action_for(v: Verdict, ctrl: bool, shift: bool, alt: bool) -> DropAction {
    let wanted = match (ctrl, shift, alt) {
        (_, _, true) | (true, true, _) => DropAction::Link,
        (true, false, _) => DropAction::Copy,
        (false, true, _) => DropAction::Move,
        _ if v.same_volume => DropAction::Move,
        _ => DropAction::Copy,
    };
    match wanted {
        DropAction::Link => DropAction::Link,
        _ if v.into_itself => DropAction::None,
        DropAction::Move if v.same_folder => DropAction::None,
        other => other,
    }
}

struct Drag {
    paths: Vec<PathBuf>,
    pos: Pos2,
    external: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spring {
    /// Navigate the active pane.
    Active,
    Pane(u64),
}

pub struct Zone<'a> {
    pub layer: LayerId,
    /// Visible part of the widget.
    pub rect: Rect,
    pub dest: &'a Path,
    pub spring: Option<Spring>,
}

#[derive(Clone)]
struct Target {
    dest: PathBuf,
    verdict: Verdict,
    spring: Option<Spring>,
    since: f64,
}

pub struct Dnd {
    drag: Option<Drag>,
    target: Option<Target>,
    last: Option<Target>,
    /// An external drag was released with this action.
    dropped: Option<DropAction>,
    /// The pointer left the window: hand over to OLE at the start of the next frame.
    outside: bool,
    /// Read by OLE while it asks for the effect of a foreign drag, and what we answered: egui does not see the modifier
    /// keys during such a drag.
    current: Arc<Mutex<(Option<Verdict>, DropAction)>>,
    events: Arc<Mutex<Vec<DropEvent>>>,
    _native: Option<DropTarget>,
}

impl Dnd {
    pub fn new(ctx: &egui::Context, hwnd: isize) -> Self {
        let current = Arc::new(Mutex::new((None, DropAction::None)));
        let events: Arc<Mutex<Vec<DropEvent>>> = Arc::default();
        let native = (hwnd != 0).then(|| {
            let (current, events, wake) = (current.clone(), events.clone(), wake(ctx));
            let decide = move |ctrl, shift, alt| {
                let mut now = current.lock();
                now.1 = now
                    .0
                    .map_or(DropAction::None, |v| action_for(v, ctrl, shift, alt));
                now.1
            };
            let on_event = move |e| {
                events.lock().push(e);
                wake();
            };
            DropTarget::register(hwnd, Arc::new(decide), Arc::new(on_event))
        });
        // Without it only dragging in from other programs is missing.
        let native = native.and_then(Result::ok);
        Self {
            drag: None,
            target: None,
            last: None,
            dropped: None,
            outside: false,
            current,
            events,
            _native: native,
        }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The primary button must be down; the drag lasts until it is released.
    pub fn start(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if let Some(pos) = ctx
            .input(|i| i.pointer.interact_pos())
            .filter(|_| !paths.is_empty())
        {
            self.drag = Some(Drag {
                paths,
                pos,
                external: false,
            });
            (self.target, self.last, self.dropped) = (None, None, None);
        }
    }

    fn stop(&mut self) {
        (self.drag, self.target, self.last, self.dropped) = (None, None, None, None);
        self.current.lock().0 = None;
    }

    pub fn position(&self) -> Option<Pos2> {
        self.drag.as_ref().map(|d| d.pos)
    }

    fn drags(&self, path: &Path) -> bool {
        self.drag
            .as_ref()
            .is_some_and(|d| d.paths.len() < 1000 && d.paths.iter().any(|p| same_path(p, path)))
    }

    /// The zone claims the drag if it is under the pointer; later zones win. Returns whether dropping here would do something.
    pub fn offer(&mut self, ctx: &egui::Context, zone: Zone) -> bool {
        let Some(drag) = &self.drag else { return false };
        if !zone.rect.contains(drag.pos) || ctx.layer_id_at(drag.pos) != Some(zone.layer) {
            return false;
        }
        let known = [&self.last, &self.target]
            .into_iter()
            .flatten()
            .find(|t| t.dest == zone.dest);
        let (verdict, since) = match known {
            Some(t) => (t.verdict, t.since),
            None => (judge(&drag.paths, zone.dest), ctx.input(|i| i.time)),
        };
        self.target = Some(Target {
            dest: zone.dest.to_path_buf(),
            verdict,
            spring: zone.spring,
            since,
        });
        let mods = ctx.input(|i| i.modifiers);
        let (ctrl, shift, alt) = keys(mods);
        action_for(verdict, ctrl, shift, alt) != DropAction::None
    }
}

pub fn highlight(p: &Painter, rect: Rect, theme: &Theme) {
    p.rect(
        rect,
        theme.rounding,
        theme.accent_text.gamma_multiply(0.18),
        Stroke::new(1.5, theme.accent_text),
        StrokeKind::Inside,
    );
}

/// The folders shown in a pane, and the pane's own folder, accept drops.
pub fn pane_zones(v: &mut View, ui: &Ui, f: &Frame) {
    let Some(at) = v.st.dnd.position().filter(|p| f.view.contains(*p)) else {
        return;
    };
    if ui.ctx().layer_id_at(at) != Some(ui.layer_id()) {
        return;
    }
    input::auto_scroll(v.pane, ui, f, at, 28.0);
    let layer = ui.layer_id();
    let folder_like = matches!(
        v.pane.location(),
        Location::Folder(_) | Location::Search { .. }
    );
    let (main, cross) = f.layout.to_content(at, f.origin, f.offset);
    if let (true, Hit::Item(pos)) = (folder_like, f.layout.hit(main, cross))
        && let Some(e) = v
            .pane
            .view
            .order
            .get(pos as usize)
            .and_then(|&i| v.pane.entries.get(i as usize))
        && let Some(rect) = f.rect(pos).filter(|_| e.is_dir())
    {
        let dest = e.path(v.dir.as_deref().unwrap_or("".as_ref()));
        // Over one of the dragged items itself nothing happens, as in Explorer.
        let spring = (!v.st.dnd.drags(&dest)).then_some(Spring::Pane(v.pane.id));
        if v.st.dnd.offer(
            ui.ctx(),
            Zone {
                layer,
                rect: rect.intersect(f.view),
                dest: &dest,
                spring,
            },
        ) {
            highlight(ui.painter(), rect.shrink(1.0), &v.theme);
        }
        return;
    }
    if let Some(dir) = v.dir.clone().filter(|d| !super::loader::is_server(d))
        && v.st.dnd.offer(
            ui.ctx(),
            Zone {
                layer,
                rect: f.view,
                dest: &dir,
                spring: None,
            },
        )
    {
        ui.painter().rect_stroke(
            f.view.shrink(1.0),
            2,
            Stroke::new(1.5, v.theme.accent_text),
            StrokeKind::Inside,
        );
    }
}

/// Take in what happened since the last frame.
pub fn begin_frame(ctx: &egui::Context, app: &mut App) {
    if std::mem::take(&mut app.panes.dnd.outside) {
        hand_over(app);
    }
    let mut ended = Vec::new();
    let dnd = &mut app.panes.dnd;
    let ppp = ctx.pixels_per_point();
    let at = |x: i32, y: i32| pos2(x as f32 / ppp, y as f32 / ppp);
    let events = std::mem::take(&mut *dnd.events.lock());
    for event in events {
        match event {
            DropEvent::Enter { paths, x, y } => {
                dnd.stop();
                dnd.drag = Some(Drag {
                    paths,
                    pos: at(x, y),
                    external: true,
                });
            }
            DropEvent::Over { x, y } => {
                if let Some(d) = dnd.drag.as_mut().filter(|d| d.external) {
                    d.pos = at(x, y);
                }
            }
            DropEvent::Leave => {
                if dnd.drag.as_ref().is_some_and(|d| d.external) {
                    dnd.stop();
                }
            }
            DropEvent::Drop {
                paths,
                x,
                y,
                action,
            } => {
                dnd.drag = Some(Drag {
                    paths,
                    pos: at(x, y),
                    external: true,
                });
                dnd.dropped = Some(action);
            }
            DropEvent::Ended { paths, action } => ended.push((paths, action)),
        }
    }
    if let Some(d) = dnd.drag.as_mut().filter(|d| !d.external)
        && let Some(p) = ctx.input(|i| i.pointer.latest_pos())
    {
        d.pos = p;
    }
    dnd.last = dnd.target.take();
    for (paths, action) in ended {
        left_window(app, &paths, action);
    }
}

/// Another program has done this with our files.
fn left_window(app: &mut App, paths: &[PathBuf], action: DropAction) {
    if action == DropAction::Move {
        // It alone can take that back.
        app.undo.barrier(super::transfer::label_for(
            paths,
            "Move {name} to another program",
            "Move {n} item to another program",
            "Move {n} items to another program",
        ));
    }
    ops::touch_paths(app, paths.iter());
}

/// Continue our drag as one of the system, which can end in any other program.
fn hand_over(app: &mut App) {
    let Some(paths) = app
        .panes
        .dnd
        .drag
        .as_ref()
        .filter(|d| !d.external)
        .map(|d| d.paths.clone())
    else {
        return;
    };
    let result = fx_shell::drag::drag_out(app.hwnd, &paths);
    // Our own drop target saw this drag as well.
    app.panes.dnd.events.lock().clear();
    match result {
        Ok(DragResult::ReturnedToWindow) => return,
        Ok(DragResult::Dropped(action)) => left_window(app, &paths, action),
        Ok(DragResult::Cancelled | DragResult::HandedOver) => {}
        Err(e) => app.push(Action::Toast {
            text: trf("Dragging failed: {error}", &[("error", &tr_msg(&e))]),
            error: true,
        }),
    }
    app.panes.dnd.stop();
}

/// After all zones had their say: finish the drag, spring folders open, draw the ghost.
pub fn overlay(ui: &mut Ui, app: &mut App) {
    let ctx = ui.ctx().clone();
    let Some(drag) = &app.panes.dnd.drag else {
        return;
    };
    let (released, down, escape, mods, time) = ctx.input(|i| {
        let p = &i.pointer;
        (
            p.primary_released(),
            p.primary_down(),
            i.key_pressed(egui::Key::Escape),
            i.modifiers,
            i.time,
        )
    });
    let target = app.panes.dnd.target.clone();
    let action = match &target {
        None => DropAction::None,
        Some(_) if drag.external => app.panes.dnd.current.lock().1,
        Some(t) => {
            let (ctrl, shift, alt) = keys(mods);
            action_for(t.verdict, ctrl, shift, alt)
        }
    };
    let finished = if drag.external {
        app.panes.dnd.dropped.take()
    } else {
        released.then_some(action)
    };
    if let Some(action) = finished {
        let paths = app
            .panes
            .dnd
            .drag
            .take()
            .map(|d| d.paths)
            .unwrap_or_default();
        app.panes.dnd.stop();
        // The pointer may have reached another target after the action was agreed on.
        let allowed = |t: &Target| match action {
            DropAction::None => false,
            DropAction::Link => true,
            DropAction::Move => !t.verdict.into_itself && !t.verdict.same_folder,
            DropAction::Copy => !t.verdict.into_itself,
        };
        if let Some(t) = target.filter(allowed) {
            app.push(Action::Drop {
                paths,
                dest: t.dest,
                action,
            });
        }
        ctx.request_repaint();
        return;
    }
    if !drag.external && (escape || !down) {
        app.panes.dnd.stop();
        return;
    }
    app.panes.dnd.current.lock().0 = target.as_ref().map(|t| t.verdict);
    let left = ctx
        .input(|i| i.pointer.latest_pos())
        .is_none_or(|p| !ctx.content_rect().contains(p));
    if !drag.external && app.hwnd != 0 && left {
        app.panes.dnd.outside = true;
        ctx.request_repaint();
        return;
    }
    if let Some(t) = &target
        && let Some(spring) = t.spring
    {
        let left = t.since + SPRING_DELAY - time;
        if left > 0.0 {
            ctx.request_repaint_after_secs(left as f32);
        } else {
            let loc = Location::Folder(t.dest.clone());
            match spring {
                Spring::Pane(id) => nav::navigate(&ctx, app, id, loc),
                Spring::Active if !nav::same_location(app.pane().location(), &loc) => {
                    app.push(Action::Navigate(loc))
                }
                Spring::Active => {}
            }
            // Counts as a new target, so that it does not fire again right away.
            if let Some(t) = &mut app.panes.dnd.target {
                t.since = time + 1e9;
            }
        }
    }
    ghost(&ctx, app, action, target.as_ref());
}

fn ghost(ctx: &egui::Context, app: &mut App, action: DropAction, target: Option<&Target>) {
    let Some(drag) = &app.panes.dnd.drag else {
        return;
    };
    let theme = app.chrome.theme;
    let p = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("drag ghost")));
    let verb = match action {
        DropAction::None => None,
        DropAction::Copy => Some(msg("Copy to {folder}")),
        DropAction::Move => Some(msg("Move to {folder}")),
        DropAction::Link => Some(msg("Create link in {folder}")),
    };
    let name = |path: &Path| {
        path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        )
    };
    let hint = verb
        .zip(target)
        // Pseudo targets of the sidebar (Recycle Bin, pinned folders) are not places to copy to.
        .map(|(verb, t)| match t.dest.is_absolute() {
            true => trf(verb, &[("folder", &name(&t.dest))]),
            false => crate::chrome::drop_name(&t.dest).map_or_else(|| name(&t.dest), str::to_owned),
        });
    let font = egui::TextStyle::Body.resolve(&ctx.global_style());
    let mut top = drag.pos + vec2(14.0, 16.0);
    if !drag.external {
        ctx.set_cursor_icon(match action {
            DropAction::None => CursorIcon::NoDrop,
            DropAction::Copy => CursorIcon::Copy,
            DropAction::Move => CursorIcon::Grabbing,
            DropAction::Link => CursorIcon::Alias,
        });
        let label = match drag.paths.as_slice() {
            [one] => name(one),
            many => trn(many.len() as u64, "{n} item", "{n} items", &[]),
        };
        let g = paint::galley(
            &p,
            paint::Text {
                text: &label,
                font: font.clone(),
                color: theme.text,
                width: 260.0,
                rows: 1,
                align: egui::Align::Min,
                mark: None,
            },
        );
        let r = Rect::from_min_size(top, vec2(g.size().x + 54.0, 34.0));
        p.add(theme.shadow().as_shape(r, theme.rounding));
        p.rect(
            r,
            theme.rounding,
            theme.raised,
            Stroke::new(1.0, theme.line),
            StrokeKind::Inside,
        );
        let icon = Rect::from_center_size(pos2(r.left() + 21.0, r.center().y), vec2(22.0, 22.0));
        let px = (22.0 * ctx.pixels_per_point()).round() as u32;
        if let Some(path) = drag.paths.first().cloned() {
            // Only what the name tells.
            let ours = app.images.pic_of(&path);
            let own = app.images.get(&ImageKey::Item { path, px }).flatten();
            if let Some(tex) = own.or_else(|| app.images.picture(ours, px)) {
                paint::picture(&p, &tex, icon, 1.0);
            }
        }
        paint::text_in(&p, r.with_min_x(r.left() + 40.0), g, theme.text);
        top.y = r.bottom() + 4.0;
    }
    if let Some(hint) = hint {
        let g = paint::galley(
            &p,
            paint::Text {
                text: &hint,
                font,
                color: theme.text,
                width: 320.0,
                rows: 1,
                align: egui::Align::Min,
                mark: None,
            },
        );
        let r = Rect::from_min_size(top, g.size() + vec2(16.0, 8.0));
        p.rect(
            r,
            8,
            theme.raised,
            Stroke::new(1.0, theme.accent_text),
            StrokeKind::Inside,
        );
        p.galley(
            Align2::CENTER_CENTER.anchor_size(r.center(), g.size()).min,
            g,
            theme.text,
        );
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn act(paths: &[&str], dest: &str, ctrl: bool, shift: bool, alt: bool) -> DropAction {
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        action_for(judge(&paths, Path::new(dest)), ctrl, shift, alt)
    }

    #[test]
    fn default_actions_and_modifiers() {
        use DropAction::*;
        assert_eq!(act(&[r"C:\a\x"], r"C:\b", false, false, false), Move);
        assert_eq!(act(&[r"C:\a\x"], r"D:\b", false, false, false), Copy);
        assert_eq!(
            act(&[r"\\s\one\x"], r"\\S\ONE\b", false, false, false),
            Move
        );
        assert_eq!(act(&[r"\\?\C:\a\x"], r"C:\b", false, false, false), Move);
        assert_eq!(act(&[r"\\s\one\x"], r"\\s\two", false, false, false), Copy);
        assert_eq!(act(&[r"C:\a\x"], r"C:\b", true, false, false), Copy);
        assert_eq!(act(&[r"C:\a\x"], r"D:\b", false, true, false), Move);
        assert_eq!(act(&[r"C:\a\x"], r"C:\b", false, false, true), Link);
        assert_eq!(act(&[r"C:\a\x"], r"C:\b", true, true, false), Link);
    }

    #[test]
    fn dangerous_or_pointless_drops_are_refused() {
        use DropAction::*;
        assert_eq!(
            act(&[r"C:\a"], r"C:\A", false, false, false),
            None,
            "into itself"
        );
        assert_eq!(
            act(&[r"C:\a"], r"c:\a\b\c", true, false, false),
            None,
            "copy into a descendant"
        );
        assert_eq!(
            act(&[r"C:\z", r"C:\a"], r"C:\a\b", false, true, false),
            None
        );
        assert_eq!(
            act(&[r"C:\a\x"], r"C:\a", false, false, false),
            None,
            "already there"
        );
        assert_eq!(
            act(&[r"C:\a\x"], r"C:\a", true, false, false),
            Copy,
            "duplicate"
        );
        assert_eq!(act(&[r"C:\ab"], r"C:\a", false, false, false), Move);
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn volumes_of_a_mac() {
    let same = |a: &str, b: &str| same_volume(Path::new(a), Path::new(b));
    assert!(same("/Users/x/a", "/tmp"));
    assert!(same("/Volumes/Stick/a", "/Volumes/Stick"));
    assert!(!same("/Volumes/Stick/a", "/Volumes/Disk"));
    assert!(!same("/Users/x/a", "/Volumes/Stick/a"));
    assert!(same("/Volumes", "/Users"));
}

#[cfg(test)]
mod foreign {
    //! Files dragged in from another program, as reported by the OLE drop target.
    use super::*;
    use egui_kittest::Harness;

    fn step(h: &mut Harness<'static, Option<App>>, event: DropEvent) {
        let app = h.state_mut().as_mut().unwrap();
        app.panes.dnd.events.lock().push(event);
        h.run_steps(2);
    }

    #[test]
    fn drop_from_another_program_copies_into_the_folder() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let file = source.path().join("foreign.txt");
        std::fs::write(&file, "x").unwrap();
        let start = Location::Folder(target.path().to_path_buf());
        let mut h = Harness::builder()
            .with_size(vec2(900.0, 600.0))
            .allow_missing_glyphs()
            .build_ui_state(
                move |ui, s: &mut Option<App>| {
                    let app = s.get_or_insert_with(|| {
                        let mut app = App::new(ui.ctx(), Default::default(), None, 0, Vec::new());
                        app.panes.engine = super::super::fake::engine();
                        app.tabs = vec![app.make_tab(start.clone())];
                        app
                    });
                    app.frame(ui);
                },
                None,
            );
        h.run_steps(5);
        let paths = vec![file.clone()];
        step(
            &mut h,
            DropEvent::Enter {
                paths: paths.clone(),
                x: 600,
                y: 400,
            },
        );
        step(&mut h, DropEvent::Over { x: 610, y: 410 });
        let app = h.state_mut().as_mut().unwrap();
        assert!(app.panes.dragging());
        let verdict = app.panes.dnd.current.lock().0.expect("the pane accepts it");
        assert_eq!(action_for(verdict, true, false, false), DropAction::Copy);
        step(&mut h, DropEvent::Leave);
        assert!(!h.state().as_ref().unwrap().panes.dragging());
        step(
            &mut h,
            DropEvent::Enter {
                paths: paths.clone(),
                x: 600,
                y: 400,
            },
        );
        step(
            &mut h,
            DropEvent::Drop {
                paths,
                x: 600,
                y: 400,
                action: DropAction::Copy,
            },
        );
        for _ in 0..500 {
            h.step();
            if target.path().join("foreign.txt").exists()
                && h.state().as_ref().unwrap().ops.is_empty()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(target.path().join("foreign.txt").exists() && file.exists());
    }
}
