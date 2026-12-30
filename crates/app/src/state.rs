use crate::Action;
use crate::links::{Links, Target};
use crate::pictures::{Pic, Pictures};
use crate::{chrome, kinds, panes};
use eframe::egui;
use fx_core::history::History;
use fx_core::ops::{OpHandle, Wake};
use fx_core::selection::Selection;
use fx_core::settings::{FolderView, SecondPane, Settings};
use fx_core::undo::UndoStack;
use fx_core::view::ViewModel;
use fx_core::{Entry, Location};
use fx_shell::images::{ImageKey, ImageLoader};
use std::collections::HashMap;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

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
    /// Folders that a finished search could not look into.
    pub unread: u64,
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
    pub started: Instant,
    /// Undo/redo/normal bookkeeping, private to `panes`.
    pub inner: panes::OpInner,
}

/// Folders with a picture of their own (Desktop, Downloads, drives, cloud folders...), by lower-cased path.
pub type Specials = HashMap<String, Pic>;

/// All images: our own pictures for kinds of files, folders and places; the shell only for thumbnails and for files that bring
/// their own icon. `get` never blocks.
pub struct ImageCache {
    loader: ImageLoader,
    pictures: Pictures,
    links: Links,
    /// Set by `chrome` whenever drives or special folders change.
    pub specials: Arc<Specials>,
    /// `None` = the shell has no image for this key.
    map: HashMap<ImageKey, (Option<egui::TextureHandle>, u64)>,
    /// Thumbnails that arrived a moment ago.
    born: HashMap<ImageKey, Instant>,
    bytes: usize,
    tick: u64,
}

/// Key of a path in `Specials`.
pub fn special_key(path: &Path) -> String {
    path.to_string_lossy()
        .trim_end_matches(MAIN_SEPARATOR)
        .to_lowercase()
}

/// Memory of a cached image. To know that a file has none takes some as well.
fn cost(texture: Option<&egui::TextureHandle>) -> usize {
    const KEY: usize = 512;
    KEY + texture.map_or(0, |t| t.byte_size())
}

impl ImageCache {
    const BUDGET: usize = 256 << 20;

    pub fn new(ctx: &egui::Context, wake: Wake) -> Self {
        Self {
            loader: ImageLoader::new(wake.clone()),
            pictures: Pictures::new(ctx, wake.clone()),
            links: Links::new(wake),
            specials: Arc::default(),
            map: HashMap::new(),
            born: HashMap::new(),
            bytes: 0,
            tick: 0,
        }
    }
    /// One of our own pictures in the given size in physical pixels; `None` = ready in a moment.
    pub fn picture(&mut self, pic: Pic, px: u32) -> Option<egui::TextureHandle> {
        self.pictures.get(pic, px)
    }
    /// The same for the blue background of selected items.
    pub fn picture_on_selection(&mut self, pic: Pic, px: u32) -> Option<egui::TextureHandle> {
        self.pictures.outlined(pic, px)
    }
    /// 0..=1 while a thumbnail that has just arrived fades in.
    pub fn fade_in(&self, key: &ImageKey, ctx: &egui::Context) -> f32 {
        let time = ctx.global_style().animation_time;
        let Some(born) = self.born.get(key).filter(|_| time > 0.0) else {
            return 1.0;
        };
        let share = born.elapsed().as_secs_f32() / time;
        if share < 1.0 {
            ctx.request_repaint();
        }
        share.min(1.0)
    }
    /// What is drawn for a path of which only the name is known.
    pub fn pic_of(&self, path: &Path) -> Pic {
        if let Some(pic) = self.specials.get(&special_key(path)) {
            return *pic;
        }
        match path.extension() {
            Some(ext) => kinds::picture(&ext.to_string_lossy()),
            None => Pic::Folder,
        }
    }
    /// Our picture for a key, or `None` when the shell is to be asked.
    fn own(&mut self, key: &ImageKey) -> Option<(Pic, u32)> {
        Some(match key {
            ImageKey::Ext { ext, px } => (kinds::picture(ext), *px),
            ImageKey::Folder { px } => (Pic::Folder, *px),
            ImageKey::ThisPc { px } => (Pic::Computer, *px),
            ImageKey::Network { px } => (Pic::Network, *px),
            ImageKey::RecycleBin { px, full: true } => (Pic::RecycleFull, *px),
            ImageKey::RecycleBin { px, full: false } => (Pic::RecycleEmpty, *px),
            ImageKey::Item { path, px } => {
                let ext = path.extension().unwrap_or_default().to_string_lossy();
                if ext.eq_ignore_ascii_case("lnk") {
                    // Until the target is known, ours for a shortcut.
                    let target = self.links.get(path).unwrap_or(Target::Other(Pic::App));
                    return match target {
                        Target::Program => None,
                        Target::Other(pic) => Some((pic, *px)),
                    };
                }
                if kinds::has_own_icon(&ext) {
                    return None;
                }
                (self.pic_of(path), *px)
            }
            ImageKey::Thumb { .. } => return None,
        })
    }
    /// Texture if ready; otherwise requests it. `Some(None)` = known to have no image; `None` = still loading.
    pub fn get(&mut self, key: &ImageKey) -> Option<Option<egui::TextureHandle>> {
        if let ImageKey::Thumb { path, .. } = key {
            let ext = path.extension().unwrap_or_default();
            if !fx_shell::thumbnail::is_supported(&ext.to_string_lossy()) {
                return Some(None);
            }
        }
        if let Some((pic, px)) = self.own(key) {
            return self.pictures.get(pic, px).map(Some);
        }
        if let Some((tex, used)) = self.map.get_mut(key) {
            *used = self.tick;
            return Some(tex.clone());
        }
        self.loader.request(key.clone());
        None
    }
    /// The graphics device is gone, and all textures with it: load and prepare them again when they are drawn.
    pub fn forget_textures(&mut self) {
        self.pictures.forget();
        self.map.clear();
        self.bytes = 0;
    }
    pub fn clear_pending(&self) {
        self.loader.clear_pending();
    }
    pub(crate) fn pump(&mut self, ctx: &egui::Context) {
        self.tick += 1;
        self.pictures.begin_frame(ctx);
        self.links.poll();
        self.born.retain(|_, t| t.elapsed().as_millis() < 500);
        for (key, image) in self.loader.poll() {
            if matches!(key, ImageKey::Thumb { .. }) {
                self.born.insert(key.clone(), Instant::now());
            }
            let tex = image.map(|im| {
                let size = [im.width as usize, im.height as usize];
                let color = egui::ColorImage::from_rgba_premultiplied(size, &im.rgba);
                ctx.load_texture("shell", color, egui::TextureOptions::LINEAR)
            });
            self.bytes += cost(tex.as_ref());
            if let Some((old, _)) = self.map.insert(key, (tex, self.tick)) {
                self.bytes = self.bytes.saturating_sub(cost(old.as_ref()));
            }
        }
        if self.bytes > Self::BUDGET {
            self.evict();
        }
    }
    fn evict(&mut self) {
        let mut by_age: Vec<(u64, ImageKey, usize)> = self
            .map
            .iter()
            .filter(|(_, (_, used))| *used + 2 < self.tick)
            .map(|(k, (t, used))| (*used, k.clone(), cost(t.as_ref())))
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
    pub tags: chrome::TagStore,
    /// Result of an update that took place at this start, until it has been shown.
    pub update_notice: Option<fx_update::Notice>,
    /// Private state of each side.
    pub panes: panes::PanesState,
    pub chrome: chrome::ChromeState,
    next_id: u64,
}

/// What to open, and the first listing if it is under way already.
pub struct Startup {
    locations: Vec<Location>,
    second_panes: Vec<SecondPane>,
    /// Which of them comes to the front.
    active: usize,
    /// To be selected there.
    select: Option<PathBuf>,
    first: Option<panes::First>,
}

impl Startup {
    /// Before the window exists: creating it takes long enough to read a folder meanwhile.
    pub fn begin(settings: &Settings, args: &[std::ffi::OsString]) -> Self {
        let mut startup = Self::plan(settings, args);
        let front = startup.locations.get(startup.active);
        startup.first = front.and_then(|loc| panes::First::begin(settings, loc));
        startup
    }
    fn plan(settings: &Settings, args: &[std::ffi::OsString]) -> Self {
        let locations = chrome::initial_locations(settings, args);
        Self {
            active: chrome::initial_tab(settings, args, locations.len()),
            select: chrome::initial_selection(args),
            second_panes: chrome::initial_second_panes(settings, args, &locations),
            locations,
            first: None,
        }
    }
}

impl App {
    pub fn new(
        ctx: &egui::Context,
        settings: Settings,
        settings_file: Option<PathBuf>,
        hwnd: isize,
        args: Vec<std::ffi::OsString>,
    ) -> Self {
        let startup = Startup::plan(&settings, &args);
        Self::start(ctx, settings, settings_file, hwnd, startup)
    }

    pub fn start(
        ctx: &egui::Context,
        settings: Settings,
        settings_file: Option<PathBuf>,
        hwnd: isize,
        startup: Startup,
    ) -> Self {
        crate::native::keep_com_loaded();
        let wake = wake(ctx);
        let mut app = Self {
            ctx: ctx.clone(),
            hwnd,
            images: ImageCache::new(ctx, wake),
            panes: panes::PanesState::new(ctx, hwnd),
            chrome: chrome::ChromeState::new(ctx, &settings, settings_file.as_deref()),
            settings,
            tags: chrome::TagStore::new(settings_file.as_deref()),
            settings_file,
            tabs: Vec::new(),
            active_tab: 0,
            actions: Vec::new(),
            ops: Vec::new(),
            undo: UndoStack::default(),
            update_notice: None,
            next_id: 1,
        };
        app.panes.first = startup.first;
        for loc in startup.locations {
            let tab = app.make_tab(loc);
            app.tabs.push(tab);
        }
        if app.tabs.is_empty() {
            let tab = app.make_tab(Location::Home);
            app.tabs.push(tab);
        }
        for second in startup.second_panes {
            let pane = app.make_pane(second.location);
            let tab = &mut app.tabs[second.tab];
            tab.panes.insert(usize::from(!second.left), pane);
            tab.active = usize::from(second.left);
        }
        let split = app.settings.pane_split;
        app.panes.set_split(split);
        app.active_tab = startup.active.min(app.tabs.len() - 1);
        if let Some(file) = startup.select {
            app.push(Action::Reveal(file));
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
            unread: 0,
            searching: false,
            inner: panes::PaneInner::default(),
        };
        panes::set_tags(&mut pane, self.tags.now());
        panes::start_load(&self.ctx, &self.settings, &mut self.panes, &mut pane);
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
        self.tags.finish();
        // Less important, so it comes after the settings.
        chrome::remember_at_exit(self);
    }
}

pub fn wake(ctx: &egui::Context) -> Wake {
    let ctx = ctx.clone();
    Arc::new(move || ctx.request_repaint())
}
