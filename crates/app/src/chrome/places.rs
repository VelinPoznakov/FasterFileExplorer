//! Cached lists of drives, special folders, recent files...: loaded by workers, read by the sidebar, start pages and palette.
use super::remember::Remembered;
use super::theme::SystemLook;
use super::worker::{Job, take};
use crate::pictures::Pic;
use crate::state::{Specials, special_key};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded, unbounded};
use eframe::egui;
use fx_core::Location;
use fx_core::location::same_path;
use fx_shell::places::{self, Drive, Place};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Special folders and everything else that rarely changes.
#[derive(Clone, Debug, Default)]
pub struct Folders {
    pub known: Vec<Place>,
    pub cloud: Vec<Place>,
    pub explorer_pins: Vec<Place>,
}

/// How long a start without remembered lists waits for them.
const SETTLE: Duration = Duration::from_secs(3);
/// The start itself comes first: remembered lists are checked this long after the first frame.
const CHECK_AFTER: Duration = Duration::from_millis(1500);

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
    /// The lists come from the last run and are to be checked at this time.
    check_at: Option<Instant>,
    /// Look for the folders pinned in Explorer as well; slow, and needed at the very first start only.
    want_pins: bool,
    /// Recent files are shown on the Home page only.
    want_recent: bool,
    /// Something arrived since `take_changed`.
    changed: bool,
    version: u32,
}

impl Places {
    /// `known`: what the last run left behind. It is shown at once and checked later.
    pub fn new(known: Option<Remembered>, want_pins: bool) -> Self {
        let mut p = Self {
            want_pins,
            version: 1,
            ..Self::default()
        };
        if let Some(r) = known {
            p.folders.known = r.known;
            p.folders.cloud = r.cloud;
            p.drives = r.drives;
            p.bin = r.bin;
            (p.folders_loaded, p.drives_loaded) = (true, true);
        }
        p
    }

    /// First frame: look everything up now, or plan it when there are remembered lists.
    fn start(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.started = Some(now);
        if self.folders_loaded {
            self.check_at = Some(now + CHECK_AFTER);
        } else {
            // A dead network drive can take very long.
            ctx.request_repaint_after(SETTLE);
            self.look_up(ctx);
        }
    }

    fn look_up(&mut self, ctx: &egui::Context) {
        self.check_at = None;
        let pins = std::mem::take(&mut self.want_pins);
        self.folders_job = Some(Job::spawn(ctx, "folders", move |_| Folders {
            known: places::known_folders(),
            cloud: places::cloud_folders(),
            explorer_pins: if pins {
                places::explorer_pins()
            } else {
                Vec::new()
            },
        }));
        self.refresh(ctx);
    }

    /// Drives (free space), Recycle Bin and, once they have been asked for, recent files.
    pub fn refresh(&mut self, ctx: &egui::Context) {
        self.last_refresh = Some(Instant::now());
        self.refresh_drives(ctx);
        self.refresh_bin(ctx);
        if self.want_recent {
            self.load_recent(ctx);
        }
    }

    fn load_recent(&mut self, ctx: &egui::Context) {
        if self.recent_job.is_none() {
            self.recent_job = Some(Job::spawn(ctx, "recent", |_| places::recent_files(24)));
        }
    }

    /// The Home page is on screen.
    pub fn show_recent(&mut self, ctx: &egui::Context) {
        if !std::mem::replace(&mut self.want_recent, true) {
            self.load_recent(ctx);
        }
    }

    /// True once after all running look-ups have finished with a new result.
    pub fn take_changed(&mut self) -> bool {
        let busy =
            self.folders_job.is_some() || self.drives_job.is_some() || self.bin_job.is_some();
        !busy && std::mem::take(&mut self.changed)
    }

    /// Changes whenever folders or drives do.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Our pictures for everything that is not a plain folder.
    pub fn pictures(&self) -> Specials {
        // In the order of `fx_shell::places::known_folders`, which leaves out what does not exist.
        const KNOWN: [(Pic, &str); 6] = [
            (Pic::Desktop, "desktop"),
            (Pic::Downloads, "downloads"),
            (Pic::Documents, "documents"),
            (Pic::Pictures, "pictures"),
            (Pic::Music, "music"),
            (Pic::Videos, "videos"),
        ];
        let known = &self.folders.known;
        let known = known.iter().enumerate().map(|(i, place)| {
            let key = special_key(&place.path);
            // The names on disk are English in every language, unless somebody has moved the folder.
            let by_name = KNOWN.iter().find(|(_, name)| key.ends_with(name));
            let by_place = KNOWN.get(i).filter(|_| known.len() == KNOWN.len());
            let pic = by_place.or(by_name).map_or(Pic::Folder, |(pic, _)| *pic);
            (key, pic)
        });
        let cloud = self.folders.cloud.iter();
        let cloud = cloud.map(|p| (special_key(&p.path), Pic::Cloud));
        let drives = self
            .drives
            .iter()
            .map(|d| (special_key(&d.root), drive_picture(d.kind)));
        cloud.chain(known).chain(drives).collect()
    }

    pub fn remembered(&self) -> Option<Remembered> {
        let known = self.folders_loaded && self.drives_loaded;
        known.then(|| Remembered::new(&self.folders, &self.drives, self.bin))
    }

    /// Refresh unless that has just happened (window activated, navigation...).
    pub fn refresh_if_old(&mut self, ctx: &egui::Context, age: Duration) {
        // Shortly after the start everything is checked anyway.
        let planned = self.check_at.is_some();
        if !planned && self.last_refresh.is_none_or(|t| t.elapsed() > age) {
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
        match self.started {
            None => self.start(ctx),
            Some(t) => self.waited |= t.elapsed() >= SETTLE,
        }
        if let Some(at) = self.check_at {
            let left = at.saturating_duration_since(Instant::now());
            if left.is_zero() {
                self.look_up(ctx);
            } else {
                ctx.request_repaint_after(left);
            }
        }
        if let Some(d) = take(&mut self.drives_job) {
            self.drives = keep_known(&self.drives, d);
            self.version += 1;
            self.changed = true;
            self.drives_loaded = true;
            if std::mem::take(&mut self.drives_again) {
                self.refresh_drives(ctx);
            }
        }
        if let Some(b) = take(&mut self.bin_job) {
            self.bin = b;
            self.changed = true;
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
            self.version += 1;
            self.changed = true;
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

    /// Name of a location on the screen: that of a drive as in the sidebar, "Data (D:)".
    pub fn name_of(&self, loc: &Location) -> String {
        // Asked for every part of the address in every frame, and comparing paths is not free.
        let root = loc.folder().filter(|p| p.parent().is_none());
        let drive = root.and_then(|p| self.drives.iter().find(|d| same_path(p, &d.root)));
        drive.map_or_else(|| loc.title(), |d| d.name.clone())
    }

    /// The drive a folder lives on.
    pub fn drive_of(&self, path: &std::path::Path) -> Option<&Drive> {
        let around = |d: &&Drive| fx_core::location::is_same_or_inside(path, &d.root);
        // On macOS, all others lie in the folders of the first one.
        self.drives
            .iter()
            .filter(around)
            .max_by_key(|d| d.root.as_os_str().len())
    }

    /// Whether emptying the Recycle Bin can be offered. macOS does not tell in advance what is in it.
    pub fn bin_may_be_full(&self) -> bool {
        !cfg!(windows) || self.bin.0 > 0
    }
}

/// A local disk that did not answer in time (it may be spinning up) keeps its name and sizes.
fn keep_known(old: &[Drive], mut new: Vec<Drive>) -> Vec<Drive> {
    for d in new
        .iter_mut()
        .filter(|d| d.kind == places::DriveKind::Fixed && d.total == 0)
    {
        if let Some(known) = old.iter().find(|o| o.root == d.root && o.kind == d.kind) {
            *d = known.clone();
        }
    }
    new
}

fn drive_picture(kind: places::DriveKind) -> Pic {
    use places::DriveKind::*;
    match kind {
        Removable => Pic::DriveUsb,
        Network => Pic::Server,
        Optical => Pic::Disk,
        Fixed | RamDisk | Unknown => Pic::Drive,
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

#[cfg(test)]
mod tests {
    use super::*;
    use fx_shell::places::DriveKind;

    /// The volumes of a Mac are folders of the first one.
    #[cfg(not(windows))]
    #[test]
    fn the_innermost_drive() {
        let drive = |root: &str, ejectable| Drive {
            root: root.into(),
            name: root.into(),
            kind: DriveKind::Fixed,
            file_system: String::new(),
            total: 1,
            free: 0,
            ejectable,
        };
        let places = Places {
            drives: vec![drive("/", false), drive("/Volumes/Stick", true)],
            ..Places::default()
        };
        let of = |path: &str| places.drive_of(path.as_ref()).unwrap().ejectable;
        assert!(of("/Volumes/Stick/folder") && of("/Volumes/Stick"));
        assert!(!of("/Users") && !of("/Volumes") && !of("/Volumes/Stick 2"));
    }

    #[test]
    fn silent_local_disks_keep_their_facts() {
        let drive = |root: &str, kind, total| Drive {
            root: root.into(),
            name: format!("{root}{total}"),
            kind,
            file_system: String::new(),
            total,
            free: 0,
            ejectable: false,
        };
        let (fixed, usb) = (DriveKind::Fixed, DriveKind::Removable);
        let old = [drive("C:\\", fixed, 9), drive("E:\\", usb, 9)];
        let new = vec![
            drive("C:\\", fixed, 0),
            drive("E:\\", usb, 0),
            drive("F:\\", fixed, 0),
        ];
        let kept = keep_known(&old, new);
        assert_eq!(kept.iter().map(|d| d.total).collect::<Vec<_>>(), [9, 0, 0]);
    }
}
