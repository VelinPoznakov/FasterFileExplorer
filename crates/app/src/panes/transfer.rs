//! Clipboard: cut, copy, paste, including items inside .zip archives.
use super::ops::{self, OpInner, toast};
use super::{input, merge};
use crate::state::App;
use fx_core::Location;
use fx_core::i18n::{tr, trf, trn};
use fx_core::location::same_path;
use fx_core::ops::OpRequest;
use fx_core::text::LINE_END;
use fx_shell::clipboard;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Our own cut, for as long as the clipboard still holds it: these items are drawn dimmed.
pub struct Cut {
    paths: HashSet<OsString>,
    sequence: u32,
}

impl Cut {
    /// Just put on the clipboard.
    pub fn new(paths: &[PathBuf]) -> Self {
        Self {
            paths: paths.iter().map(|p| merge::key(p.as_os_str())).collect(),
            sequence: clipboard::sequence(),
        }
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.paths.contains(&merge::key(path.as_os_str()))
    }
}

/// Items copied inside an archive. The system clipboard can't refer to them, so we keep them ourselves.
pub struct ArchiveClip {
    zip: PathBuf,
    entries: Vec<String>,
    sequence: u32,
}

impl ArchiveClip {
    /// False once anything else was copied, in any program.
    pub fn is_current(&self) -> bool {
        clipboard::sequence() == self.sequence
    }
}

pub fn pump(app: &mut App) {
    if app
        .panes
        .cut
        .as_ref()
        .is_some_and(|c| c.sequence != clipboard::sequence())
    {
        app.panes.cut = None;
    }
}

/// "3 items" or the name of the only one.
pub fn what<P: AsRef<Path>>(paths: &[P]) -> String {
    match paths {
        [one] => {
            let p = one.as_ref();
            p.file_name().map_or_else(
                || p.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            )
        }
        many => trn(many.len() as u64, "{n} item", "{n} items", &[]),
    }
}

/// Name of an operation: with the name of the only item, or with the number of items.
pub fn label_for<P: AsRef<Path>>(
    paths: &[P],
    name: &'static str,
    one: &'static str,
    many: &'static str,
) -> String {
    match paths {
        [_] => trf(name, &[("name", &what(paths))]),
        _ => trn(paths.len() as u64, one, many, &[]),
    }
}

/// Inner paths of the selected items of an archive.
pub fn archive_selection(app: &App) -> Vec<String> {
    let pane = app.pane();
    let Location::Archive { inner, .. } = pane.location() else {
        return Vec::new();
    };
    let selected = pane
        .selection
        .iter()
        .filter_map(|i| pane.entries.get(i as usize));
    selected
        .map(|e| input::join_inner(inner, &e.name))
        .collect()
}

pub fn copy(app: &mut App, cut: bool) {
    if let Location::Archive { zip, .. } = app.pane().location().clone() {
        let entries = archive_selection(app);
        if entries.is_empty() {
            return;
        }
        // Replaces older files on the clipboard, and is useful in a text editor.
        let names: Vec<&str> = entries
            .iter()
            .map(|e| e.rsplit('/').next().unwrap_or(e))
            .collect();
        if let Err(e) = clipboard::set_text(&names.join(LINE_END)) {
            app.push(toast(e));
            return;
        }
        app.panes.archive_clip = Some(ArchiveClip {
            zip,
            entries,
            sequence: clipboard::sequence(),
        });
        return;
    }
    let paths = app.pane().selected_paths();
    if paths.is_empty() {
        return;
    }
    if *app.pane().location() == Location::RecycleBin {
        app.push(toast(tr(
            "Restore items of the Recycle Bin before copying them.",
        )));
        return;
    }
    put_files(app, &paths, cut);
}

/// These very files, whatever is selected by now.
pub fn cut(app: &mut App, paths: &[PathBuf]) {
    put_files(app, paths, true);
}

fn put_files(app: &mut App, paths: &[PathBuf], cut: bool) {
    app.panes.archive_clip = None;
    match clipboard::set_files(paths, cut) {
        Ok(()) => app.panes.cut = cut.then(|| Cut::new(paths)),
        Err(e) => app.push(toast(e)),
    }
}

/// This cut has been pasted. The user may have cut other files in the meantime, which stay cut.
pub fn finish_cut(app: &mut App, cut: u32) {
    clipboard::finish_cut(cut);
    app.panes.cut.take_if(|c| c.sequence == cut);
}

/// Folder of the active pane if files can be created there.
pub fn target_folder(app: &mut App) -> Option<PathBuf> {
    let dir = app
        .pane()
        .location()
        .folder()
        .filter(|d| !super::loader::is_server(d))
        .map(Path::to_path_buf);
    if dir.is_none() {
        app.push(toast(tr(
            "Items can't be created here. Open a folder first.",
        )));
    }
    dir
}

pub fn paste(app: &mut App) {
    if let Some(clip) = app.panes.archive_clip.take_if(|c| c.is_current()) {
        if let Some(dest_dir) = target_folder(app) {
            extract(app, clip.zip.clone(), dest_dir, Some(clip.entries.clone()));
        }
        // May be pasted again elsewhere.
        app.panes.archive_clip = Some(clip);
        return;
    }
    let Some(clip) = clipboard::get_files().filter(|c| !c.paths.is_empty()) else {
        return;
    };
    let Some(dest) = target_folder(app) else {
        return;
    };
    let action = match clip.cut {
        cut @ Some(_) => Transfer::Move { cut },
        None => Transfer::Copy,
    };
    transfer(app, clip.paths, dest, action);
}

pub fn paste_shortcut(app: &mut App) {
    let Some(clip) = clipboard::get_files().filter(|c| !c.paths.is_empty()) else {
        return;
    };
    let Some(dest_dir) = target_folder(app) else {
        return;
    };
    link(app, clip.paths, dest_dir);
}

pub fn link(app: &mut App, targets: Vec<PathBuf>, dest_dir: PathBuf) {
    let label = label_for(
        &targets,
        "Create shortcut to {name}",
        "Create shortcut to {n} item",
        "Create shortcut to {n} items",
    );
    let inner = OpInner::for_pane(app.pane().id);
    ops::start(
        app,
        label,
        OpRequest::CreateShortcuts { targets, dest_dir },
        inner,
    );
}

pub fn extract(app: &mut App, zip: PathBuf, dest_dir: PathBuf, entries: Option<Vec<String>>) {
    let label = match &entries {
        Some(e) => label_for(e, "Extract {name}", "Extract {n} item", "Extract {n} items"),
        None => trf("Extract {name}", &[("name", &what(&[&zip]))]),
    };
    let inner = OpInner::for_pane(app.pane().id);
    ops::start(
        app,
        label,
        OpRequest::Extract {
            zip,
            dest_dir,
            entries,
        },
        inner,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Copy,
    /// `cut`: what `FileClip::cut` says, if the files come from the clipboard.
    Move {
        cut: Option<u32>,
    },
}

/// Copy or move into a folder, leaving out what makes no sense.
pub fn transfer(app: &mut App, sources: Vec<PathBuf>, dest_dir: PathBuf, kind: Transfer) {
    let in_dest = |p: &PathBuf| p.parent().is_some_and(|d| same_path(d, &dest_dir));
    let before = sources.len();
    let mut sources: Vec<PathBuf> = sources
        .into_iter()
        .filter(|p| !fx_core::location::is_same_or_inside(&dest_dir, p))
        .collect();
    if sources.len() < before {
        app.push(toast(tr("A folder can't be copied or moved into itself.")));
    }
    let moving = kind != Transfer::Copy;
    if moving {
        // Already where they should be.
        sources.retain(|p| !in_dest(p));
    }
    if sources.is_empty() {
        return;
    }
    let label = if moving {
        label_for(&sources, "Move {name}", "Move {n} item", "Move {n} items")
    } else {
        label_for(&sources, "Copy {name}", "Copy {n} item", "Copy {n} items")
    };
    // Copying within a folder makes "name - Copy"; anywhere else name conflicts are the user's decision.
    let keep_both = !moving && sources.iter().all(in_dest);
    let request = if moving {
        OpRequest::Move {
            sources,
            dest_dir,
            keep_both,
        }
    } else {
        OpRequest::Copy {
            sources,
            dest_dir,
            keep_both,
        }
    };
    let cut = match kind {
        Transfer::Move { cut } => cut,
        Transfer::Copy => None,
    };
    let inner = OpInner {
        cut,
        ..OpInner::for_pane(app.pane().id)
    };
    ops::start(app, label, request, inner);
}
