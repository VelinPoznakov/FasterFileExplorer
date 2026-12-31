//! Switches the indexes for searches on and off: the one of names, and the one of the contents of some folders.
use fx_core::settings::Settings;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Not set in tests, which have no business in the folders of the user.
static DIR: OnceLock<PathBuf> = OnceLock::new();
static CONTENT_DIR: OnceLock<PathBuf> = OnceLock::new();
/// The start of the app comes first.
const FIRST: Duration = Duration::from_secs(15);

/// At the start of the program.
pub fn begin(settings: &Settings) {
    #[cfg(windows)]
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let local = std::env::home_dir().map(|h| h.join("Library/Application Support"));
    let Some(local) = local.filter(|p| p.is_absolute()) else {
        return;
    };
    let ours = local.join("FasterFileExplorer");
    if cfg!(windows) {
        let _ = DIR.set(ours.join("index"));
    }
    let _ = CONTENT_DIR.set(ours.join("content-index"));
    // Whoever has switched it off must not get it back because the settings cannot be read.
    if !settings.origin.is_unread() {
        apply(settings);
        apply_content(settings, None, FIRST);
    }
}

pub(super) fn changed(settings: &Settings, before: &Settings) {
    if settings.search_index != before.search_index {
        apply(settings);
    }
    if folders(settings) != folders(before) {
        apply_content(settings, Some(before), Duration::ZERO);
    }
}

/// Whose contents are to be indexed.
fn folders(settings: &Settings) -> &[PathBuf] {
    match settings.content_index {
        true => &settings.content_folders,
        false => &[],
    }
}

/// `before`: what this window had until now, or nothing at the start of the program.
fn apply_content(settings: &Settings, before: Option<&Settings>, first: Duration) {
    /// What has not been applied yet.
    struct Wanted {
        before: Option<Vec<PathBuf>>,
        is_on: bool,
        folders: Vec<PathBuf>,
    }
    static WANTED: Mutex<Option<Wanted>> = Mutex::new(None);
    static TURN: Mutex<()> = Mutex::new(());
    let Some(dir) = CONTENT_DIR.get() else { return };
    {
        let mut wanted = WANTED.lock();
        let before = match wanted.take() {
            // Two changes become one.
            Some(earlier) => earlier.before,
            None => before.map(|b| folders(b).to_vec()),
        };
        *wanted = Some(Wanted {
            before,
            is_on: settings.content_index,
            folders: folders(settings).to_vec(),
        });
    }
    let _ = std::thread::Builder::new()
        .name("fx-index-switch".into())
        .spawn(move || {
            // One after the other, in whichever order they get here.
            let _turn = TURN.lock();
            let Some(wanted) = WANTED.lock().take() else {
                return;
            };
            let folders = wanted.folders;
            fx_fs::content_index::stop();
            if wanted.is_on {
                fx_fs::content_index::choose(dir, wanted.before.as_deref(), &folders);
            } else {
                // Also what other windows have added.
                fx_fs::content_index::forget(dir);
            }
            if !folders.is_empty() {
                // Settings and indexes change all the time.
                let ours = dir.parent().map(PathBuf::from);
                let settings = crate::settings_file().and_then(|f| Some(f.parent()?.into()));
                let own = ours.into_iter().chain(settings).collect();
                fx_fs::content_index::start(dir.clone(), folders, own, first);
            }
        });
}

fn apply(settings: &Settings) {
    static WANTED: AtomicBool = AtomicBool::new(false);
    static TURN: Mutex<()> = Mutex::new(());
    let Some(dir) = DIR.get() else { return };
    WANTED.store(settings.search_index, Ordering::Release);
    // Ending it can take a moment. If there is no thread, the next start does it.
    let _ = std::thread::Builder::new()
        .name("fx-index-switch".into())
        .spawn(|| {
            // One after the other, so that the last one finds what is wanted in the end.
            let _turn = TURN.lock();
            if WANTED.load(Ordering::Acquire) {
                fx_fs::index::start(dir.clone());
            } else {
                fx_fs::index::stop();
                fx_fs::index::forget(dir);
            }
        });
}
