use super::{merge, pool};
use crate::state::Pane;
use eframe::egui;
use fx_core::Entry;
use fx_core::ops::Wake;
use fx_core::text::{fold_search, same_name};
use fx_core::view::ViewModel;
use fx_fs::watch::DirWatcher;
use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Freeing a list with 100k names takes milliseconds: not on the UI thread.
fn drop_later<T: Send + 'static>(value: T) {
    pool::run(move || drop(value));
}

/// Repaints at most some 30 times per second, however often it is called.
pub fn paced_wake(ctx: &egui::Context) -> Wake {
    let ctx = ctx.clone();
    Arc::new(move || ctx.request_repaint_after(Duration::from_millis(33)))
}

/// Does nothing while the pane is not on screen.
pub fn pane_wake(ctx: &egui::Context, hidden: &Arc<AtomicBool>) -> Wake {
    let (ctx, hidden) = (ctx.clone(), hidden.clone());
    Arc::new(move || {
        if !hidden.load(Ordering::Relaxed) {
            ctx.request_repaint();
        }
    })
}

/// Dropping a watcher can wait for a dead network drive: also not on the UI thread.
#[derive(Default)]
pub struct Watched(pub Option<DirWatcher>);

impl Drop for Watched {
    fn drop(&mut self) {
        if let Some(watcher) = self.0.take() {
            drop_later(watcher);
        }
    }
}

pub fn drop_entries(entries: Arc<Vec<Entry>>) {
    if entries.len() > 2000 {
        drop_later(entries);
    }
}

/// View position of an entry.
pub fn pos_of(view: &ViewModel, idx: u32) -> Option<u32> {
    view.order.iter().position(|&i| i == idx).map(|p| p as u32)
}

/// Indices of the entries with these names (`merge::key`s).
pub fn find_names(entries: &[Entry], keys: &HashSet<OsString>) -> Vec<u32> {
    // For a few names, comparing beats building the key of every entry in a big folder.
    let few: Option<Vec<&str>> = if keys.len() <= 8 {
        keys.iter().map(|k| k.to_str()).collect()
    } else {
        None
    };
    let wanted = |e: &Entry| match &few {
        Some(few) => few.iter().any(|k| same_name(&e.name, k)),
        None => keys.contains(&merge::key(e.os_name())),
    };
    (0u32..)
        .zip(entries)
        .filter(|(_, e)| wanted(e))
        .map(|(i, _)| i)
        .collect()
}

/// Must be called after every change of `pane.selection` or `pane.entries`.
pub fn recount(pane: &mut Pane) {
    let entries = &pane.entries;
    let size = |i: u32| {
        entries
            .get(i as usize)
            .filter(|e| !e.is_dir())
            .map_or(0, |e| e.size)
    };
    pane.selected_bytes = pane.selection.iter().map(size).sum();
}

/// Case-insensitive prefix test without allocating. `prefix` must come from `search_key`.
pub fn starts_with(name: &str, prefix: &str) -> bool {
    let mut name = name.chars().map(fold_search);
    prefix.chars().all(|p| name.next() == Some(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_ignore_case() {
        assert!(starts_with("Ärger", "är"));
        assert!(starts_with("abc", ""));
        assert!(!starts_with("a", "ab"));
    }
}
