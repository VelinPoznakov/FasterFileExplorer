use crate::state::Pane;
use fx_core::Entry;
use fx_core::text::fold_search;
use fx_core::view::ViewModel;
use fx_fs::watch::DirWatcher;

/// Freeing a list with 100k names takes milliseconds: not on the UI thread.
fn drop_later<T: Send + 'static>(value: T) {
    worker("free", move || drop(value));
}

/// Run blocking work on a thread of its own. The rayon pool is reserved for sorting: there, one dead network drive would
/// hold up everything. When no thread can be started, `work` is dropped, which its receiver notices.
pub fn worker(name: &str, work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(work);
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

pub fn drop_entries(entries: std::sync::Arc<Vec<Entry>>) {
    if entries.len() > 2000 {
        drop_later(entries);
    }
}

/// View position of an entry.
pub fn pos_of(view: &ViewModel, idx: u32) -> Option<u32> {
    view.order.iter().position(|&i| i == idx).map(|p| p as u32)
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
