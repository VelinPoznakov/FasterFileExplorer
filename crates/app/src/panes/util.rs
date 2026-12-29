use super::{merge, pool};
use crate::state::Pane;
use eframe::egui;
use fx_core::Entry;
use fx_core::ops::Wake;
use fx_core::text::fold_search;
use fx_core::view::ViewModel;
use fx_fs::watch::DirWatcher;
use std::collections::{HashMap, HashSet};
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

/// The entries with these names. Where the exact name is missing, one that differs only in case will do, provided that
/// there is no other like it.
pub fn find_names<'a>(entries: &[Entry], names: &'a HashSet<OsString>) -> Vec<(u32, &'a OsString)> {
    let mut found: Vec<(u32, &OsString)> = (0u32..)
        .zip(entries)
        .filter_map(|(i, e)| {
            // For a few names, comparing beats hashing the names of a big folder.
            let name = match names.len() {
                0..=8 => names.iter().find(|n| *n == e.os_name()),
                _ => names.get(e.os_name()),
            };
            Some((i, name?))
        })
        .collect();
    if found.len() < names.len() {
        let exact: HashSet<&OsString> = found.iter().map(|(_, name)| *name).collect();
        let missing: HashMap<OsString, &OsString> = names
            .iter()
            .filter(|n| !exact.contains(*n))
            .map(|n| (merge::key(n), n))
            .collect();
        let mut alike: HashMap<&OsString, Vec<u32>> = HashMap::new();
        for (i, e) in (0u32..).zip(entries) {
            // Most entries are ruled out by their length, without building a key.
            let possible = missing.len() > 8
                || missing
                    .keys()
                    .any(|k| k.len().abs_diff(e.os_name().len()) <= 4);
            if possible && let Some(name) = missing.get(&merge::key(e.os_name())) {
                alike.entry(name).or_default().push(i);
            }
        }
        found.extend(
            alike
                .into_iter()
                .filter(|(_, at)| at.len() == 1)
                .map(|(name, at)| (at[0], name)),
        );
    }
    found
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
    fn names_are_found_exactly_first() {
        let entries = |names: &[&str]| -> Vec<Entry> {
            names
                .iter()
                .map(|n| Entry::new(n.as_ref(), 0, 0, 0, 0))
                .collect()
        };
        let find = |all: &[&str], wanted: &str| -> Vec<u32> {
            let wanted = HashSet::from([OsString::from(wanted)]);
            find_names(&entries(all), &wanted)
                .into_iter()
                .map(|(i, _)| i)
                .collect()
        };
        assert_eq!(find(&["a.txt", "A.txt"], "A.txt"), [1]);
        assert_eq!(find(&["b", "Readme"], "README"), [1], "typed by hand");
        assert_eq!(
            find(&["a.txt", "A.txt"], "a.TXT"),
            Vec::<u32>::new(),
            "which one?"
        );
    }

    #[test]
    fn prefixes_ignore_case() {
        assert!(starts_with("Ärger", "är"));
        assert!(starts_with("abc", ""));
        assert!(!starts_with("a", "ab"));
    }
}
