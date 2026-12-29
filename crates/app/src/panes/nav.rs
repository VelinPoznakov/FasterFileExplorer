//! Moving a pane between locations.
use super::{initial_view, merge, sync};
use crate::state::{App, Pane, Tab};
use eframe::egui;
use fx_core::Location;
use fx_core::location::same_path;
use std::path::{Path, PathBuf};

/// Folder whose items a location shows (if they share one), and whether they live inside an archive.
pub fn source_of(loc: &Location) -> (Option<PathBuf>, bool) {
    (
        loc.folder().map(Path::to_path_buf),
        matches!(loc, Location::Archive { .. }),
    )
}

pub fn find(app: &mut App, id: u64) -> Option<&mut Pane> {
    find_in(&mut app.tabs, id)
}

pub fn find_in(tabs: &mut [Tab], id: u64) -> Option<&mut Pane> {
    tabs.iter_mut()
        .flat_map(|t| &mut t.panes)
        .find(|p| p.id == id)
}

pub fn same_location(a: &Location, b: &Location) -> bool {
    match (a, b) {
        (Location::Folder(a), Location::Folder(b)) => same_path(a, b),
        _ => a == b,
    }
}

fn enter(ctx: &egui::Context, app: &mut App, id: u64) {
    app.images.clear_pending();
    app.panes.sizes.forget_requests();
    if let Some(pane) = find_in(&mut app.tabs, id) {
        pane.folder_view = initial_view(&app.settings, pane.history.current());
        pane.filter.clear();
        pane.inner.kept = None;
        sync::start_load(ctx, &app.settings, pane);
    }
}

/// Go somewhere new. Going to where we are is a refresh.
pub fn navigate(ctx: &egui::Context, app: &mut App, id: u64, loc: Location) {
    let Some(pane) = find(app, id) else { return };
    if same_location(pane.location(), &loc) {
        refresh(ctx, app, id);
        return;
    }
    sync::remember_place(pane);
    let up_from = child_towards(&loc, pane.location());
    pane.history.push(loc);
    pane.inner.select_after = None;
    pane.inner.restore = up_from.map(|name| {
        let known = pane
            .inner
            .places
            .iter()
            .find(|(l, _)| same_location(l, pane.history.current()));
        super::Place {
            offset: known.map_or((0.0, 0.0), |(_, p)| p.offset),
            focus: Some(name),
        }
    });
    enter(ctx, app, id);
}

/// Change the location without adding a step to the history.
pub fn replace(ctx: &egui::Context, app: &mut App, id: u64, loc: Location) {
    let Some(pane) = find(app, id) else { return };
    pane.inner.restore = None;
    if pane.history.can_back() {
        pane.history.back();
        // `push` drops the entry being replaced; it does nothing if we came from the very same place.
        pane.history.push(loc);
    } else {
        pane.history = fx_core::history::History::new(loc);
    }
    enter(ctx, app, id);
}

pub fn back(ctx: &egui::Context, app: &mut App, id: u64, delta: isize) {
    let Some(pane) = find(app, id) else { return };
    sync::remember_place(pane);
    if delta == 0 || pane.history.go(delta).is_none() {
        return;
    }
    let loc = pane.history.current().clone();
    pane.inner.select_after = None;
    pane.inner.restore = pane
        .inner
        .places
        .iter()
        .find(|(l, _)| same_location(l, &loc))
        .map(|(_, p)| p.clone());
    enter(ctx, app, id);
}

pub fn up(ctx: &egui::Context, app: &mut App, id: u64) {
    if let Some(parent) = find(app, id).and_then(|p| p.location().parent()) {
        navigate(ctx, app, id, parent);
    }
}

pub fn refresh(ctx: &egui::Context, app: &mut App, id: u64) {
    app.panes.sizes.clear();
    if let Some(pane) = find_in(&mut app.tabs, id) {
        sync::refresh(ctx, &app.settings, pane);
    }
}

/// Name of the item in `to` through which `from` is reached, if `from` lies below `to`.
fn child_towards(to: &Location, from: &Location) -> Option<std::ffi::OsString> {
    let below = |to: &Path, from: &Path| {
        let mut parts = from.components();
        for want in to.components() {
            let have = parts.next()?;
            if merge::key(have.as_os_str()) != merge::key(want.as_os_str()) {
                return None;
            }
        }
        parts.next().map(|c| merge::key(c.as_os_str()))
    };
    match (to, from) {
        (Location::Folder(to), Location::Folder(from)) => below(to, from),
        (Location::Folder(to), Location::Archive { zip, .. }) => below(to, zip),
        (
            Location::Archive { zip: a, inner: to },
            Location::Archive {
                zip: b,
                inner: from,
            },
        ) if a == b => {
            let rest = if to.is_empty() {
                from.as_str()
            } else {
                from.strip_prefix(to.as_str())?.strip_prefix('/')?
            };
            let first = rest.split('/').next().filter(|s| !s.is_empty())?;
            Some(merge::key(first.as_ref()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_on_the_way_up() {
        let f = |s: &str| Location::Folder(s.into());
        let a = |i: &str| Location::Archive {
            zip: r"C:\x\a.zip".into(),
            inner: i.into(),
        };
        assert_eq!(
            child_towards(&f(r"C:\"), &f(r"c:\Users\me")),
            Some("USERS".into())
        );
        assert_eq!(child_towards(&f(r"C:\Users"), &f(r"C:\Windows")), None);
        assert_eq!(child_towards(&f(r"C:\Users"), &f(r"C:\Users")), None);
        assert_eq!(child_towards(&f(r"C:\x"), &a("b")), Some("A.ZIP".into()));
        assert_eq!(child_towards(&a(""), &a("b/c")), Some("B".into()));
        assert_eq!(child_towards(&a("b"), &a("b/c/d")), Some("C".into()));
        assert_eq!(child_towards(&a("b"), &a("bc")), None);
    }
}
