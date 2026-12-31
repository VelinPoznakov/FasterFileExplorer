//! Emptying the Trash. Two steps: `list` looks at everything that is in it, so that the user knows what will be lost, and
//! `run` deletes only that. If anything cannot be looked at, the whole thing is left to the Finder.
//!
//! Only `~/.Trash`: the folder itself must not be a link, nothing in it is followed, and other volumes are not entered.
use super::disk::{self, CHANGED, Dir, Facts, Trouble};
use super::{Engine, Folder, is_in_trash, removing, tree};
use crate::types::Trash;
use fx_core::CancelToken;
use fx_core::ops::{TrashItem, TrashTimes};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

const NAME: &str = ".Trash";
/// How the Finder shows the folder, and where things came from. No item, and it stays.
const SETTINGS: &str = ".DS_Store";

const NO_ACCESS: &str = "macOS does not let this app look into the Recycle Bin, so only the Finder can empty it. To do it here, give this app Full Disk Access in System Settings, under Privacy & Security.";
const NOT_ALL: &str =
    "Not everything in the Recycle Bin can be looked at, so only the Finder can empty it.";
const OUTSIDE: &str = "This item is not in the Recycle Bin. It was left alone.";
const NEWER: &str = "This item was put there or changed after the question. It was left alone.";

/// WORKER. `Err`: only the Finder can empty it, and why.
pub fn list_trash(cancel: &CancelToken) -> Result<Trash, String> {
    let home = std::env::home_dir().filter(|h| h.is_absolute());
    list(&home.ok_or(NOT_ALL)?, cancel)
}

/// `home`: the folder with the Trash in it.
pub(super) fn list(home: &Path, cancel: &CancelToken) -> Result<Trash, String> {
    disk::allow_many_files();
    let (mut items, mut bytes) = (Vec::new(), 0);
    let mut seen = TrashTimes::new();
    let dir = match open(home) {
        Ok(dir) => dir,
        // Never used so far.
        Err(e) if e.is_gone() => return Ok(Trash::default()),
        Err(e) => return Err(why(&e).into()),
    };
    let device = dir.facts().map_err(|e| why(&e))?.device;
    for name in dir.names().map_err(|e| why(&e))? {
        if name == SETTINGS {
            continue;
        }
        let Some(facts) = dir.look(&name).map_err(|_| NOT_ALL)? else {
            continue;
        };
        bytes += size(&dir, &name, &facts, device, 0, &mut seen, cancel).map_err(|_| NOT_ALL)?;
        items.push(TrashItem {
            path: home.join(NAME).join(&name),
            number: facts.inode,
        });
    }
    Ok(Trash {
        items,
        bytes,
        seen: Arc::new(seen),
    })
}

fn why(e: &Trouble) -> &'static str {
    match e {
        Trouble::Os(libc::EPERM | libc::EACCES) => NO_ACCESS,
        _ => NOT_ALL,
    }
}

fn open(home: &Path) -> disk::Result<Dir> {
    let home = Dir::open(home)?;
    let dir = home.child(OsStr::new(NAME))?;
    // Another volume in its place.
    if dir.facts()?.device != home.facts()?.device {
        return Err(tree::OTHER_DRIVE.into());
    }
    Ok(dir)
}

/// Of an item with everything in it. Everything goes into `seen`.
fn size(
    dir: &Dir,
    name: &OsStr,
    facts: &Facts,
    device: i32,
    depth: u32,
    seen: &mut TrashTimes,
    cancel: &CancelToken,
) -> disk::Result<u64> {
    /// This runs on an ordinary thread.
    const MAX_DEPTH: u32 = 200;
    if cancel.is_cancelled() {
        return Err(Trouble::Cancelled);
    }
    if facts.device != device || depth > MAX_DEPTH {
        return Err(tree::OTHER_DRIVE.into());
    }
    let now = time(facts);
    // Another name of the same file.
    if seen.insert(facts.inode, now).is_some_and(|t| t != now) {
        return Err(CHANGED.into());
    }
    if !facts.is_dir() {
        return Ok(facts.size);
    }
    // Looking into it would download it.
    if facts.flags & disk::SF_DATALESS != 0 {
        return Err(tree::ONLY_IN_CLOUD.into());
    }
    let inside = dir.known_child(name, facts)?;
    let mut sum = 0;
    for name in inside.names()? {
        if let Some(facts) = inside.look(&name)? {
            sum += size(&inside, &name, &facts, device, depth + 1, seen, cancel)?;
        }
    }
    Ok(sum)
}

/// Deletes those of `items` that are still what they were when they were listed.
pub fn run(engine: &Engine, items: &[TrashItem], seen: &TrashTimes) {
    let shared = &engine.shared;
    let refuse = |text: &str| shared.error(Path::new(""), text);
    let Some(home) = home(engine) else {
        return refuse(NOT_ALL);
    };
    let place = home.join(NAME);
    let folder = open(&home).and_then(|dir| {
        let folder = Folder::new(&place)?;
        // One way does not follow a link, the other does.
        if dir.facts()?.id() != folder.facts.id() {
            return Err(CHANGED.into());
        }
        Ok(Rc::new(folder))
    });
    let folder = match folder {
        Ok(folder) if engine.is_trash(&folder.real) => folder,
        Ok(_) => return refuse(NOT_ALL),
        Err(e) => return refuse(why(&e)),
    };
    let mut selected = Vec::new();
    for TrashItem { path, number } in items {
        let name = path.file_name();
        if name.is_none() || path.parent() != Some(&place) || name == Some(OsStr::new(SETTINGS)) {
            shared.error(path, OUTSIDE);
            continue;
        }
        match engine.look_up(path, folder.clone()) {
            Ok(item) if item.facts.inode != *number => shared.error(path, NEWER),
            Ok(item) => match (engine.refusal(&item), changed(&item.facts, Some(seen))) {
                (Some(refusal), _) => shared.error(path, refusal),
                (None, Some(e)) => shared.error(path, &e.text()),
                (None, None) => selected.push(item),
            },
            // The Finder was faster.
            Err(e) if e.is_gone() => {}
            Err(e) => shared.error(path, &e.text()),
        }
    }
    removing::run(engine, selected, Some(seen));
}

#[cfg(not(test))]
fn home(_: &Engine) -> Option<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute())
}

/// No test can empty the Trash of the person whose Mac this is.
#[cfg(test)]
fn home(engine: &Engine) -> Option<PathBuf> {
    engine.knobs.home.clone()
}

impl Engine {
    /// Once more, by the rule that the rest of the program uses.
    fn is_trash(&self, folder: &Path) -> bool {
        #[cfg(test)]
        if let Some(home) = &self.knobs.home {
            return folder.starts_with(home.join(NAME));
        }
        is_in_trash(folder)
    }
}

/// See `removing::run`.
pub fn changed(facts: &Facts, seen: Option<&TrashTimes>) -> Option<Trouble> {
    seen.is_some_and(|seen| seen.get(&facts.inode) != Some(&time(facts)))
        .then(|| NEWER.into())
}

/// Also changes when an item is moved, and no program can set it.
fn time(facts: &Facts) -> (i64, i64) {
    (facts.touched.seconds, facts.touched.nanoseconds)
}
