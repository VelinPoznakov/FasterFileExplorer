//! Switches the index for searches on and off.
use fx_core::settings::Settings;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Not set in tests, which have no business in the folders of the user.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// At the start of the program.
pub fn begin(settings: &Settings) {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let Some(local) = local.filter(|p| cfg!(windows) && p.is_absolute()) else {
        return;
    };
    let _ = DIR.set(local.join("FasterFileExplorer").join("index"));
    // Whoever has switched it off must not get it back because the settings cannot be read.
    if !settings.origin.is_unread() {
        apply(settings);
    }
}

pub(super) fn changed(settings: &Settings, before: &Settings) {
    if settings.search_index != before.search_index {
        apply(settings);
    }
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
