//! Keeps the listing of a pane in step with the disk: loading, watching, merging changes, re-sorting.
use super::loader::{self, Msg, Pending, Request, Update};
use super::util::{drop_entries, pos_of, recount, worker};
use super::{GRACE, Ghost, PaneInner, Place, SelectAfter, Then, merge, nav};
use crate::Action;
use crate::state::{self, App, LoadState, Pane};
use crossbeam_channel::{Sender, TryRecvError};
use eframe::egui;
use fx_core::settings::Settings;
use fx_core::view::ViewSpec;
use fx_core::{Entry, Location};
use fx_fs::watch::WatchEvent;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn spec_for(settings: &Settings, pane: &Pane) -> ViewSpec {
    ViewSpec {
        sort: pane.folder_view.sort,
        group: pane.folder_view.group,
        show_hidden: settings.show_hidden,
        show_system: settings.show_system,
        folders_first: settings.folders_first,
        filter: pane.filter.clone(),
    }
}

/// Start showing `pane.location()` from scratch.
pub fn start_load(ctx: &egui::Context, settings: &Settings, pane: &mut Pane) {
    let old = std::mem::take(&mut pane.entries);
    let old_view = std::mem::take(&mut pane.view);
    let inner = &mut pane.inner;
    let ghost = match inner.ghost.take() {
        Some(g) if old.is_empty() => Some(g),
        _ if old.is_empty() => None,
        _ => {
            // `dir` was recorded when that listing was loaded.
            let (dir, archive) = inner.source();
            let folder_view = inner
                .shown_view
                .clone()
                .unwrap_or_else(|| pane.folder_view.clone());
            let offset = inner.offset;
            Some(Ghost {
                entries: old,
                view: old_view,
                folder_view,
                dir,
                archive,
                offset,
                until: Instant::now() + GRACE,
            })
        }
    };
    let loc = pane.history.current().clone();
    // Everything that belongs to the old listing goes; what survives is listed here.
    let old = std::mem::take(inner);
    *inner = PaneInner {
        ghost,
        visible: old.visible,
        places: old.places,
        restore: old.restore,
        select_after: old.select_after,
        shown: Some(nav::source_of(&loc)),
        offset: (0.0, 0.0),
        scroll_to: Some((0.0, 0.0)),
        ..Default::default()
    };
    pane.selection = Default::default();
    pane.selected_bytes = 0;
    pane.scanned = 0;
    pane.searching = matches!(loc, Location::Search { .. });
    if matches!(loc, Location::Home | Location::ThisPc | Location::Network) {
        inner.ghost = None;
        pane.load = LoadState::Ready;
        return;
    }
    pane.load = LoadState::Loading;
    let watch = matches!(loc, Location::Folder(_)).then(|| {
        let (tx, rx) = crossbeam_channel::unbounded();
        inner.events = Some(rx);
        tx
    });
    let spec = spec_for(settings, pane);
    pane.inner.load = Some(loader::start(
        Request { loc, spec, watch },
        state::wake(ctx),
    ));
    ctx.request_repaint_after(GRACE);
}

/// F5: read the location again, keeping selection and scroll position.
pub fn refresh(ctx: &egui::Context, settings: &Settings, pane: &mut Pane) {
    let restart =
        pane.load != LoadState::Ready || matches!(pane.location(), Location::Search { .. });
    if restart {
        start_load(ctx, settings, pane);
    } else {
        pane.inner.pending.relist = true;
        ctx.request_repaint();
    }
}

/// Sort, group, filter or visibility rules changed.
pub fn refresh_view(settings: &Settings, pane: &mut Pane) {
    if pane.entries.len() > loader::INLINE || pane.inner.job.is_some() {
        pane.inner.pending.view = true;
        return;
    }
    let spec = spec_for(settings, pane);
    pane.view = loader::build(&pane.entries, &spec);
    view_changed(pane, spec);
}

fn view_changed(pane: &mut Pane, spec: ViewSpec) {
    pane.inner.spec = Some(spec);
    pane.inner.list_chars = None;
    pane.selection.retain_visible(&pane.view.order);
    recount(pane);
}

pub fn pump(ctx: &egui::Context, app: &mut App) {
    let focused = ctx.input(|i| {
        i.events
            .iter()
            .any(|e| matches!(e, egui::Event::WindowFocused(true)))
    });
    let active_tab = app.active_tab.min(app.tabs.len() - 1);
    let App {
        tabs,
        settings,
        actions,
        panes,
        ..
    } = app;
    for (t, tab) in tabs.iter_mut().enumerate() {
        for pane in &mut tab.panes {
            let mut p = Pump {
                ctx,
                settings,
                actions,
                tx: &panes.tx,
                pane,
            };
            p.visibility(t == active_tab, focused);
            p.watch_events();
            p.load();
            p.job();
            p.next_job();
        }
    }
}

struct Pump<'a> {
    ctx: &'a egui::Context,
    settings: &'a mut Settings,
    actions: &'a mut Vec<Action>,
    tx: &'a Sender<Then>,
    pane: &'a mut Pane,
}

impl Pump<'_> {
    fn is_folder(&self) -> bool {
        matches!(self.pane.location(), Location::Folder(_))
    }

    /// Only panes on screen are watched; the others are refreshed when they appear.
    fn visibility(&mut self, visible: bool, window_focused: bool) {
        let folder = self.is_folder();
        let bin = *self.pane.location() == Location::RecycleBin;
        let inner = &mut self.pane.inner;
        let ready = inner.load.is_none() && self.pane.load == LoadState::Ready;
        let again = inner.watch_again.is_some_and(|at| at <= Instant::now());
        if visible && (!inner.visible || again) {
            inner.visible = true;
            inner.watch_again = None;
            if ready && (folder && (inner.stale || again) || bin) {
                inner.pending.relist = true;
                if folder {
                    let (tx, rx) = crossbeam_channel::unbounded();
                    inner.events = Some(rx);
                    inner.pending.watch = Some(tx);
                }
            }
        } else if !visible && inner.visible {
            inner.visible = false;
            inner.stale = true;
            inner.rename = None;
            inner.watcher = Default::default();
        }
        if visible
            && window_focused
            && ready
            && (bin || folder && inner.watcher.0.is_none() && inner.job.is_none())
        {
            inner.pending.relist = true;
        }
    }

    fn watch_events(&mut self) {
        let mut gone = false;
        let inner = &mut self.pane.inner;
        while let Some(event) = inner.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match event {
                WatchEvent::Changed(names) => inner.pending.touched.extend(names),
                WatchEvent::Overflow => inner.pending.relist = true,
                WatchEvent::Gone => gone = true,
            }
        }
        if gone {
            self.folder_gone();
        }
    }

    /// The folder on display was deleted or its drive removed: go to the closest folder that is left.
    fn folder_gone(&mut self) {
        let Some(dir) = self.pane.location().folder().map(Path::to_path_buf) else {
            return;
        };
        if std::mem::replace(&mut self.pane.inner.leaving, true) {
            return;
        }
        let (tx, id, wake) = (self.tx.clone(), self.pane.id, state::wake(self.ctx));
        worker("find parent", move || {
            // It may have been replaced by a new folder of the same name (as some programs save).
            let again = fx_fs::list::stat(&dir).is_ok_and(|e| e.is_dir());
            let to = if again {
                Some(dir.clone())
            } else {
                loader::nearest_existing(&dir)
            };
            let then: Then = Box::new(move |ctx, app| {
                let still_there =
                    nav::find(app, id).is_some_and(|p| p.location().folder() == Some(&dir));
                if still_there {
                    nav::replace(ctx, app, id, to.map_or(Location::ThisPc, Location::Folder));
                }
            });
            let _ = tx.send(then);
            wake();
        });
    }

    fn load(&mut self) {
        let Some(load) = &self.pane.inner.load else {
            return;
        };
        self.pane.scanned = loader::scanned(load);
        let (mut newest, mut done) = (None, None);
        loop {
            let msg = match load.rx.try_recv() {
                Ok(msg) => msg,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // Without a report at the end, the worker did not get to it.
                    done = done.or_else(|| {
                        let text = "Reading this location was interrupted unexpectedly.".into();
                        Some((Err(loader::Failure::other(text)), false))
                    });
                    break;
                }
            };
            match msg {
                Msg::Watching(w) if self.pane.inner.visible => self.pane.inner.watcher = w,
                Msg::Watching(_) => self.pane.inner.stale = true,
                Msg::Snapshot {
                    entries,
                    view,
                    spec,
                } => {
                    if let Some((old, ..)) = newest.replace((entries, view, spec)) {
                        drop_entries(old);
                    }
                }
                Msg::Done { result, truncated } => done = Some((result, truncated)),
            }
        }
        // While streaming, the first (possibly empty) results of a fast search or listing must not replace the old view.
        if let Some((entries, view, spec)) =
            newest.filter(|(e, ..)| done.is_some() || !e.is_empty())
        {
            // Entries are only ever appended while loading, so selected indices stay valid.
            drop_entries(std::mem::replace(&mut self.pane.entries, entries));
            self.pane.view = view;
            self.pane.inner.rows.clear();
            self.pane.inner.ghost = None;
            if spec == spec_for(self.settings, self.pane) {
                view_changed(self.pane, spec);
            } else {
                refresh_view(self.settings, self.pane);
            }
            try_select(self.pane);
        }
        match done {
            Some((result, truncated)) => self.loaded(result, truncated),
            None if self.pane.searching => {
                self.ctx.request_repaint_after(Duration::from_millis(100))
            }
            None => {}
        }
    }

    fn loaded(&mut self, result: Result<(), loader::Failure>, truncated: bool) {
        self.pane.inner.load = None;
        self.pane.inner.ghost = None;
        self.pane.searching = false;
        match result {
            Ok(()) => {
                self.pane.load = LoadState::Ready;
                if let Location::Folder(dir) = self.pane.location().clone() {
                    self.settings.note_recent(&dir);
                }
                restore_place(self.pane);
                if truncated {
                    let count = fx_core::format::count(loader::MAX_RESULTS as u64);
                    self.actions.push(Action::Toast {
                        text: format!("Only the first {count} results are shown."),
                        error: false,
                    });
                }
            }
            Err(loader::Failure {
                redirect: Some(loc),
                ..
            }) => {
                let id = self.pane.id;
                let _ = self
                    .tx
                    .send(Box::new(move |ctx, app| nav::replace(ctx, app, id, loc)));
                self.ctx.request_repaint();
            }
            Err(f) if f.kind == loader::FailKind::File => {
                if let Some(path) = self.pane.location().folder().map(Path::to_path_buf) {
                    self.open_file_instead(path);
                }
            }
            Err(f) => self.fail(f),
        }
    }

    /// Somebody navigated to the path of a file: open it and stay where we were.
    fn open_file_instead(&mut self, path: std::path::PathBuf) {
        let id = self.pane.id;
        let then: Then = Box::new(move |ctx, app| {
            let Some(pane) = nav::find(app, id) else {
                return;
            };
            if pane.history.can_back() {
                nav::back(ctx, app, id, -1);
            } else if let Some(parent) = path.parent() {
                nav::replace(ctx, app, id, Location::Folder(parent.to_path_buf()));
            }
            app.push(Action::OpenPath(path));
        });
        let _ = self.tx.send(then);
        self.ctx.request_repaint();
    }

    fn fail(&mut self, f: loader::Failure) {
        drop_entries(std::mem::take(&mut self.pane.entries));
        self.pane.view = Default::default();
        self.pane.selection = Default::default();
        self.pane.selected_bytes = 0;
        self.pane.inner.rename = None;
        self.pane.load = LoadState::Failed(f.text.clone());
        self.pane.inner.fail = Some(f);
    }

    fn job(&mut self) {
        let Some(job) = &self.pane.inner.job else {
            return;
        };
        let update = match job.rx.try_recv() {
            Ok(u) => u,
            Err(TryRecvError::Empty) => return,
            // The worker died; nothing was changed.
            Err(TryRecvError::Disconnected) => {
                self.pane.inner.job = None;
                return;
            }
        };
        self.pane.inner.job = None;
        let Update {
            entries,
            view,
            spec,
            fail,
            watcher,
        } = update;
        if let Some(w) = watcher.filter(|_| self.pane.inner.visible) {
            self.pane.inner.watcher = w;
            self.pane.inner.stale = false;
        }
        if let Some(f) = fail {
            if self.is_folder()
                && matches!(f.kind, loader::FailKind::NotFound | loader::FailKind::File)
            {
                self.folder_gone();
            } else {
                self.fail(f);
            }
            return;
        }
        apply(self.pane, entries, view);
        if spec == spec_for(self.settings, self.pane) {
            view_changed(self.pane, spec);
        } else {
            refresh_view(self.settings, self.pane);
        }
        try_select(self.pane);
    }

    fn next_job(&mut self) {
        let pane = &mut *self.pane;
        if pane.inner.load.is_some()
            || pane.inner.job.is_some()
            || !pane.inner.pending.any()
            || pane.load != LoadState::Ready
        {
            return;
        }
        // Hidden panes are read again as a whole when they appear.
        if !pane.inner.visible && !pane.inner.pending.view {
            pane.inner.stale = true;
            return;
        }
        let todo: Pending = std::mem::take(&mut pane.inner.pending);
        let spec = spec_for(self.settings, pane);
        let renames = pane.inner.renames.clone();
        let base = pane.entries.clone();
        let loc = pane.location().clone();
        pane.inner.job = Some(loader::start_job(
            loc,
            base,
            todo,
            spec,
            renames,
            state::wake(self.ctx),
        ));
    }
}

/// Swap in changed entries: selection, focus, scroll position and an open rename box follow their items.
fn apply(
    pane: &mut Pane,
    entries: Option<(Arc<Vec<Entry>>, Vec<u32>)>,
    view: fx_core::view::ViewModel,
) {
    let Some((entries, map)) = entries else {
        pane.view = view;
        return;
    };
    let new = |old: u32| map.get(old as usize).copied().filter(|&i| i != merge::GONE);
    let focus_pos = pane.selection.focus.and_then(|f| pos_of(&pane.view, f));
    pane.selection.remap(&new);
    let inner = &mut pane.inner;
    inner.anchor = inner.top.and_then(|(idx, delta)| Some((new(idx)?, delta)));
    inner.rename_wait = inner
        .rename_wait
        .and_then(|(idx, at)| Some((new(idx)?, at)));
    inner.press = None;
    inner.reveal = inner.reveal.and_then(new);
    if let Some(m) = &mut inner.marquee {
        m.base.remap(&new);
    }
    inner.rename = inner.rename.take().and_then(|mut r| {
        r.idx = new(r.idx)?;
        Some(r)
    });
    // The new names are part of the listing now.
    inner.renaming.clear();
    inner.rows.clear();
    drop_entries(std::mem::replace(&mut pane.entries, entries));
    pane.view = view;
    // The focused item is gone: its neighbour takes over, so the arrow keys go on from there.
    if let (None, Some(pos)) = (pane.selection.focus, focus_pos) {
        let last = pane.view.order.len().saturating_sub(1);
        pane.selection.focus = pane.view.order.get((pos as usize).min(last)).copied();
    }
}

/// Let go of a drive so that it can be ejected. If it is still there some seconds later, watching goes on.
pub fn release(ctx: &egui::Context, pane: &mut Pane) {
    const PAUSE: Duration = Duration::from_secs(8);
    if pane.inner.load.take().is_some() {
        pane.load = LoadState::Ready;
        pane.searching = false;
    }
    pane.inner.job = None;
    // Unlike everywhere else we wait here (at most 250 ms): the drive is free only when the handle is closed.
    drop(pane.inner.watcher.0.take());
    pane.inner.watch_again = Some(Instant::now() + PAUSE);
    ctx.request_repaint_after(PAUSE);
}

/// Select items by name once they exist in the listing.
pub fn select_when_listed(
    pane: &mut Pane,
    names: impl IntoIterator<Item = OsString>,
    rename: bool,
) {
    let keys: HashSet<OsString> = names.into_iter().map(|n| merge::key(&n)).collect();
    if !keys.is_empty() {
        pane.inner.select_after = Some(SelectAfter {
            keys,
            rename,
            until: Instant::now() + Duration::from_secs(5),
        });
        try_select(pane);
    }
}

pub fn try_select(pane: &mut Pane) {
    let Some(after) = &pane.inner.select_after else {
        return;
    };
    let found: Vec<u32> = pane
        .view
        .order
        .iter()
        .copied()
        .filter(|&i| {
            pane.entries
                .get(i as usize)
                .is_some_and(|e| after.keys.contains(&merge::key(e.os_name())))
        })
        .collect();
    let complete = found.len() >= after.keys.len();
    let expired = after.until < Instant::now() && pane.inner.load.is_none();
    if let Some(&first) = found.first() {
        pane.selection.select_only(first);
        for &i in &found[1..] {
            pane.selection.insert(i);
        }
        pane.inner.reveal = Some(first);
        if after.rename && found.len() == 1 {
            super::rename::begin(pane, first);
        }
        recount(pane);
    }
    if complete || expired {
        pane.inner.select_after = None;
    }
}

/// Remember scroll position and focus before leaving the current location.
pub fn remember_place(pane: &mut Pane) {
    const MAX: usize = 50;
    let name = pane
        .selection
        .focus
        .and_then(|i| pane.entries.get(i as usize))
        .map(|e| merge::key(e.os_name()));
    let place = Place {
        offset: pane.inner.offset,
        focus: name,
    };
    let loc = pane.location().clone();
    pane.inner.places.retain(|(l, _)| *l != loc);
    if pane.inner.places.len() >= MAX {
        pane.inner.places.remove(0);
    }
    pane.inner.places.push((loc, place));
}

fn restore_place(pane: &mut Pane) {
    let Some(place) = pane.inner.restore.take() else {
        return;
    };
    // Never fight a user who already started to work with the partly loaded list.
    if !pane.selection.is_empty()
        || pane.inner.offset != (0.0, 0.0)
        || pane.inner.select_after.is_some()
    {
        return;
    }
    pane.inner.scroll_to = Some(place.offset);
    let find = |k: &OsString| {
        pane.entries
            .iter()
            .position(|e| merge::key(e.os_name()) == *k)
    };
    let Some(idx) = place.focus.as_ref().and_then(find).map(|i| i as u32) else {
        return;
    };
    if pos_of(&pane.view, idx).is_some() {
        pane.selection.select_only(idx);
        pane.inner.reveal = Some(idx);
        recount(pane);
    }
}
