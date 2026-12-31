//! Keeps the listing of a pane in step with the disk: loading, watching, merging changes, re-sorting.
use super::loader::{self, LateWake, Msg, Pending, Request, Snapshot, Update};
use super::util::{drop_entries, find_names, pane_wake, pos_of, recount};
use super::{GRACE, Ghost, Kept, PaneInner, Place, SelectAfter, Then, merge, nav, pool};
use crate::Action;
use crate::state::{App, LoadState, Pane};
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use eframe::egui;
use fx_core::i18n::{tr, trf};
use fx_core::settings::{FolderView, Settings};
use fx_core::tags::Tags;
use fx_core::view::ViewSpec;
use fx_core::{Entry, Location};
use fx_fs::watch::WatchEvent;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub fn spec_for(settings: &Settings, pane: &Pane) -> ViewSpec {
    spec_of(settings, &pane.folder_view, pane.filter.clone())
}

fn spec_of(settings: &Settings, view: &FolderView, filter: String) -> ViewSpec {
    ViewSpec {
        sort: view.sort,
        group: view.group,
        show_hidden: settings.show_hidden,
        show_system: settings.show_system,
        folders_first: settings.folders_first,
        filter,
    }
}

/// The listing of the first folder, begun while the window is still being created.
pub struct First {
    loc: Location,
    spec: ViewSpec,
    load: loader::Load,
    events: Receiver<WatchEvent>,
    wake: LateWake,
}

impl First {
    pub fn is_for(&self, loc: &Location) -> bool {
        self.loc == *loc
    }
    /// `None`: not worth it, or not possible without a window.
    pub fn begin(settings: &Settings, loc: &Location) -> Option<Self> {
        loc.folder().filter(|dir| !loader::is_server(dir))?;
        let spec = spec_of(settings, &super::initial_view(settings, loc), String::new());
        let (tx, events) = crossbeam_channel::unbounded();
        let wake = LateWake::default();
        let request = Request {
            loc: loc.clone(),
            spec: spec.clone(),
            watch: Some(tx),
            late: Some(wake.clone()),
            tags: Arc::default(),
        };
        Some(Self {
            loc: loc.clone(),
            spec,
            load: loader::start(request, wake.wake()),
            events,
            wake,
        })
    }
}

/// Start showing `pane.location()` from scratch.
pub fn start_load(ctx: &egui::Context, settings: &Settings, pane: &mut Pane) {
    start_or_adopt(ctx, settings, pane, None);
}

/// `first`: used if it is what the pane needs.
pub fn start_or_adopt(
    ctx: &egui::Context,
    settings: &Settings,
    pane: &mut Pane,
    first: Option<First>,
) {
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
    let mut old = std::mem::take(inner);
    *inner = PaneInner {
        ghost,
        visible: old.visible,
        hidden: old.hidden.clone(),
        hidden_since: old.hidden_since,
        collapsed: match &old.kept {
            Some(_) => std::mem::take(&mut old.collapsed),
            None => Default::default(),
        },
        kept: old.kept.take(),
        places: old.places,
        restore: old.restore,
        select_after: old.select_after,
        moves: old.moves + 1,
        tags: old.tags,
        shown: Some(nav::source_of(&loc)),
        offset: (0.0, 0.0),
        scroll_to: Some((0.0, 0.0)),
        ..Default::default()
    };
    pane.selection = Default::default();
    pane.selected_bytes = 0;
    pane.scanned = 0;
    pane.unread = 0;
    pane.searching = matches!(loc, Location::Search { .. });
    if matches!(loc, Location::Home | Location::ThisPc | Location::Network) {
        inner.ghost = None;
        pane.load = LoadState::Ready;
        return;
    }
    pane.load = LoadState::Loading;
    let spec = spec_for(settings, pane);
    let wake = pane_wake(ctx, &pane.inner.hidden);
    if let Some(first) = first.filter(|f| f.loc == loc && f.spec == spec) {
        first.wake.connect(wake);
        pane.inner.events = Some(first.events);
        pane.inner.load = Some(first.load);
    } else {
        let watch = matches!(loc, Location::Folder(_)).then(|| {
            let (tx, rx) = crossbeam_channel::unbounded();
            pane.inner.events = Some(rx);
            tx
        });
        let request = Request {
            loc,
            spec,
            watch,
            late: None,
            tags: pane.inner.tags.clone(),
        };
        pane.inner.load = Some(loader::start(request, wake));
    }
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
    // Recognised by where the list is in memory, which a later one may take over before `view_changed` is reached.
    pane.inner.columns = None;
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
    pane.inner.dots = None;
    pane.inner.columns = None;
    pane.selection.retain_visible(&pane.view.order);
    recount(pane);
}

/// The lists that show what has a tag follow every change.
pub fn set_tags(pane: &mut Pane, tags: &Arc<Tags>) {
    if Arc::ptr_eq(&pane.inner.tags, tags) {
        return;
    }
    pane.inner.tags = tags.clone();
    // Dots need room beside the names.
    pane.inner.columns = None;
    pane.inner.dots = None;
    if let Location::Search { query, .. } = pane.location()
        && !tags.parse_query(query, 0, 0).tags.is_empty()
    {
        pane.inner.pending.tags = Some(tags.clone());
    }
}

/// `hold`: new entries and views have to wait, see `acting`.
pub fn pump(ctx: &egui::Context, app: &mut App, hold: bool) {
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
            let was_visible = p.pane.inner.visible;
            p.visibility(t == active_tab, focused);
            if was_visible && t != active_tab {
                panes.sizes.forget_requests();
            }
            p.look_again(t == active_tab, focused);
            p.watch_events();
            if !hold {
                p.load();
                p.job();
            }
            p.next_job();
        }
    }
}

impl PaneInner {
    fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.hidden.store(!visible, Ordering::Relaxed);
        self.hidden_since = (!visible).then(Instant::now);
    }
}

fn replace_newest(newest: &mut Option<Snapshot>, s: Snapshot) {
    if let Some(old) = newest.replace(s) {
        drop_entries(old.entries);
    }
}

/// Whether a missing folder has come back.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Time of the next check.
    At(Option<Instant>),
    Running,
    Found,
}

impl Default for Look {
    fn default() -> Self {
        Self::At(None)
    }
}

/// The folder that has to be there to show this location.
fn searched_or_shown(loc: &Location) -> Option<&Path> {
    match loc {
        Location::Search { root, .. } => root.as_deref(),
        _ => loc.folder(),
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
        if visible && inner.kept.is_some() && inner.load.is_none() {
            inner.set_visible(true);
            start_load(self.ctx, self.settings, self.pane);
            return;
        }
        if visible && (!inner.visible || again) {
            inner.set_visible(true);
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
            inner.set_visible(false);
            inner.stale = true;
            inner.rename = None;
            inner.watcher = Default::default();
            if self.pane.entries.len() >= LARGE {
                self.ctx
                    .request_repaint_after(KEEP + Duration::from_secs(1));
            }
        } else if !visible && inner.hidden_since.is_some_and(|t| t.elapsed() >= KEEP) {
            set_aside(self.pane);
            return;
        }
        if visible
            && window_focused
            && ready
            && (bin || folder && inner.watcher.0.is_none() && inner.job.is_none())
        {
            inner.pending.relist = true;
        }
    }

    /// Show a folder that could not be found as soon as it is there: its drive was plugged in again, or a program has
    /// replaced it.
    fn look_again(&mut self, visible: bool, window_focused: bool) {
        const PAUSE: Duration = Duration::from_secs(2);
        let missing = self.pane.inner.fail.as_ref().is_some_and(|f| {
            use loader::FailKind::{Disconnected, NotFound};
            matches!(f.kind, NotFound | Disconnected)
        });
        let failed = matches!(self.pane.load, LoadState::Failed(_));
        if !visible || !missing || !failed {
            return;
        }
        let Some(dir) = searched_or_shown(self.pane.location()).map(Path::to_path_buf) else {
            return;
        };
        match self.pane.inner.look {
            Look::Running => return,
            Look::Found => {
                start_load(self.ctx, self.settings, self.pane);
                return;
            }
            Look::At(None) => self.pane.inner.look = Look::At(Some(Instant::now() + PAUSE)),
            Look::At(_) => {}
        }
        // Not in the background: a sleeping drive or a server far away would be kept busy for nothing.
        if !window_focused && !self.ctx.input(|i| i.focused) {
            return;
        }
        if let Look::At(Some(at)) = self.pane.inner.look
            && let Some(left) = at.checked_duration_since(Instant::now())
            && !window_focused
        {
            self.ctx.request_repaint_after(left);
            return;
        }
        self.pane.inner.look = Look::Running;
        let (tx, id, wake) = (
            self.tx.clone(),
            self.pane.id,
            pane_wake(self.ctx, &self.pane.inner.hidden),
        );
        pool::run(move || {
            let found = fx_fs::list::stat(&dir).is_ok_and(|e| e.is_dir());
            let then: Then = Box::new(move |_, app| {
                let pane = nav::find(app, id)
                    .filter(|p| searched_or_shown(p.location()) == Some(dir.as_path()));
                // Another attempt may have begun in the meantime.
                if let Some(pane) = pane.filter(|p| p.inner.look == Look::Running) {
                    pane.inner.look = if found {
                        Look::Found
                    } else {
                        Look::At(Some(Instant::now() + PAUSE))
                    };
                }
            });
            let _ = tx.send(then);
            wake();
        });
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
        let (tx, id, wake) = (
            self.tx.clone(),
            self.pane.id,
            pane_wake(self.ctx, &self.pane.inner.hidden),
        );
        pool::run(move || {
            // It may have been replaced by a new folder of the same name (as some programs save).
            let again = fx_fs::list::stat(&dir).is_ok_and(|e| e.is_dir());
            let to = if again {
                None
            } else {
                loader::nearest_existing(&dir)
            };
            let then: Then = Box::new(move |ctx, app| {
                let pane = nav::find(app, id).filter(|p| p.location().folder() == Some(&dir));
                let Some(pane) = pane else { return };
                if again {
                    // Read and watch the new folder; what is selected stays selected.
                    pane.inner.leaving = false;
                    pane.inner.watch_again = Some(Instant::now());
                    ctx.request_repaint();
                } else {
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
                        let text = tr("Reading this location was interrupted unexpectedly.").into();
                        Some((Err(loader::Failure::other(text)), loader::Found::default()))
                    });
                    break;
                }
            };
            match msg {
                Msg::Watching(w) if self.pane.inner.visible => self.pane.inner.watcher = w,
                Msg::Watching(_) => self.pane.inner.stale = true,
                Msg::Snapshot(s) => replace_newest(&mut newest, s),
                Msg::Done {
                    last,
                    result,
                    found,
                } => {
                    if let Some(s) = last {
                        replace_newest(&mut newest, s);
                    }
                    done = Some((result, found));
                }
            }
        }
        // While streaming, the first (possibly empty) results of a fast search or listing must not replace the old view.
        let newest = newest.filter(|s| done.is_some() || !s.entries.is_empty());
        if let Some(Snapshot {
            entries,
            view,
            spec,
        }) = newest
        {
            // Entries are only ever appended while loading, so selected indices stay valid.
            drop_entries(std::mem::replace(&mut self.pane.entries, entries));
            self.pane.view = view;
            self.pane.inner.rows.clear();
            self.pane.inner.ghost = None;
            // Items arriving above must not push away what the user is looking at.
            self.pane.inner.anchor = self.pane.inner.top;
            if spec == spec_for(self.settings, self.pane) {
                view_changed(self.pane, spec);
            } else {
                refresh_view(self.settings, self.pane);
            }
            if self.pane.inner.all {
                self.pane.selection.select_all(&self.pane.view.order);
                recount(self.pane);
            }
            try_select(self.pane);
        }
        match done {
            Some((result, found)) => self.loaded(result, found),
            None if !self.pane.inner.visible => {}
            None if self.pane.searching => {
                self.ctx.request_repaint_after(Duration::from_millis(100))
            }
            // Results announce themselves; this is for a worker that died.
            None => self.ctx.request_repaint_after(Duration::from_secs(1)),
        }
    }

    fn loaded(&mut self, result: Result<(), loader::Failure>, found: loader::Found) {
        self.pane.inner.load = None;
        self.pane.inner.ghost = None;
        self.pane.searching = false;
        self.pane.inner.all = false;
        let kept = self.pane.inner.kept.take();
        match result {
            Ok(()) => {
                self.pane.load = LoadState::Ready;
                if let Location::Folder(dir) = self.pane.location().clone() {
                    self.settings.note_recent(&dir);
                }
                match kept {
                    Some(kept) => bring_back(self.pane, kept),
                    None => restore_place(self.pane),
                }
                self.pane.unread = found.unread;
                self.forget(found.gone);
                if found.truncated {
                    let count = fx_core::format::count(loader::MAX_RESULTS as u64);
                    self.actions.push(Action::Toast {
                        text: trf("Only the first {n} results are shown.", &[("n", &count)]),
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

    /// Their tags are not needed any more.
    fn forget(&mut self, gone: Vec<PathBuf>) {
        if !gone.is_empty() {
            self.actions.push(Action::ForgetTags(gone));
        }
    }

    /// Somebody navigated to the path of a file: open it and stay where we were.
    fn open_file_instead(&mut self, path: PathBuf) {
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
            Err(TryRecvError::Empty) => {
                if self.pane.inner.visible {
                    self.ctx.request_repaint_after(Duration::from_secs(1));
                }
                return;
            }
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
            gone,
        } = update;
        self.forget(gone);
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
        super::rename::read(self.pane);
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
        let mut todo: Pending = std::mem::take(&mut pane.inner.pending);
        if !todo.paths.is_empty() {
            // First renamed items get their new names, so that they stay selected.
            pane.inner.pending.tags = todo.tags.take();
        }
        let spec = spec_for(self.settings, pane);
        let base = pane.entries.clone();
        let loc = pane.location().clone();
        super::rename::reading(pane);
        pane.inner.job = Some(loader::start_job(
            loc,
            base,
            todo,
            spec,
            pane_wake(self.ctx, &pane.inner.hidden),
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
    let focus = pane
        .selection
        .focus
        .and_then(|f| Some((pos_of(&pane.view, f)?, pane.selection.contains(f))));
    super::rename::orphan(pane, &map);
    pane.selection.remap(&new);
    let inner = &mut pane.inner;
    inner.anchor = inner.top.and_then(|(idx, delta)| Some((new(idx)?, delta)));
    inner.rename_wait = inner
        .rename_wait
        .and_then(|(idx, at)| Some((new(idx)?, at)));
    inner.press = inner.press.take().and_then(|p| p.remap(&new));
    inner.clicked = inner.clicked.and_then(new);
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
    let before = std::mem::replace(&mut pane.view, view);
    // The focused item is gone: the next one that is left takes over, so the arrow keys go on from there. It is not selected,
    // as in Explorer: whoever presses Delete twice must not lose two items.
    if let (None, Some((pos, selected))) = (pane.selection.focus, focus) {
        pane.selection.focus = next_left(&before.order, pos as usize, &pane.view.order, new);
        pane.inner.handed_on = selected;
    }
    super::rename::adopt(pane);
}

/// Of the items from `pos` on in the old order the first one that is still on display, or else the closest one before it.
fn next_left(
    old: &[u32],
    pos: usize,
    order: &[u32],
    new: impl Fn(u32) -> Option<u32>,
) -> Option<u32> {
    let mut listed = vec![false; order.iter().max().map_or(0, |&i| i as usize + 1)];
    for &i in order {
        listed[i as usize] = true;
    }
    let (before, after) = old.split_at(pos.min(old.len()));
    let mut near = after.iter().chain(before.iter().rev());
    near.find_map(|&i| new(i).filter(|&i| listed.get(i as usize) == Some(&true)))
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
    let keys: HashSet<OsString> = names.into_iter().collect();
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
    let listed = find_names(&pane.entries, &after.keys);
    let listed: HashSet<u32> = listed.into_iter().map(|(i, _)| i).collect();
    // In view order, and without those that a filter hides.
    let found: Vec<u32> = match listed.is_empty() {
        true => Vec::new(),
        false => pane
            .view
            .order
            .iter()
            .copied()
            .filter(|i| listed.contains(i))
            .collect(),
    };
    let complete = found.len() >= after.keys.len();
    let expired = after.until < Instant::now() && pane.inner.load.is_none();
    if let Some(&first) = found.first() {
        pane.selection.select_only(first);
        for &i in &found[1..] {
            pane.selection.insert(i);
        }
        pane.inner.reveal = Some(first);
        if after.rename && found.len() == 1 {
            super::rename::begin_new(pane, first);
        }
        recount(pane);
    }
    if complete || expired {
        pane.inner.select_after = None;
    }
}

/// Listings of background tabs with at least this many entries are dropped from memory after a while.
const LARGE: usize = 5000;
const KEEP: Duration = Duration::from_secs(180);

/// Free a big listing nobody has looked at for some time. It is read again when its tab is activated.
pub fn set_aside(pane: &mut Pane) {
    if pane.inner.load.is_some() || pane.inner.job.is_some() {
        return;
    }
    pane.inner.hidden_since = None;
    // Repeating a search could take long and find something else.
    let again = matches!(
        pane.location(),
        Location::Folder(_) | Location::Archive { .. }
    );
    if !again || pane.entries.len() < LARGE || pane.load != LoadState::Ready {
        return;
    }
    let all_but = pane.selection.len() * 2 > pane.entries.len();
    let names = (0u32..)
        .zip(pane.entries.iter())
        .filter(|(i, _)| pane.selection.contains(*i) != all_but)
        .map(|(_, e)| e.os_name().to_owned())
        .collect();
    let place = place_of(pane);
    pane.inner.kept = Some(Kept {
        place,
        names,
        all_but,
    });
    drop_entries(std::mem::take(&mut pane.entries));
    pane.view = Default::default();
    pane.selection = Default::default();
    pane.selected_bytes = 0;
    pane.inner.rows = Default::default();
}

fn bring_back(pane: &mut Pane, kept: Kept) {
    let untouched = pane.selection.is_empty();
    pane.inner.restore = Some(kept.place);
    restore_place(pane);
    // Exactly as it was left, even if the focused item was scrolled out of view.
    pane.inner.reveal = None;
    if untouched && (kept.all_but || !kept.names.is_empty()) {
        for (i, e) in (0u32..).zip(pane.entries.iter()) {
            if kept.names.contains(e.os_name()) != kept.all_but {
                pane.selection.insert(i);
            } else {
                pane.selection.remove(i);
            }
        }
        pane.selection.retain_visible(&pane.view.order);
        recount(pane);
    }
}

fn place_of(pane: &Pane) -> Place {
    let focused = pane
        .selection
        .focus
        .and_then(|i| pane.entries.get(i as usize));
    Place {
        offset: pane.inner.offset,
        focus: focused.map(|e| e.os_name().to_owned()),
    }
}

/// Remember scroll position and focus before leaving the current location.
pub fn remember_place(pane: &mut Pane) {
    const MAX: usize = 50;
    let place = place_of(pane);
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
    let Some(name) = place.focus else { return };
    let Some(&(idx, _)) = find_names(&pane.entries, &HashSet::from([name])).first() else {
        return;
    };
    if pos_of(&pane.view, idx).is_some() {
        pane.selection.select_only(idx);
        pane.inner.reveal = Some(idx);
        recount(pane);
    }
}
