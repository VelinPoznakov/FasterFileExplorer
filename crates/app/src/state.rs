use crate::Action;
use crate::{chrome, panes};
use eframe::egui;
use fx_core::history::History;
use fx_core::ops::{OpHandle, Wake};
use fx_core::selection::Selection;
use fx_core::settings::{FolderView, Settings};
use fx_core::undo::UndoStack;
use fx_core::view::ViewModel;
use fx_core::{Entry, Location};
use fx_shell::images::{Image, ImageKey, ImageLoader};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Ready,
    Failed(String),
}

/// One file list. Fields are written by `panes` only; `chrome` reads them and pushes actions.
pub struct Pane {
    /// Unique for the life of the app; use as egui id salt.
    pub id: u64,
    pub history: History,
    /// Shared with background sort jobs.
    pub entries: Arc<Vec<Entry>>,
    pub view: ViewModel,
    pub selection: Selection,
    /// Number of selected items and total bytes of the selected files (kept current for the status bar).
    pub selected_bytes: u64,
    pub load: LoadState,
    pub folder_view: FolderView,
    pub filter: String,
    /// Live counter while a search runs.
    pub scanned: u64,
    pub searching: bool,
    /// Private state of the panes module (loader, watcher, rename box, scroll, type-ahead...).
    pub inner: panes::PaneInner,
}

impl Pane {
    pub fn location(&self) -> &Location {
        self.history.current()
    }
    /// Full path of an entry of this pane (physical path for Recycle Bin items).
    pub fn path_of(&self, idx: u32) -> Option<PathBuf> {
        let e = self.entries.get(idx as usize)?;
        let dir = self
            .location()
            .folder()
            .map(PathBuf::from)
            .unwrap_or_default();
        Some(e.path(&dir))
    }
    /// Selected paths in view order. Empty for archives (their items are not on disk).
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        if matches!(self.location(), Location::Archive { .. }) {
            return Vec::new();
        }
        self.view
            .order
            .iter()
            .filter(|&&i| self.selection.contains(i))
            .filter_map(|&i| self.path_of(i))
            .collect()
    }
    /// The single selected entry, if exactly one is selected.
    pub fn single_selected(&self) -> Option<(u32, &Entry)> {
        if self.selection.len() != 1 {
            return None;
        }
        let i = self.selection.iter().next()?;
        Some((i, self.entries.get(i as usize)?))
    }
}

/// A tab holds one pane, or two in dual-pane mode.
pub struct Tab {
    pub id: u64,
    pub panes: Vec<Pane>,
    pub active: usize,
}

impl Tab {
    pub fn pane(&self) -> &Pane {
        &self.panes[self.active.min(self.panes.len() - 1)]
    }
    pub fn pane_mut(&mut self) -> &mut Pane {
        let i = self.active.min(self.panes.len() - 1);
        &mut self.panes[i]
    }
}

pub struct RunningOp {
    pub label: String,
    pub handle: OpHandle,
    pub started: std::time::Instant,
    /// Undo/redo/normal bookkeeping, private to `panes`.
    pub inner: panes::OpInner,
}

/// Texture cache in front of the shell image loader. `get` never blocks.
pub struct ImageCache {
    loader: ImageLoader,
    /// `None` = the shell has no image for this key.
    map: HashMap<ImageKey, (Option<egui::TextureHandle>, u64)>,
    bytes: usize,
    tick: u64,
    /// Icons worth keeping for the next start, with the time the shell delivered them.
    lasting: HashMap<ImageKey, (Option<Image>, u64)>,
    lasting_changed: bool,
}

impl ImageCache {
    const BUDGET: usize = 256 << 20;
    const MAX_LASTING: usize = 150;

    pub fn new(wake: Wake) -> Self {
        Self {
            loader: ImageLoader::new(wake),
            map: HashMap::new(),
            bytes: 0,
            tick: 0,
            lasting: HashMap::new(),
            lasting_changed: false,
        }
    }
    /// Texture if ready; otherwise requests it. `Some(None)` = known to have no image; `None` = still loading.
    pub fn get(&mut self, key: &ImageKey) -> Option<Option<egui::TextureHandle>> {
        if let Some((tex, used)) = self.map.get_mut(key) {
            *used = self.tick;
            return Some(tex.clone());
        }
        self.loader.request(key.clone());
        None
    }
    pub fn clear_pending(&self) {
        self.loader.clear_pending();
    }
    pub(crate) fn pump(&mut self, ctx: &egui::Context) {
        self.tick += 1;
        for (key, image) in self.loader.poll() {
            if let (Some(slot), Some(image)) = (self.lasting.get_mut(&key), &image) {
                *slot = (Some(image.clone()), chrome::unix_now());
                self.lasting_changed = true;
            }
            self.insert(ctx, key, image);
        }
        if self.bytes > Self::BUDGET {
            self.evict();
        }
    }
    fn insert(&mut self, ctx: &egui::Context, key: ImageKey, image: Option<Image>) {
        let tex = image.map(|im| {
            self.bytes += im.rgba.len();
            let size = [im.width as usize, im.height as usize];
            let color = egui::ColorImage::from_rgba_premultiplied(size, &im.rgba);
            ctx.load_texture("shell", color, egui::TextureOptions::LINEAR)
        });
        if let Some((Some(old), _)) = self.map.insert(key, (tex, self.tick)) {
            self.bytes = self.bytes.saturating_sub(old.byte_size());
        }
    }
    /// Remember this icon for the next start once it is there.
    pub(crate) fn mark_lasting(&mut self, key: &ImageKey) {
        if !self.map.contains_key(key)
            && !self.lasting.contains_key(key)
            && self.lasting.len() < Self::MAX_LASTING
        {
            self.lasting.insert(key.clone(), (None, 0));
        }
    }
    /// Icons of the last run.
    fn seed(&mut self, ctx: &egui::Context, icons: Vec<(ImageKey, Image, u64)>) {
        for (key, image, time) in icons.into_iter().take(Self::MAX_LASTING) {
            self.lasting
                .insert(key.clone(), (Some(image.clone()), time));
            self.insert(ctx, key, Some(image));
        }
    }
    /// Everything to be remembered, if that has changed.
    pub(crate) fn new_lasting(&self) -> Option<Vec<(ImageKey, Image, u64)>> {
        let all = self.lasting.iter();
        let icons =
            all.filter_map(|(key, (image, time))| Some((key.clone(), image.clone()?, *time)));
        self.lasting_changed.then(|| icons.collect())
    }
    fn evict(&mut self) {
        let mut by_age: Vec<(u64, ImageKey, usize)> = self
            .map
            .iter()
            .filter(|(_, (_, used))| *used + 2 < self.tick)
            .map(|(k, (t, used))| (*used, k.clone(), t.as_ref().map_or(0, |t| t.byte_size())))
            .collect();
        by_age.sort_unstable_by_key(|(used, ..)| *used);
        for (_, key, size) in by_age {
            if self.bytes <= Self::BUDGET / 2 {
                break;
            }
            self.map.remove(&key);
            self.bytes = self.bytes.saturating_sub(size);
        }
    }
}

pub struct App {
    pub ctx: egui::Context,
    /// 0 in tests.
    pub hwnd: isize,
    pub settings: Settings,
    /// `None` in tests: nothing is written to the user's profile.
    pub settings_file: Option<PathBuf>,
    /// Never empty.
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub actions: Vec<Action>,
    pub images: ImageCache,
    pub ops: Vec<RunningOp>,
    pub undo: UndoStack,
    /// Private state of each side.
    pub panes: panes::PanesState,
    pub chrome: chrome::ChromeState,
    next_id: u64,
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        settings: Settings,
        settings_file: Option<PathBuf>,
        hwnd: isize,
        args: Vec<std::ffi::OsString>,
    ) -> Self {
        let wake = wake(ctx);
        let mut app = Self {
            ctx: ctx.clone(),
            hwnd,
            images: ImageCache::new(wake),
            panes: panes::PanesState::new(ctx, hwnd),
            chrome: chrome::ChromeState::new(ctx, &settings, settings_file.as_deref()),
            settings,
            settings_file,
            tabs: Vec::new(),
            active_tab: 0,
            actions: Vec::new(),
            ops: Vec::new(),
            undo: UndoStack::default(),
            next_id: 1,
        };
        if let Some(file) = &app.settings_file {
            app.images.seed(ctx, chrome::remembered_icons(file));
        }
        for loc in chrome::initial_locations(&app.settings, &args) {
            let tab = app.make_tab(loc);
            app.tabs.push(tab);
        }
        if app.tabs.is_empty() {
            let tab = app.make_tab(Location::Home);
            app.tabs.push(tab);
        }
        app
    }

    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    /// Build a tab and start loading it.
    pub fn make_tab(&mut self, loc: Location) -> Tab {
        let pane = self.make_pane(loc);
        Tab {
            id: self.new_id(),
            panes: vec![pane],
            active: 0,
        }
    }
    pub fn make_pane(&mut self, loc: Location) -> Pane {
        let id = self.new_id();
        let folder_view = panes::initial_view(&self.settings, &loc);
        let mut pane = Pane {
            id,
            history: History::new(loc),
            entries: Arc::default(),
            view: ViewModel::default(),
            selection: Selection::new(),
            selected_bytes: 0,
            load: LoadState::Loading,
            folder_view,
            filter: String::new(),
            scanned: 0,
            searching: false,
            inner: panes::PaneInner::default(),
        };
        panes::start_load(&self.ctx, &self.settings, &mut pane);
        pane
    }
    pub fn push(&mut self, action: Action) {
        self.actions.push(action);
    }
    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active_tab.min(self.tabs.len() - 1)]
    }
    pub fn tab_mut(&mut self) -> &mut Tab {
        let i = self.active_tab.min(self.tabs.len() - 1);
        &mut self.tabs[i]
    }
    /// The active pane of the active tab.
    pub fn pane(&self) -> &Pane {
        self.tab().pane()
    }
    pub fn pane_mut(&mut self) -> &mut Pane {
        self.tab_mut().pane_mut()
    }
    pub fn wake(&self) -> Wake {
        wake(&self.ctx)
    }
    /// Save settings soon, on a worker; the newest state wins. Errors become a toast.
    pub fn save_settings(&mut self) {
        self.chrome.save_soon();
        self.ctx.request_repaint();
    }
    pub fn shutdown(&mut self) {
        // Waits for a save that is still running, so that nothing older overwrites the final state.
        chrome::before_exit(self);
        if let Some(file) = &self.settings_file
            && let Err(e) = self.settings.save(file)
        {
            eprintln!("Could not save settings: {e}");
        }
    }
}

pub fn wake(ctx: &egui::Context) -> Wake {
    let ctx = ctx.clone();
    Arc::new(move || ctx.request_repaint())
}
