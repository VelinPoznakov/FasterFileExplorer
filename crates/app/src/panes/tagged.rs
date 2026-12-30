//! Search results that come from our list of tags instead of from the drives, and which of its entries are out of date.
use super::loader::stat_result;
use fx_core::query::Query;
use fx_core::tags::Tags;
use fx_core::{CancelToken, Entry};
use fx_fs::list::stat;
use fx_fs::search::{Contents, matches_meta};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Everything below `root` that the query, which asks for tags, finds. Returns the places where nothing is any more.
pub fn find(
    root: Option<&Path>,
    query: &Query,
    tags: &Tags,
    cancel: &CancelToken,
    scanned: &AtomicU64,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> Vec<PathBuf> {
    let mut drives = Drives::default();
    let mut contents = Contents::new(query);
    let (mut batch, mut gone) = (Vec::new(), Vec::new());
    let mut sent = Instant::now();
    for (path, set) in tags.list(root) {
        if cancel.is_cancelled() {
            return Vec::new();
        }
        scanned.fetch_add(1, Ordering::Relaxed);
        if !query.matches_tags(set) || !drives.is_there(path) {
            continue;
        }
        match stat_result(path) {
            Ok(e) => {
                let found = matches_meta(query, &e)
                    && contents.as_mut().is_none_or(|c| c.match_in(&e, cancel));
                if found {
                    batch.push(e);
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound && was_in_a_folder(path) => {
                gone.push(path.to_path_buf());
            }
            Err(_) => {}
        }
        if sent.elapsed() >= Duration::from_millis(50) {
            on_batch(std::mem::take(&mut batch));
            sent = Instant::now();
        }
    }
    on_batch(batch);
    gone
}

/// What a move has taken away from `from`, for example when folders were merged and some files skipped.
pub fn gone_from(tags: &Tags, from: &Path) -> Vec<PathBuf> {
    if !was_in_a_folder(from) {
        return Vec::new();
    }
    let all = tags.at_and_below(from);
    all.filter(|p| is_missing(p))
        .map(Path::to_path_buf)
        .collect()
}

/// Items that are no longer in the Recycle Bin.
pub fn gone_from_bin(tags: &Tags) -> Vec<PathBuf> {
    let mut drives = Drives::default();
    let all = tags.recycled();
    all.filter(|p| drives.is_there(p) && is_missing(p))
        .map(Path::to_path_buf)
        .collect()
}

fn is_missing(path: &Path) -> bool {
    stat(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

fn is_folder(path: &Path) -> bool {
    stat(path).is_ok_and(|e| e.is_dir())
}

/// The folder can be looked into, so what is not in it does not exist. A drive that is not connected proves nothing.
fn was_in_a_folder(path: &Path) -> bool {
    path != drive_of(path) && path.parent().is_some_and(is_folder)
}

#[derive(Default)]
struct Drives<'a>(HashMap<&'a Path, bool>);

impl<'a> Drives<'a> {
    /// Asks each drive only once: one that is far away or missing takes its time to answer.
    fn is_there(&mut self, path: &'a Path) -> bool {
        let drive = drive_of(path);
        *self.0.entry(drive).or_insert_with(|| is_folder(drive))
    }
}

/// Where the drive (or share) with this item is mounted.
fn drive_of(path: &Path) -> &Path {
    let depth = if cfg!(windows) {
        0
    } else if path.starts_with("/Volumes") {
        2
    } else {
        0
    };
    let above = path.ancestors().count().saturating_sub(1);
    path.ancestors()
        .nth(above.saturating_sub(depth))
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::tags::{Change, Tag, TagSet};

    fn tagged(paths: &[PathBuf]) -> Tags {
        let mut tags = Tags::default();
        tags.apply(&Change::Set {
            paths: paths.to_vec(),
            add: Tag::Red.into(),
            remove: TagSet::NONE,
        });
        tags
    }
    fn found(root: Option<&Path>, query: &str, tags: &Tags) -> (Vec<String>, Vec<PathBuf>) {
        let query = Query::parse(query, 0, 0);
        let mut names = Vec::new();
        let gone = find(
            root,
            &query,
            tags,
            &CancelToken::new(),
            &AtomicU64::new(0),
            &mut |batch| {
                assert!(batch.iter().all(|e| e.parent.is_some()));
                names.extend(batch.into_iter().map(|e| e.name.to_string()));
            },
        );
        names.sort();
        (names, gone)
    }

    #[test]
    fn found_in_the_list_and_checked_on_the_drive() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir(at("sub")).unwrap();
        std::fs::write(at("one.txt"), "hello").unwrap();
        std::fs::write(at("sub/two.txt"), "other").unwrap();
        let unplugged = if cfg!(windows) {
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\x"
        } else {
            "/Volumes/no such drive/x"
        };
        let tags = tagged(&[
            at("one.txt"),
            at("sub"),
            at("sub/two.txt"),
            at("deleted"),
            at("deleted/inside"),
            unplugged.into(),
        ]);
        let (names, gone) = found(None, "tag:red", &tags);
        assert_eq!(names, ["one.txt", "sub", "two.txt"]);
        // Nobody can tell about the drive, nor about what was in the folder that is gone.
        assert_eq!(gone, [at("deleted")]);
        let sub = at("sub");
        assert_eq!(found(Some(&sub), "tag:red", &tags).0, ["two.txt"]);
        let find = |query| found(None, query, &tags).0;
        assert_eq!(find("tag:red two"), ["two.txt"]);
        assert_eq!(find("tag:red is:folder"), ["sub"]);
        assert_eq!(find("tag:red content:HELLO"), ["one.txt"]);
        assert!(find("tag:blue").is_empty() && find("tag:red tag:blue").is_empty());
    }

    #[test]
    fn what_a_move_has_left() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::create_dir(&from).unwrap();
        std::fs::write(from.join("skipped"), "").unwrap();
        let tags = tagged(&[from.clone(), from.join("skipped"), from.join("moved")]);
        assert_eq!(gone_from(&tags, &from), [from.join("moved")]);
        std::fs::remove_dir_all(&from).unwrap();
        assert_eq!(gone_from(&tags, &from).len(), 3);
        let elsewhere = dir.path().join("missing").join("from");
        assert!(gone_from(&tagged(&[elsewhere.clone()]), &elsewhere).is_empty());
    }

    #[test]
    fn drives() {
        for (path, drive) in if cfg!(windows) {
            [
                (r"C:\a\b", r"C:\"),
                (r"C:\", r"C:\"),
                (r"\\s\share\a", r"\\s\share\"),
            ]
        } else {
            [
                ("/a/b", "/"),
                ("/Volumes/X/a/b", "/Volumes/X"),
                ("/Volumes/X", "/Volumes/X"),
            ]
        } {
            assert_eq!(drive_of(Path::new(path)), Path::new(drive), "{path}");
        }
    }
}
