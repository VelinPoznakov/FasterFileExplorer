//! Execution of the actions that belong to the panes.
use super::layout::Layout;
use super::loader::is_server;
use super::ops::{self, Kind, OpInner, background, toast, try_in_background};
use super::pool;
use super::transfer::{self, Transfer, archive_selection, label_for, target_folder, what};
use super::util::{pos_of, recount};
use super::{PanesState, Then, details, input, merge, nav, rename, sync, temps, undoing};
use crate::state::{App, LoadState, Pane};
use crate::{Action, chrome};
use eframe::egui;
use fx_core::entry::ATTR_HIDDEN;
use fx_core::i18n::{tr, tr_msg, trf, trn};
use fx_core::location::is_archive;
use fx_core::ops::{OpRecord, OpRequest};
use fx_core::rename::unique_name;
use fx_core::settings::Settings;
use fx_core::text::LINE_END;
use fx_core::view::Column;
use fx_core::{Entry, Location};
use fx_shell::drag::DropAction;
use fx_shell::{clipboard, launch};
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf};

/// Opening more items than this at once is almost certainly a mistake.
const MAX_OPEN: usize = 15;

pub fn handle(ctx: &egui::Context, app: &mut App, action: Action) -> Option<Action> {
    let id = app.pane().id;
    let pane = app.pane_mut();
    // Everything is selected, but not everything is there yet. What happens concerns the items listed at this moment.
    let growing = pane.inner.all && pane.inner.load.is_some() && uses_selection(&action);
    if growing && pane.selection.is_empty() {
        app.push(Action::Toast {
            text: tr("The list is still being read, and there is nothing in it yet. Try again in a moment.").into(),
            error: false,
        });
        return None;
    }
    // What a menu, a dialog or this action is about must stay what it is.
    let menu = matches!(
        action,
        Action::ContextMenu { .. } | Action::NativeMenu { .. } | Action::ShowPalette
    );
    if menu || uses_selection(&action) || matches!(action, Action::SetFilter(_)) {
        pane.inner.user_moved();
        // Used now; items that arrive later are not meant any more.
        pane.inner.all &= !uses_selection(&action);
    }
    if growing && partial(app, &action) {
        return None;
    }
    match action {
        Action::Navigate(loc) => nav::navigate(ctx, app, id, loc),
        Action::NavigateNewTab(loc, activate) => new_tab(app, loc, activate),
        Action::Reveal(path) => reveal(ctx, app, id, &path),
        Action::Back => nav::back(ctx, app, id, -1),
        Action::Forward => nav::back(ctx, app, id, 1),
        Action::HistoryJump(delta) => nav::back(ctx, app, id, delta),
        Action::Up => nav::up(ctx, app, id),
        Action::Refresh => nav::refresh(ctx, app, id),
        Action::OpenSelection => open_selection(ctx, app),
        Action::OpenPath(path) => open_path(app, id, path),
        Action::OpenSelectionNewTab => open_in_tabs(app),
        Action::OpenWith if cfg!(windows) => with_one(app, launch::open_with),
        Action::OpenWith => {
            if let Some(path) = the_one(app) {
                chrome::show_open_with(app, path);
            }
        }
        Action::RunAsAdmin => with_one(app, launch::run_as_admin),
        Action::OpenTerminal => open_terminal(app),
        Action::Properties => properties(app),
        Action::Cut => transfer::copy(app, true),
        Action::CutConfirmed(paths) => transfer::cut(app, &paths),
        Action::ShowKept(dir) => {
            temps::acknowledge(&dir);
            new_tab(app, Location::Folder(dir), true);
        }
        Action::Copy => transfer::copy(app, false),
        Action::Paste => transfer::paste(app),
        Action::PasteShortcut => transfer::paste_shortcut(app),
        Action::CopyPath => copy_path(app),
        Action::CopyTo(dest) => send_to(app, dest, Transfer::Copy),
        Action::MoveTo(dest) => send_to(app, dest, Transfer::Move { cut: None }),
        // Pseudo targets such as the Recycle Bin have been translated by chrome before.
        Action::Drop { dest, .. } if !dest.is_absolute() => {}
        Action::Drop {
            paths,
            dest,
            action,
        } => match action {
            DropAction::Copy => transfer::transfer(app, paths, dest, Transfer::Copy),
            DropAction::Move => transfer::transfer(app, paths, dest, Transfer::Move { cut: None }),
            DropAction::Link => transfer::link(app, paths, dest),
            DropAction::None => {}
        },
        Action::Duplicate => duplicate(app),
        Action::Delete => delete(app, false),
        Action::DeletePermanently => delete(app, true),
        Action::DeleteConfirmed { paths, permanent } => run_delete(app, paths, permanent),
        Action::NewFolder => create(app, tr("New folder"), true),
        Action::NewFile(name) => create(app, &name, false),
        Action::CreateShortcut => create_shortcut(app),
        Action::Rename => return start_rename(app),
        Action::CompressToZip => compress(app),
        Action::ExtractAll => extract_all(app),
        Action::RestoreSelection => restore(app, false),
        Action::RestoreAll => restore(app, true),
        Action::EmptyRecycleBinConfirmed => {
            let label = tr("Empty Recycle Bin").to_owned();
            let then: ops::Finish = Box::new(|app, outcome| {
                if outcome.errors.is_empty() && !outcome.aborted {
                    app.undo.bin_emptied(tr("Empty Recycle Bin").into());
                    app.tags.bin_emptied();
                }
            });
            let inner = OpInner {
                then: Some(then),
                ..Default::default()
            };
            ops::start(app, label, OpRequest::EmptyRecycleBin, inner);
        }
        Action::Undo => undoing::request(app, false, None),
        Action::UndoOperation(id) => undoing::request(app, false, Some(id)),
        Action::UndoConfirmed(yes) => undoing::answer(app, yes),
        Action::Redo => undoing::request(app, true, None),
        Action::RunOp { label, request } => ops::start(app, label, request, OpInner::for_pane(id)),
        Action::SelectAll => {
            let pane = app.pane_mut();
            select(pane, |s, order| s.select_all(order));
            pane.inner.all = pane.inner.load.is_some();
        }
        Action::SelectNone => select(app.pane_mut(), |s, _| s.clear()),
        Action::InvertSelection => select(app.pane_mut(), |s, order| s.invert(order)),
        Action::SetViewMode(mode) => change_view(app, |v| v.mode = mode),
        Action::SortBy(column) => change_view(app, |v| {
            // Of dates and sizes the newest and the largest are wanted first, as in Explorer.
            let big_first = matches!(
                column,
                Column::Modified | Column::Created | Column::Deleted | Column::Size
            );
            v.sort.descending = match v.sort.column == column {
                true => !v.sort.descending,
                false => big_first,
            };
            v.sort.column = column;
        }),
        Action::SetSortDescending(on) => change_view(app, |v| v.sort.descending = on),
        Action::SetGroup(group) => change_view(app, |v| v.group = group),
        Action::ToggleColumn(column) => details::toggle(&mut app.settings, column),
        Action::AutoSizeColumns => auto_size(ctx, app),
        Action::SetFilter(text) => set_filter(app, text),
        Action::Search(query) => search(ctx, app, id, &query),
        Action::ToggleHiddenAttribute => toggle_hidden(app),
        Action::FocusPane => focus_pane(ctx, app.pane_mut()),
        Action::ToggleDualPane => toggle_dual(app),
        Action::SwitchPane => {
            let tab = app.tab_mut();
            if tab.panes.len() > 1 {
                tab.active = 1 - tab.active.min(1);
            }
        }
        // Fired by us; the message is chrome's part.
        other => return Some(other),
    }
    None
}

fn new_tab(app: &mut App, loc: Location, activate: bool) {
    let tab = app.make_tab(loc);
    let at = (app.active_tab + 1).min(app.tabs.len());
    app.tabs.insert(at, tab);
    if activate {
        app.active_tab = at;
    }
}

fn reveal(ctx: &egui::Context, app: &mut App, id: u64, path: &Path) {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        nav::navigate(ctx, app, id, Location::Folder(path.to_path_buf()));
        return;
    };
    let loc = Location::Folder(parent.to_path_buf());
    if !nav::find(app, id).is_some_and(|p| nav::same_location(p.location(), &loc)) {
        nav::navigate(ctx, app, id, loc);
    }
    if let Some(pane) = nav::find(app, id) {
        pane.inner.restore = None;
        sync::select_when_listed(pane, [name.to_owned()], false);
    }
}

// ---- opening ----

fn open_selection(ctx: &egui::Context, app: &mut App) {
    let id = app.pane().id;
    let pane = app.pane();
    if *pane.location() == Location::RecycleBin {
        if !pane.selection.is_empty() {
            app.push(Action::Toast {
                text: tr("Restore the item to open it.").into(),
                error: false,
            });
        }
        return;
    }
    let selected: Vec<u32> = pane
        .view
        .order
        .iter()
        .copied()
        .filter(|&i| pane.selection.contains(i))
        .collect();
    if selected.len() > MAX_OPEN {
        app.push(toast(trf(
            "Select at most {max} items to open them together.",
            &[("max", &MAX_OPEN)],
        )));
        return;
    }
    if let [one] = selected[..] {
        let folder = pane
            .entries
            .get(one as usize)
            .and_then(|e| contents(pane, e));
        if let Some(loc) = folder {
            nav::navigate(ctx, app, id, loc);
            return;
        }
    }
    for i in selected {
        let pane = app.pane();
        let Some(e) = pane.entries.get(i as usize) else {
            continue;
        };
        if let Some(loc) = contents(pane, e) {
            new_tab(app, loc, false);
        } else if let Location::Archive { zip, inner } = pane.location() {
            let (zip, item) = (zip.clone(), input::join_inner(inner, &e.name));
            open_from_archive(app, zip, item);
        } else if let Some(path) = pane.path_of(i) {
            open_path(app, id, path);
        }
    }
}

/// Where to go for the item, if it is to be looked into. Programs of macOS are folders and nevertheless started; only
/// "Open in new tab" shows what is in them.
fn contents(pane: &Pane, e: &Entry) -> Option<Location> {
    let started = e.is_package() && !matches!(pane.location(), Location::Archive { .. });
    input::folder_location(pane, e).filter(|_| !started)
}

/// Folders are shown in the pane, archives browsed, everything else goes to its program.
fn open_path(app: &mut App, pane: u64, path: PathBuf) {
    let open = app.panes.engine.open.clone();
    background(app, move || {
        let go = |loc: Location| -> Option<Then> {
            Some(Box::new(move |ctx: &egui::Context, app: &mut App| {
                nav::navigate(ctx, app, pane, loc)
            }))
        };
        // Follows links, so that a linked folder opens here as well.
        let dir = |p: &Path| {
            std::fs::metadata(p).is_ok_and(|m| m.is_dir())
                && !fx_fs::list::stat(p).is_ok_and(|e| e.is_package())
        };
        if is_server(&path) || dir(&path) {
            return go(Location::Folder(path));
        }
        if is_archive(&path) {
            return go(Location::Archive {
                zip: path,
                inner: String::new(),
            });
        }
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(target) = launch::resolve_shortcut(&path)
            && dir(&target)
        {
            return go(Location::Folder(target));
        }
        let error = open(&path).err()?;
        Some(Box::new(move |_, app| app.push(toast(error))))
    });
}

/// Programs can't read inside an archive: open a temporary copy. Changes to it would never get back into the archive, so it is
/// read-only, and the user is told.
fn open_from_archive(app: &mut App, zip: PathBuf, item: String) {
    background(app, move || {
        let temp = match temps::create(&temps::base()) {
            Ok(temp) => temp,
            Err(e) => {
                let text = trf(
                    "Could not create a temporary folder: {error}",
                    &[("error", &e)],
                );
                return Some(Box::new(move |_, app| app.push(toast(text))));
            }
        };
        Some(Box::new(move |_, app| {
            let dir = temp.dir().to_path_buf();
            let label = trf(
                "Open {name}",
                &[("name", &item.rsplit('/').next().unwrap_or(&item))],
            );
            let archive = what(&[&zip]);
            let then: ops::Finish = Box::new(move |app, outcome| match outcome.records.first() {
                Some(OpRecord::Created { path }) => {
                    open_read_only(app, temp, path.clone(), archive)
                }
                _ => app.panes.temps.add(temp),
            });
            let inner = OpInner {
                kind: Kind::Quiet,
                then: Some(then),
                ..Default::default()
            };
            let entries = Some(vec![item]);
            ops::start(
                app,
                label,
                OpRequest::Extract {
                    zip,
                    dest_dir: dir,
                    entries,
                },
                inner,
            );
        }))
    });
}

fn open_read_only(app: &App, mut temp: temps::Temp, path: PathBuf, archive: String) {
    let open = app.panes.engine.open.clone();
    background(app, move || {
        if let Err(e) = temp.keep(&path) {
            // Better not at all than a copy in which work gets lost.
            let text = trf(
                "Could not open a read-only copy from {archive}: {error}",
                &[("archive", &archive), ("error", &tr_msg(&e.to_string()))],
            );
            return Some(Box::new(move |_, app| app.push(toast(text))));
        }
        let result = open(&path);
        Some(Box::new(move |_, app| {
            app.panes.temps.add(temp);
            app.push(match result {
                Ok(()) => Action::Toast {
                    text: trf(
                        "Opened a read-only copy from {archive}. Extract it to make changes.",
                        &[("archive", &archive)],
                    ),
                    error: false,
                },
                Err(e) => toast(e),
            });
        }))
    });
}

fn open_in_tabs(app: &mut App) {
    let pane = app.pane();
    let selected = pane
        .view
        .order
        .iter()
        .filter(|&&i| pane.selection.contains(i));
    let folders: Vec<Location> = selected
        .filter_map(|&i| {
            let e = pane.entries.get(i as usize)?;
            let zip = || {
                let path = pane.path_of(i).filter(|p| is_archive(p))?;
                (pane.location().folder().is_some()).then_some(Location::Archive {
                    zip: path,
                    inner: String::new(),
                })
            };
            input::folder_location(pane, e).or_else(zip)
        })
        .collect();
    if folders.len() > MAX_OPEN {
        app.push(toast(trf(
            "Select at most {max} folders to open them together.",
            &[("max", &MAX_OPEN)],
        )));
        return;
    }
    // Inserted right after the current tab, so the last one goes in first.
    for (i, loc) in folders.into_iter().enumerate().rev() {
        new_tab(app, loc, i == 0);
    }
}

/// Path of the only selected item that exists on disk.
fn one_path(app: &App) -> Option<PathBuf> {
    let (i, _) = app.pane().single_selected()?;
    if matches!(
        app.pane().location(),
        Location::Archive { .. } | Location::RecycleBin
    ) {
        return None;
    }
    app.pane().path_of(i)
}

/// The same, and says so if there are several.
fn the_one(app: &mut App) -> Option<PathBuf> {
    let path = one_path(app);
    if path.is_none() && !app.pane().selection.is_empty() {
        app.push(toast(tr("Select a single item in a folder to do this.")));
    }
    path
}

fn with_one(app: &mut App, call: fn(&Path) -> Result<(), String>) {
    if let Some(path) = the_one(app) {
        try_in_background(app, move || call(&path));
    }
}

fn open_terminal(app: &mut App) {
    let selected = app
        .pane()
        .single_selected()
        .filter(|(_, e)| e.is_dir())
        .map(|(i, _)| i);
    let dir = selected
        .and_then(|_| one_path(app))
        .or_else(|| app.pane().location().folder().map(Path::to_path_buf));
    match dir {
        Some(dir) => try_in_background(app, move || launch::open_terminal(&dir)),
        None => app.push(toast(tr("Open a folder first."))),
    }
}

fn properties(app: &mut App) {
    let mut paths = app.pane().selected_paths();
    if paths.is_empty() {
        paths = match app.pane().location() {
            Location::Folder(dir) => vec![dir.clone()],
            Location::Archive { zip, .. } => vec![zip.clone()],
            _ => return,
        };
    }
    chrome::show_properties(app, paths);
}

fn copy_path(app: &mut App) {
    let pane = app.pane();
    let mut paths: Vec<String> = match pane.location() {
        Location::Archive { zip, .. } => {
            let zip = zip.display().to_string();
            archive_selection(app)
                .iter()
                .map(|e| {
                    format!(
                        "{zip}{MAIN_SEPARATOR}{}",
                        e.replace('/', MAIN_SEPARATOR_STR)
                    )
                })
                .collect()
        }
        _ => pane
            .selected_paths()
            .iter()
            .map(|p| p.display().to_string())
            .collect(),
    };
    if paths.is_empty() {
        paths.extend(pane.location().folder().map(|d| d.display().to_string()));
    }
    if paths.is_empty() {
        return;
    }
    // Command lines of Windows need the quotes. On macOS they would become a part of the name, and the Finder has none.
    if cfg!(windows) {
        paths.iter_mut().for_each(|p| *p = format!("\"{p}\""));
    }
    if let Err(e) = clipboard::set_text(&paths.join(LINE_END)) {
        app.push(toast(e));
    }
}

// ---- file operations ----

fn send_to(app: &mut App, dest: PathBuf, kind: Transfer) {
    match app.pane().location().clone() {
        Location::Archive { zip, .. } => {
            let entries = archive_selection(app);
            if !entries.is_empty() {
                transfer::extract(app, zip, dest, Some(entries));
            }
        }
        Location::RecycleBin => app.push(toast(tr("Restore items of the Recycle Bin first."))),
        _ => {
            let paths = app.pane().selected_paths();
            transfer::transfer(app, paths, dest, kind);
        }
    }
}

/// Selected paths of an ordinary folder or search; explains itself where that makes no sense.
fn ordinary_selection(app: &mut App) -> Vec<PathBuf> {
    match app.pane().location() {
        Location::Folder(d) if !is_server(d) => app.pane().selected_paths(),
        Location::Search { .. } => app.pane().selected_paths(),
        Location::Archive { .. } if !app.pane().selection.is_empty() => {
            app.push(toast(tr(
                "Items inside an archive can't be changed. Extract them first.",
            )));
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// Group paths by their folder, keeping the order.
fn by_folder(paths: Vec<PathBuf>) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let mut out: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    for p in paths {
        let Some(dir) = p.parent().map(Path::to_path_buf) else {
            continue;
        };
        match out.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, list)) => list.push(p),
            None => out.push((dir, vec![p])),
        }
    }
    out
}

fn run_per_folder(
    app: &mut App,
    label: String,
    paths: Vec<PathBuf>,
    request: fn(PathBuf, Vec<PathBuf>) -> OpRequest,
) {
    let mut steps: Vec<OpRequest> = by_folder(paths)
        .into_iter()
        .map(|(dir, list)| request(dir, list))
        .collect();
    let request = match steps.len() {
        0 => return,
        1 => steps.remove(0),
        _ => OpRequest::Batch(steps),
    };
    let inner = OpInner::for_pane(app.pane().id);
    ops::start(app, label, request, inner);
}

fn duplicate(app: &mut App) {
    let paths = ordinary_selection(app);
    run_per_folder(
        app,
        label_for(
            &paths,
            "Duplicate {name}",
            "Duplicate {n} item",
            "Duplicate {n} items",
        ),
        paths,
        |dest_dir, sources| OpRequest::Copy {
            sources,
            dest_dir,
            keep_both: true,
        },
    );
}

fn create_shortcut(app: &mut App) {
    let paths = ordinary_selection(app);
    run_per_folder(
        app,
        label_for(
            &paths,
            "Create shortcut to {name}",
            "Create shortcut to {n} item",
            "Create shortcut to {n} items",
        ),
        paths,
        |dest_dir, targets| OpRequest::CreateShortcuts { targets, dest_dir },
    );
}

fn delete(app: &mut App, permanent: bool) {
    let bin = *app.pane().location() == Location::RecycleBin;
    let paths = if bin {
        app.pane().selected_paths()
    } else {
        ordinary_selection(app)
    };
    if paths.is_empty() {
        return;
    }
    // Deleting from the Recycle Bin can't be taken back.
    let permanent = permanent || bin;
    if permanent || app.settings.confirm_recycle {
        app.push(Action::ConfirmDelete { paths, permanent });
    } else {
        run_delete(app, paths, false);
    }
}

/// Actions on everything in a list that is still growing. Those that take items away ask first, naming the exact number;
/// for others a hint will do. Returns true if the action has been dealt with.
fn partial(app: &mut App, action: &Action) -> bool {
    let bin = *app.pane().location() == Location::RecycleBin;
    let removes = matches!(action, Action::Delete | Action::Cut | Action::MoveTo(_)) && !bin;
    let paths = if removes {
        ordinary_selection(app)
    } else {
        Vec::new()
    };
    let count = app.pane().selection.len();
    if removes && !paths.is_empty() {
        let (verb, then) = match action {
            Action::Delete => (
                "Delete",
                Action::DeleteConfirmed {
                    paths,
                    permanent: false,
                },
            ),
            Action::Cut => ("Cut", Action::CutConfirmed(paths)),
            Action::MoveTo(dest) => {
                let action = DropAction::Move;
                (
                    "Move",
                    Action::Drop {
                        paths,
                        dest: dest.clone(),
                        action,
                    },
                )
            }
            _ => return false,
        };
        let verb = verb.to_owned();
        app.push(Action::ConfirmPartial {
            verb,
            count,
            then: Box::new(then),
        });
        return true;
    }
    // These show themselves what they are about.
    let obvious = matches!(
        action,
        Action::InvertSelection
            | Action::Rename
            | Action::DeletePermanently
            | Action::Delete
            | Action::OpenSelection
            | Action::OpenSelectionNewTab
            | Action::Properties
    );
    if !obvious && count > 0 {
        let text = trn(
            count as u64,
            "The list is still growing. Only the {n} item found so far is included.",
            "The list is still growing. Only the {n} items found so far are included.",
            &[],
        );
        app.push(Action::Toast { text, error: false });
    }
    false
}

fn run_delete(app: &mut App, paths: Vec<PathBuf>, permanent: bool) {
    if paths.is_empty() {
        return;
    }
    let label = if permanent {
        label_for(
            &paths,
            "Permanently delete {name}",
            "Permanently delete {n} item",
            "Permanently delete {n} items",
        )
    } else {
        label_for(
            &paths,
            "Delete {name}",
            "Delete {n} item",
            "Delete {n} items",
        )
    };
    let inner = OpInner::for_pane(app.pane().id);
    ops::start(app, label, OpRequest::Delete { paths, permanent }, inner);
}

fn create(app: &mut App, wanted: &str, folder: bool) {
    let Some(parent) = target_folder(app) else {
        return;
    };
    let taken: std::collections::HashSet<_> = app
        .pane()
        .entries
        .iter()
        .map(|e| merge::key(e.os_name()))
        .collect();
    let name = unique_name(wanted, folder, &|n| taken.contains(&merge::key(n.as_ref())));
    let request = if folder {
        OpRequest::CreateFolder {
            parent,
            name: name.clone(),
        }
    } else {
        OpRequest::CreateFile {
            parent,
            name: name.clone(),
        }
    };
    // A filter would hide the new item.
    if !app.pane().filter.is_empty() {
        set_filter(app, String::new());
    }
    let inner = OpInner {
        rename: true,
        ..OpInner::for_pane(app.pane().id)
    };
    ops::start(
        app,
        trf("Create {name}", &[("name", &name)]),
        request,
        inner,
    );
}

fn start_rename(app: &mut App) -> Option<Action> {
    let pane = app.pane_mut();
    if !rename::allowed(pane) {
        let _ = ordinary_selection(app);
        return None;
    }
    match pane.selection.len() {
        0 => None,
        1 => {
            let one = pane.selection.iter().next();
            if let Some(i) = one.filter(|&i| pos_of(&pane.view, i).is_some()) {
                rename::begin(pane, i);
            }
            None
        }
        _ => {
            app.push(Action::ShowBulkRename);
            None
        }
    }
}

fn compress(app: &mut App) {
    let paths = ordinary_selection(app);
    let Some(first) = paths.first() else { return };
    let single_file = paths.len() == 1
        && app
            .pane()
            .single_selected()
            .is_some_and(|(_, e)| !e.is_dir());
    let name = if single_file {
        first.file_stem()
    } else {
        first.file_name()
    };
    let (Some(dir), Some(name)) = (first.parent(), name) else {
        return;
    };
    let mut leaf = name.to_owned();
    leaf.push(".zip");
    let (zip, label) = (
        super::loader::join(dir, &leaf),
        label_for(
            &paths,
            "Compress {name}",
            "Compress {n} item",
            "Compress {n} items",
        ),
    );
    let inner = OpInner {
        rename: true,
        ..OpInner::for_pane(app.pane().id)
    };
    ops::start(
        app,
        label,
        OpRequest::Compress {
            sources: paths,
            zip,
        },
        inner,
    );
}

fn extract_all(app: &mut App) {
    let id = app.pane().id;
    let jobs: Vec<(PathBuf, Option<Vec<String>>)> = match app.pane().location() {
        Location::Archive { zip, inner } => {
            let mut items = archive_selection(app);
            if items.is_empty() && !inner.is_empty() {
                items.push(inner.clone());
            }
            vec![(zip.clone(), (!items.is_empty()).then_some(items))]
        }
        Location::Folder(_) | Location::Search { .. } => app
            .pane()
            .selected_paths()
            .into_iter()
            .filter(|p| is_archive(p))
            .map(|p| (p, None))
            .collect(),
        _ => Vec::new(),
    };
    if jobs.is_empty() {
        return;
    }
    // Finding a free folder name needs the disk.
    background(app, move || {
        let jobs: Vec<_> = jobs
            .into_iter()
            .filter_map(|(zip, items)| Some((free_folder(&zip)?, zip, items)))
            .collect();
        Some(Box::new(move |_, app| {
            for (dest_dir, zip, entries) in jobs {
                let label = trf("Extract {name}", &[("name", &what(&[&zip]))]);
                ops::start(
                    app,
                    label,
                    OpRequest::Extract {
                        zip,
                        dest_dir,
                        entries,
                    },
                    OpInner::for_pane(id),
                );
            }
        }))
    });
}

/// "photos.zip" -> "photos" next to it, or "photos (2)" if that exists.
fn free_folder(zip: &Path) -> Option<PathBuf> {
    let (dir, stem) = (zip.parent()?, zip.file_stem()?.to_string_lossy());
    let exists = |n: &str| {
        super::loader::join(dir, n.as_ref())
            .symlink_metadata()
            .is_ok()
    };
    Some(super::loader::join(
        dir,
        unique_name(&stem, true, &exists).as_ref(),
    ))
}

fn restore(app: &mut App, all: bool) {
    let pane = app.pane();
    if *pane.location() != Location::RecycleBin {
        return;
    }
    let wanted = pane
        .entries
        .iter()
        .enumerate()
        .filter(|(i, _)| all || pane.selection.contains(*i as u32));
    let items: Vec<(PathBuf, PathBuf)> = wanted
        .filter_map(|(_, e)| {
            let r = e.recycle.as_ref()?;
            Some((
                r.physical.clone(),
                super::loader::join(&r.original_dir, e.os_name()),
            ))
        })
        .collect();
    if items.is_empty() {
        return;
    }
    let names: Vec<&PathBuf> = items.iter().map(|(_, to)| to).collect();
    let label = label_for(
        &names,
        "Restore {name}",
        "Restore {n} item",
        "Restore {n} items",
    );
    ops::start(app, label, OpRequest::Restore { items }, OpInner::default());
}

fn toggle_hidden(app: &mut App) {
    let paths = ordinary_selection(app);
    if paths.is_empty() {
        return;
    }
    let pane = app.pane();
    let all_hidden = pane
        .selection
        .iter()
        .filter_map(|i| pane.entries.get(i as usize))
        .all(|e| e.is_hidden());
    let (set, clear) = if all_hidden {
        (0, ATTR_HIDDEN)
    } else {
        (ATTR_HIDDEN, 0)
    };
    background(app, move || {
        let error = paths
            .iter()
            .filter_map(|p| launch::set_attributes(p, set, clear).err())
            .next();
        Some(Box::new(move |_, app| {
            ops::touch_paths(app, paths.iter());
            match error {
                Some(e) => app.push(toast(e)),
                None => app.undo.barrier(if all_hidden {
                    label_for(&paths, "Show {name}", "Show {n} item", "Show {n} items")
                } else {
                    label_for(&paths, "Hide {name}", "Hide {n} item", "Hide {n} items")
                }),
            }
        }))
    });
}

// ---- view ----

/// Works on the selected items, here or in chrome.
fn uses_selection(action: &Action) -> bool {
    matches!(
        action,
        Action::OpenSelection
            | Action::OpenSelectionNewTab
            | Action::OpenWith
            | Action::RunAsAdmin
            | Action::Properties
            | Action::Cut
            | Action::Copy
            | Action::CopyPath
            | Action::CopyTo(_)
            | Action::MoveTo(_)
            | Action::Duplicate
            | Action::Delete
            | Action::DeletePermanently
            | Action::CreateShortcut
            | Action::Rename
            | Action::ShowBulkRename
            | Action::CompressToZip
            | Action::ExtractAll
            | Action::RestoreSelection
            | Action::ToggleHiddenAttribute
            | Action::ToggleTag(_)
            | Action::InvertSelection
    )
}

fn select(pane: &mut Pane, change: impl FnOnce(&mut fx_core::selection::Selection, &[u32])) {
    pane.inner.new_selection();
    change(&mut pane.selection, &pane.view.order);
    recount(pane);
}

pub fn remember_view(settings: &mut Settings, pane: &Pane) {
    if let Location::Folder(dir) = pane.location() {
        settings.remember_view(dir, pane.folder_view.clone());
    }
}

fn change_view(app: &mut App, change: impl FnOnce(&mut fx_core::settings::FolderView)) {
    let tab = app.active_tab.min(app.tabs.len() - 1);
    let App { tabs, settings, .. } = app;
    let pane = tabs[tab].pane_mut();
    let before = pane.folder_view.clone();
    change(&mut pane.folder_view);
    if pane.folder_view == before {
        return;
    }
    remember_view(settings, pane);
    if pane.folder_view.group != before.group {
        pane.inner.collapsed.clear();
    }
    if (pane.folder_view.sort, pane.folder_view.group) != (before.sort, before.group) {
        sync::refresh_view(settings, pane);
    }
    // Keep an eye on the item the user is working with.
    pane.inner.reveal = pane.selection.focus.filter(|&f| pane.selection.contains(f));
}

fn auto_size(ctx: &egui::Context, app: &mut App) {
    let tab = app.active_tab.min(app.tabs.len() - 1);
    let App {
        tabs,
        settings,
        panes,
        ..
    } = app;
    let pane = tabs[tab].pane();
    let mut columns: Vec<_> = settings.columns.iter().map(|(c, _)| *c).collect();
    match pane.location() {
        Location::RecycleBin => columns.extend([
            fx_core::view::Column::Folder,
            fx_core::view::Column::Deleted,
        ]),
        Location::Search { .. } => columns.push(fx_core::view::Column::Folder),
        _ => {}
    }
    for col in columns {
        let width = details::best_width(ctx, settings, pane, col);
        details::set_width(settings, panes, col, width);
    }
}

fn set_filter(app: &mut App, text: String) {
    let tab = app.active_tab.min(app.tabs.len() - 1);
    let App { tabs, settings, .. } = app;
    let pane = tabs[tab].pane_mut();
    if pane.filter != text {
        pane.filter = text;
        pane.inner.scroll_to = Some((0.0, 0.0));
        sync::refresh_view(settings, pane);
    }
}

fn search(ctx: &egui::Context, app: &mut App, id: u64, query: &str) {
    let query = query.trim();
    let current = app.pane().location().clone();
    let root = match &current {
        Location::Folder(dir) => Some(dir.clone()),
        Location::Search { root, .. } => root.clone(),
        // These lists are complete already: narrow them down instead.
        Location::Archive { .. } | Location::RecycleBin => {
            set_filter(app, query.to_owned());
            return;
        }
        _ => None,
    };
    let searching = matches!(current, Location::Search { .. });
    if query.is_empty() {
        if searching {
            nav::navigate(
                ctx,
                app,
                id,
                root.map_or(Location::ThisPc, Location::Folder),
            );
        }
        return;
    }
    let loc = Location::Search {
        root,
        query: query.to_owned(),
    };
    if searching && loc != current {
        // Refining a search is one step in the history, not one per letter.
        nav::replace(ctx, app, id, loc);
    } else {
        nav::navigate(ctx, app, id, loc);
    }
}

fn focus_pane(ctx: &egui::Context, pane: &mut Pane) {
    ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    if pane.selection.focus.is_none() {
        let first = pane
            .inner
            .layout
            .as_ref()
            .and_then(Layout::first)
            .and_then(|p| pane.view.order.get(p as usize));
        if let Some(&idx) = first {
            pane.selection.select_only(idx);
            recount(pane);
        }
    }
}

fn toggle_dual(app: &mut App) {
    if app.tab().panes.len() > 1 {
        let tab = app.tab_mut();
        let keep = tab.active.min(tab.panes.len() - 1);
        tab.panes.swap(0, keep);
        tab.panes.truncate(1);
        tab.active = 0;
    } else {
        let loc = app.pane().location().clone();
        let pane = app.make_pane(loc);
        app.tab_mut().panes.push(pane);
    }
}

impl PanesState {
    /// The location is gone: look for the closest folder that still exists and show that.
    pub(super) fn go_to_nearest(&self, ctx: &egui::Context, pane: &mut Pane) {
        let (tx, wake, id) = (self.tx.clone(), crate::state::wake(ctx), pane.id);
        let from = match pane.location() {
            Location::Folder(dir) => dir.clone(),
            Location::Archive { zip, .. } => zip.clone(),
            Location::Search {
                root: Some(dir), ..
            } => dir.clone(),
            _ => return,
        };
        pane.load = LoadState::Loading;
        pool::run(move || {
            let to =
                super::loader::nearest_existing(&from).map_or(Location::ThisPc, Location::Folder);
            let _ = tx.send(Box::new(move |ctx, app| nav::navigate(ctx, app, id, to)));
            wake();
        });
    }
}
