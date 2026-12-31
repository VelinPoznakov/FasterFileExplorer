//! The Trash. The system decides which one an item goes to: every volume has its own. What it refuses is left alone.
use super::disk::{Trouble, Volume};
use super::{Engine, Selected};
use fx_core::ops::OpRecord;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSCocoaErrorDomain, NSError, NSFileManager, NSURL};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const REFUSED: &str = "The item cannot be moved to the Recycle Bin.";

pub fn run(engine: &Engine, items: Vec<Selected>) {
    let shared = &engine.shared;
    let total = items.len() as u64;
    for (done, item) in items.into_iter().enumerate() {
        shared.show(Some(&item.name), done as u64, total, false);
        if !shared.step(&item.path) {
            return;
        }
        if let Err(e) = trash(engine, &item) {
            shared.error(&item.path, &item.facts.explain(e).text());
        }
    }
}

fn trash(engine: &Engine, item: &Selected) -> Result<(), Trouble> {
    if is_in_trash(&item.folder.real) {
        return Err("The item is already in the Recycle Bin.".into());
    }
    engine.moment(super::Moment::Trashing, &item.name)?;
    let dir = item.folder.open()?;
    let lasting = dir.volume().is_ok_and(|v: Volume| v.lasting_ids);
    if !dir.stat(&item.name)?.is_same_item(&item.facts, lasting) {
        return Err(super::disk::CHANGED.into());
    }
    if !engine.shared.expected.allows(Some(&item.path)) {
        return Err(super::disk::CHANGED.into());
    }
    let (result, physical) = ask_system(&item.folder.real.join(&item.name), item.facts.is_dir());
    let gone = matches!(dir.look(&item.name), Ok(None));
    match physical.filter(|p| gone && std::fs::symlink_metadata(p).is_ok()) {
        Some(physical) => {
            let original = item.path.clone();
            engine
                .shared
                .record(OpRecord::Recycled { original, physical });
            Ok(())
        }
        // It is somewhere, but undoing needs to know where.
        None if gone && result.is_ok() => {
            engine.shared.unrecorded();
            Ok(())
        }
        None => Err(result.err().unwrap_or_else(|| REFUSED.into())),
    }
}

/// The result, and where the item is now.
fn ask_system(path: &Path, is_dir: bool) -> (Result<(), Trouble>, Option<PathBuf>) {
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_path(path, is_dir, None) else {
            return (Err("The name is not valid there.".into()), None);
        };
        let mut new = None;
        let result = NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, Some(&mut new))
            .map_err(|e| trouble(&e));
        (result, new.and_then(|url| url.to_file_path()))
    })
}

/// The numbers are those of `FoundationErrors.h`.
fn trouble(error: &NSError) -> Trouble {
    // SAFETY: a constant of the system.
    if *error.domain() != *unsafe { NSCocoaErrorDomain } {
        return Trouble::Text(error.localizedDescription().to_string());
    }
    match error.code() {
        4 | 260 => Trouble::Os(libc::ENOENT),
        257 | 513 => Trouble::Os(libc::EPERM),
        640 => Trouble::Os(libc::ENOSPC),
        642 => Trouble::Os(libc::EROFS),
        3328 => REFUSED.into(),
        _ => Trouble::Text(error.localizedDescription().to_string()),
    }
}

/// `~/.Trash`, and `.Trashes/<number of the user>` on other volumes.
pub fn is_in_trash(folder: &Path) -> bool {
    let names: Vec<&OsStr> = folder.iter().collect();
    let home = std::env::home_dir().map(|h| h.canonicalize().unwrap_or(h).join(".Trash"));
    home.is_some_and(|h| folder.starts_with(h))
        || names.windows(2).any(|w| {
            w[0] == ".Trashes" && !w[1].is_empty() && w[1].as_bytes().iter().all(u8::is_ascii_digit)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_of_the_trash() {
        let home = std::env::home_dir().unwrap().canonicalize().unwrap();
        for folder in [
            home.join(".Trash"),
            home.join(".Trash/folder"),
            "/Volumes/Stick/.Trashes/501".into(),
        ] {
            assert!(is_in_trash(&folder), "{folder:?}");
        }
        for folder in [
            home.clone(),
            home.join("x/.Trash"),
            "/Volumes/Stick/.Trashes".into(),
        ] {
            assert!(!is_in_trash(&folder), "{folder:?}");
        }
    }
}
