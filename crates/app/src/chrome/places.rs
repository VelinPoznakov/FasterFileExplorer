//! Cached lists of drives, special folders, recent files...: loaded by workers, read by the sidebar, start pages and palette.
use super::theme::SystemLook;
use super::worker::{Job, take};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use eframe::egui;
use fx_shell::places::{self, Drive, Place};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Folders that rarely change.
#[derive(Clone, Debug, Default)]
pub struct Folders {
    pub known: Vec<Place>,
    pub cloud: Vec<Place>,
    pub explorer_pins: Vec<Place>,
}

const SETTLE: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Places {
    pub folders: Folders,
    pub folders_loaded: bool,
    pub drives: Vec<Drive>,
    pub drives_loaded: bool,
    pub recent_files: Vec<PathBuf>,
    /// Items and bytes in the Recycle Bin.
    pub bin: (u64, u64),
    pub network: Option<Vec<Place>>,
    folders_job: Option<Job<Folders>>,
    drives_job: Option<Job<Vec<Drive>>>,
    recent_job: Option<Job<Vec<PathBuf>>>,
    bin_job: Option<Job<(u64, u64)>>,
    network_job: Option<Job<Vec<Place>>>,
    /// Asked for again while the previous request was still running.
    drives_again: bool,
    bin_again: bool,
    last_refresh: Option<Instant>,
    /// The lists were not there in time: show what there is.
    waited: bool,
    started: Option<Instant>,
}

impl Places {
    pub fn load_all(&mut self, ctx: &egui::Context) {
        self.started = Some(Instant::now());
        // A dead network drive can take very long.
        ctx.request_repaint_after(SETTLE);
        self.folders_job = Some(Job::spawn(ctx, "folders", |_| Folders {
            known: places::known_folders(),
            cloud: places::cloud_folders(),
            explorer_pins: places::explorer_pins(),
        }));
        self.refresh(ctx);
    }

    /// Drives (free space), Recycle Bin and recent files.
    pub fn refresh(&mut self, ctx: &egui::Context) {
        self.last_refresh = Some(Instant::now());
        self.refresh_drives(ctx);
        self.refresh_bin(ctx);
        if self.recent_job.is_none() {
            self.recent_job = Some(Job::spawn(ctx, "recent", |_| places::recent_files(24)));
        }
    }

    /// Refresh unless that has just happened (window activated, navigation...).
    pub fn refresh_if_old(&mut self, ctx: &egui::Context, age: Duration) {
        if self.last_refresh.is_none_or(|t| t.elapsed() > age) {
            self.refresh(ctx);
        }
    }

    pub fn refresh_drives(&mut self, ctx: &egui::Context) {
        if self.drives_job.is_some() {
            self.drives_again = true;
        } else {
            self.drives_job = Some(Job::spawn(ctx, "drives", |_| places::drives()));
        }
    }

    pub fn refresh_bin(&mut self, ctx: &egui::Context) {
        if self.bin_job.is_some() {
            self.bin_again = true;
        } else {
            self.bin_job = Some(Job::spawn(ctx, "bin", |_| places::recycle_bin_info()));
        }
    }

    pub fn refresh_network(&mut self, ctx: &egui::Context) {
        if self.network_job.is_none() {
            self.network_job = Some(Job::spawn(ctx, "network", |_| places::network_places()));
        }
    }

    pub fn network_loading(&self) -> bool {
        self.network_job.is_some()
    }

    /// Returns true when the special folders have just arrived.
    pub fn pump(&mut self, ctx: &egui::Context) -> bool {
        self.waited |= self.started.is_some_and(|t| t.elapsed() >= SETTLE);
        if let Some(d) = take(&mut self.drives_job) {
            self.drives = d;
            self.drives_loaded = true;
            if std::mem::take(&mut self.drives_again) {
                self.refresh_drives(ctx);
            }
        }
        if let Some(b) = take(&mut self.bin_job) {
            self.bin = b;
            if std::mem::take(&mut self.bin_again) {
                self.refresh_bin(ctx);
            }
        }
        if let Some(r) = take(&mut self.recent_job) {
            self.recent_files = r;
        }
        if let Some(n) = take(&mut self.network_job) {
            self.network = Some(n);
        }
        if let Some(f) = take(&mut self.folders_job) {
            self.folders = f;
            self.folders_loaded = true;
            return true;
        }
        false
    }

    /// Special folders and drives are known (or late). Until then the places that depend on them stay empty, so that nothing
    /// moves under the pointer when they arrive.
    pub fn settled(&self) -> bool {
        self.waited || (self.folders_loaded && self.drives_loaded)
    }

    /// The drive a folder lives on.
    pub fn drive_of(&self, path: &std::path::Path) -> Option<&Drive> {
        self.drives
            .iter()
            .find(|d| fx_core::location::is_same_or_inside(path, &d.root))
    }
}

/// Share of a drive in use, 0..=1; `None` without a medium.
pub fn used_share(d: &Drive) -> Option<f32> {
    (d.total > 0).then(|| 1.0 - (d.free.min(d.total) as f64 / d.total as f64) as f32)
}

pub enum Change {
    Drives,
    Look(SystemLook),
}

/// Watches things Windows offers no simple notification for, on a sleeping thread that wakes the UI only on a change.
pub struct Monitor {
    pub changes: Receiver<Change>,
    pub ctx: egui::Context,
    /// Dropping it ends the thread.
    _stop: Sender<()>,
}

impl Monitor {
    pub fn start(ctx: &egui::Context, mut look: SystemLook) -> Self {
        let (tx, changes) = unbounded();
        let (stop, stopped) = bounded::<()>(0);
        let handle = ctx.clone();
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("chrome-monitor".into())
            .spawn(move || {
                let mut mask = places::drive_mask();
                while matches!(
                    stopped.recv_timeout(Duration::from_secs(2)),
                    Err(RecvTimeoutError::Timeout)
                ) {
                    let mut changed = false;
                    let now = places::drive_mask();
                    if now != mask {
                        mask = now;
                        changed = tx.send(Change::Drives).is_ok();
                    }
                    let now = SystemLook::read();
                    if now != look {
                        look = now;
                        changed |= tx.send(Change::Look(now)).is_ok();
                    }
                    if changed {
                        ctx.request_repaint();
                    }
                }
            });
        Self {
            changes,
            ctx: handle,
            _stop: stop,
        }
    }
}
