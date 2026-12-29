//! "Open in Faster File Explorer" in the menu of Windows Explorer: what is set, and changing it.
use super::ops::{background, toast};
use super::pool;
use crate::state::App;
use fx_core::i18n::{msg, tr, tr_msg, trf};
use fx_shell::register::{self, Entry};
use std::time::{Duration, Instant};

const TEXT: &str = msg("Open in Faster File Explorer");
/// Asked for again if nobody has looked for this long; something else may have changed it.
const STALE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct State {
    now: Option<Entry>,
    busy: bool,
    seen: Option<Instant>,
}

/// The program was moved since the entry was made? Not worth delaying the first frames for.
pub fn repair_later() {
    pool::run(|| {
        std::thread::sleep(Duration::from_secs(5));
        if let Ok(exe) = std::env::current_exe() {
            register::repair(&exe);
        }
    });
}

/// `None`: not known yet, or being changed. To be called in every frame that shows it.
pub fn menu_entry(app: &mut App) -> Option<Entry> {
    let state = &mut app.panes.menu_entry;
    let looked = state.seen.replace(Instant::now());
    if !state.busy && looked.is_none_or(|t| t.elapsed() > STALE) {
        state.now = None;
        run(app, None);
    }
    let state = &app.panes.menu_entry;
    state.now.clone().filter(|_| !state.busy)
}

pub fn set_menu_entry(app: &mut App, on: bool) {
    run(app, Some(on));
}

fn run(app: &mut App, change: Option<bool>) {
    if app.hwnd == 0 {
        // Tests have nothing to do with the registry.
        let entry = if change == Some(true) {
            Entry::On
        } else {
            Entry::Off
        };
        app.panes.menu_entry.now = Some(entry);
        return;
    }
    app.panes.menu_entry.busy = true;
    background(app, move || {
        let exe = std::env::current_exe().map_err(|e| e.to_string());
        let result = exe
            .as_ref()
            .map_err(String::clone)
            .and_then(|exe| match change {
                None => Ok(()),
                Some(true) => register::add(exe, tr(TEXT)),
                Some(false) => register::remove(),
            });
        let now = exe.map_or(Entry::Off, |exe| register::entry(&exe));
        Some(Box::new(move |_, app| {
            let state = &mut app.panes.menu_entry;
            state.busy = false;
            state.now = Some(now);
            if let Err(e) = result {
                app.push(toast(trf(
                    "The menu of Windows Explorer could not be changed. {error}",
                    &[("error", &tr_msg(&e))],
                )));
            }
        }))
    });
}
