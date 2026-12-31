//! Several windows (processes) use one settings file. Saving therefore brings only what has changed in this window into
//! the file as it is now, and nobody writes over a file that could not be read.
use super::{MAX_RECENT, SavedSearch, Settings, with_suffix};
use crate::location::same_path;
use parking_lot::Mutex;
use serde_json::{Map, Value};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long another program (virus scanner, backup) may keep the file to itself.
const PATIENCE: Duration = Duration::from_millis(400);
/// How long to try when the lock cannot be made, for whatever reason.
const TURN: Duration = Duration::from_secs(2);
/// How long other windows may take to save. On a slow drive several of them need more than a moment. A window that has
/// crashed holds nobody up, as the system then removes its lock.
const OTHERS: Duration = Duration::from_secs(15);

/// State of the settings when this window last agreed with the file; shared by all copies, so that a copy can be saved on
/// a worker. Empty for settings that were never loaded: they simply replace the file.
#[derive(Clone, Debug, Default)]
pub struct Origin {
    pub(super) agreed: Option<Arc<Mutex<Settings>>>,
    unread: bool,
}

impl Origin {
    pub(super) fn of(settings: &Settings, unread: bool) -> Self {
        let agreed = Some(Arc::new(Mutex::new(settings.clone())));
        Self { agreed, unread }
    }
    /// There is a file, but it could not be read: these are not the user's settings.
    pub fn is_unread(&self) -> bool {
        self.unread
    }
}

/// Bookkeeping, not a setting.
impl PartialEq for Origin {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// `None`: there is no such file.
pub(crate) fn read(file: &Path) -> io::Result<Option<Vec<u8>>> {
    let begin = Instant::now();
    loop {
        match std::fs::read(file) {
            Ok(bytes) => return Ok(Some(bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if begin.elapsed() >= PATIENCE => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Keeps other windows from saving between our reading and writing. Without it after a while: saving matters more. Too early
/// would be a loss, though, since the other window then writes over what we have saved.
pub fn take_turn(file: &Path) -> Option<Turn> {
    let lock = with_suffix(file, ".lock");
    let begin = Instant::now();
    // While a lock is being removed the system says "denied" for a moment, so only that alone for a while counts.
    let mut denied = begin;
    loop {
        match exclusive(&lock) {
            Ok(turn) => return Some(turn),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(e) if is_taken(&e) => denied = Instant::now(),
            Err(_) => {}
        }
        if denied.elapsed() >= TURN || begin.elapsed() >= OTHERS {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The same without waiting.
pub fn try_turn(file: &Path) -> Option<Turn> {
    exclusive(&with_suffix(file, ".lock")).ok()
}

/// Another window has the lock.
fn is_taken(e: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    e.kind() == io::ErrorKind::WouldBlock
        || cfg!(windows) && e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

/// The lock file, which the system deletes when it is closed.
#[cfg(windows)]
pub type Turn = File;

#[cfg(windows)]
fn exclusive(lock: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(DELETE_ON_CLOSE)
        .open(lock)
}

/// The lock file; it goes when this is dropped.
#[cfg(unix)]
pub struct Turn {
    path: PathBuf,
    _file: File,
}

#[cfg(unix)]
impl Drop for Turn {
    fn drop(&mut self) {
        // Still locked, so it is ours that is removed.
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn exclusive(lock: &Path) -> io::Result<Turn> {
    use std::os::unix::fs::MetadataExt;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)?;
    file.try_lock()?;
    // The one who had it before has removed it; by now somebody else may have created and locked a new one.
    let is_current = std::fs::metadata(lock).is_ok_and(|now| {
        file.metadata()
            .is_ok_and(|ours| (ours.dev(), ours.ino()) == (now.dev(), now.ino()))
    });
    if !is_current {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok(Turn {
        path: lock.to_path_buf(),
        _file: file,
    })
}

/// The file's content with the changes that `mine` has made since `base`.
pub(super) fn merge(
    base: &Settings,
    mine: &Settings,
    file: Map<String, Value>,
) -> io::Result<Value> {
    let theirs = Settings::from_fields(file.clone());
    let fields = |s: &Settings| match serde_json::to_value(s) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Ok(Map::new()),
        Err(e) => Err(io::Error::from(e)),
    };
    let (old, new) = (fields(base)?, fields(mine)?);
    // Fields of newer versions stay.
    let mut out = file;
    out.extend(fields(&theirs)?);
    out.extend(
        new.into_iter()
            .filter(|(name, value)| old.get(name) != Some(value)),
    );

    let mut lists = theirs.clone();
    let folders = |base: &[PathBuf], mine: &[PathBuf], theirs: &[PathBuf]| {
        joined(base, mine, theirs, |a, b| same_path(a, b))
    };
    lists.pinned = folders(&base.pinned, &mine.pinned, &theirs.pinned);
    lists.content_folders = folders(
        &base.content_folders,
        &mine.content_folders,
        &theirs.content_folders,
    );
    lists.saved_searches = searches(
        &base.saved_searches,
        &mine.saved_searches,
        &theirs.saved_searches,
    );
    lists.recent_folders = recent(
        &base.recent_folders,
        &mine.recent_folders,
        &theirs.recent_folders,
    );
    // Forgotten here, for all windows. In a full list, entries also disappear because newer ones push them out.
    if mine.folder_views.len() < super::MAX_FOLDER_VIEWS {
        for key in base.folder_views.keys() {
            if !mine.folder_views.contains_key(key) {
                lists.folder_views.remove(key);
                lists.folder_view_order.retain(|k| k != key);
            }
        }
    }
    for key in &mine.folder_view_order {
        let view = mine.folder_views.get(key);
        if view != base.folder_views.get(key)
            && let Some(view) = view
        {
            lists.folder_views.insert(key.clone(), view.clone());
            lists.folder_view_order.retain(|k| k != key);
            lists.folder_view_order.push(key.clone());
        }
    }
    lists.sanitize();
    let mut lists = fields(&lists)?;
    for name in [
        "pinned",
        "content_folders",
        "recent_folders",
        "saved_searches",
        "folder_views",
        "folder_view_order",
    ] {
        out.extend(lists.remove_entry(name));
    }
    Ok(Value::Object(out))
}

fn has(list: &[PathBuf], path: &Path) -> bool {
    list.iter().any(|p| same_path(p, path))
}

/// One list out of what two windows have made of `base`.
fn joined<T: Clone>(base: &[T], mine: &[T], theirs: &[T], same: impl Fn(&T, &T) -> bool) -> Vec<T> {
    let has = |list: &[T], item: &T| list.iter().any(|i| same(i, item));
    let kept = |list: &[T], other: &[T]| -> Vec<T> {
        list.iter().filter(|i| has(other, i)).cloned().collect()
    };
    let (before, after) = (kept(base, mine), kept(mine, base));
    let reordered = before.iter().zip(&after).any(|(a, b)| !same(a, b));
    // The order comes from whoever has changed it, the members from both.
    let (lead, follow) = if reordered {
        (mine, theirs)
    } else {
        (theirs, mine)
    };
    let mut out: Vec<T> = Vec::new();
    for item in lead.iter().chain(follow) {
        // Removed on one side: it was there, and one of them doesn't have it any more.
        let removed = has(base, item) && !(has(mine, item) && has(theirs, item));
        if !removed && !has(&out, item) {
            out.push(item.clone());
        }
    }
    out
}

fn searches(
    base: &[SavedSearch],
    mine: &[SavedSearch],
    theirs: &[SavedSearch],
) -> Vec<SavedSearch> {
    let mut out = joined(base, mine, theirs, SavedSearch::is_same);
    for search in &mut out {
        let name = |list: &[SavedSearch]| {
            let found = list.iter().find(|s| s.is_same(search));
            found.map(|s| s.name.clone())
        };
        let here = name(mine);
        // Named in this window since.
        if let Some(here) = here.filter(|here| name(base).as_ref() != Some(here)) {
            search.name = here;
        }
    }
    out
}

/// Most recent first. What this window has visited since goes in front.
fn recent(base: &[PathBuf], mine: &[PathBuf], theirs: &[PathBuf]) -> Vec<PathBuf> {
    // Visiting moves a folder to the front; the rest keeps its order.
    let untouched = |visited: usize| {
        let (new, rest) = mine.split_at(visited);
        let left = base.iter().filter(|p| !has(new, p));
        rest.len() <= base.len() && rest.iter().zip(left).all(|(a, b)| same_path(a, b))
    };
    let visited = (0..=mine.len())
        .find(|&n| untouched(n))
        .unwrap_or(mine.len());
    let mut out: Vec<PathBuf> = mine[..visited].to_vec();
    let forgotten = |p: &Path| mine.len() < MAX_RECENT && has(base, p) && !has(mine, p);
    for p in theirs {
        if out.len() < MAX_RECENT && !has(&out, p) && !forgotten(p) {
            out.push(p.clone());
        }
    }
    out
}

/// Fields of a settings file; `None` if it is damaged.
pub(crate) fn parse(bytes: &[u8]) -> Option<Map<String, Value>> {
    let json = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match serde_json::from_slice(json) {
        Ok(Value::Object(fields)) => Some(fields),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{FolderView, ThemeChoice};
    use super::*;
    use crate::view::ViewMode;
    use std::collections::HashSet;
    use tempfile::{TempDir, tempdir};

    fn list(names: &str) -> Vec<PathBuf> {
        names
            .chars()
            .map(|c| PathBuf::from(format!(r"C:\{c}")))
            .collect()
    }
    fn text(paths: &[PathBuf]) -> String {
        paths
            .iter()
            .filter_map(|p| p.to_str()?.chars().last())
            .collect()
    }
    fn start(settings: Settings) -> (TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        let file = dir.path().join("settings.json");
        settings.save(&file).unwrap();
        (dir, file)
    }

    #[test]
    fn pins_of_both_windows() {
        let same = |a: &PathBuf, b: &PathBuf| same_path(a, b);
        let merged =
            |base, mine, theirs| text(&joined(&list(base), &list(mine), &list(theirs), same));
        assert_eq!(merged("ab", "abc", "abd"), "abdc", "both added one");
        assert_eq!(merged("abc", "ab", "abcd"), "abd", "mine removed one");
        assert_eq!(merged("abc", "abcd", "ac"), "acd", "theirs removed one");
        assert_eq!(merged("abc", "cab", "abcd"), "cabd", "mine sorted them");
        assert_eq!(merged("abc", "abc", "cba"), "cba", "theirs sorted them");
        assert_eq!(merged("", "a", "a"), "a");
        assert_eq!(merged("ab", "", "ab"), "");
    }

    #[test]
    fn recent_folders_of_both_windows() {
        let merged = |base, mine, theirs| text(&recent(&list(base), &list(mine), &list(theirs)));
        assert_eq!(merged("abc", "xabc", "yabc"), "xyabc");
        assert_eq!(merged("abc", "cab", "yabc"), "cyab");
        assert_eq!(merged("abc", "abc", "yabc"), "yabc", "nothing visited here");
        assert_eq!(merged("abc", "ab", "abc"), "ab", "removed here");
        assert_eq!(merged("", "a", ""), "a");
    }

    #[test]
    fn two_windows_share_a_file() {
        let (_dir, file) = start(Settings {
            pinned: list("ab"),
            ..Settings::default()
        });
        let (mut one, mut two) = (Settings::load(&file), Settings::load(&file));
        one.theme = ThemeChoice::Dark;
        one.pinned.push(r"C:\c".into());
        let view = |mode| FolderView {
            mode,
            ..FolderView::default()
        };
        one.remember_view(Path::new(r"C:\one"), view(ViewMode::Tiles));
        two.compact = true;
        two.pinned.remove(0);
        one.content_folders = list("x");
        two.content_folders = list("y");
        two.note_recent(Path::new(r"C:\two"));
        two.remember_view(Path::new(r"C:\two"), view(ViewMode::List));
        one.save(&file).unwrap();
        two.save(&file).unwrap();
        let both = Settings::load(&file);
        assert!(both.theme == ThemeChoice::Dark && both.compact);
        assert_eq!(text(&both.pinned), "bc");
        assert_eq!(text(&both.content_folders), "xy");
        assert_eq!(both.recent_folders.len(), 1);
        assert_eq!(both.view_for(Path::new(r"C:\one")).mode, ViewMode::Tiles);
        assert_eq!(both.view_for(Path::new(r"C:\two")).mode, ViewMode::List);
        // The last change wins, not the last one to save.
        two.theme = ThemeChoice::Light;
        two.save(&file).unwrap();
        one.show_hidden = true;
        one.save(&file).unwrap();
        let both = Settings::load(&file);
        assert!(both.theme == ThemeChoice::Light && both.show_hidden);
        assert_eq!(text(&both.pinned), "bc", "\"a\" does not come back");
    }

    #[test]
    fn searches_of_both_windows() {
        let search = |name: &str, query: &str| SavedSearch {
            name: name.into(),
            root: None,
            query: query.into(),
        };
        let (_dir, file) = start(Settings {
            saved_searches: vec![search("a", "a"), search("b", "b"), search("c", "c")],
            ..Settings::default()
        });
        let (mut one, mut two) = (Settings::load(&file), Settings::load(&file));
        assert!(one.save_search(search("mine", "x")));
        one.saved_searches.remove(0);
        assert!(one.save_search(search("photos", "b")));
        assert!(two.save_search(search("theirs", "y")));
        assert!(two.save_search(search("music", "c")));
        two.save(&file).unwrap();
        one.save(&file).unwrap();
        let both = Settings::load(&file).saved_searches;
        let both: Vec<_> = both.iter().map(|s| (&*s.name, &*s.query)).collect();
        assert_eq!(
            both,
            [
                ("photos", "b"),
                ("music", "c"),
                ("theirs", "y"),
                ("mine", "x")
            ]
        );
    }

    #[test]
    fn fields_of_a_newer_version_stay() {
        let (_dir, file) = start(Settings::default());
        let mut s = Settings::load(&file);
        std::fs::write(&file, r#"{"tomorrow": [1], "compact": true}"#).unwrap();
        s.show_hidden = true;
        s.save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("tomorrow"));
        let s = Settings::load(&file);
        assert!(s.compact && s.show_hidden);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_file_is_never_overwritten_with_defaults() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_dir, file) = start(Settings {
            pinned: list("p"),
            compact: true,
            ..Settings::default()
        });
        let lock = || {
            OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&file)
                .unwrap()
        };
        let guard = lock();
        let mut s = Settings::load(&file);
        assert!(s.pinned.is_empty() && s.origin.is_unread());
        s.show_hidden = true;
        s.pinned.push(r"C:\q".into());
        assert!(s.save(&file).is_err(), "still unreadable");
        drop(guard);
        s.save(&file).unwrap();
        let now = Settings::load(&file);
        assert!(now.compact && now.show_hidden);
        assert_eq!(text(&now.pinned), "pq");

        // A short lock is waited for.
        let guard = lock();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(guard);
        });
        assert_eq!(text(&Settings::load(&file).pinned), "pq");
        release.join().unwrap();
    }

    /// The drive is slow or busy: it takes the other window seconds to save.
    #[test]
    fn a_slow_window_is_waited_for() {
        let (_dir, file) = start(Settings::default());
        let mut mine = Settings::load(&file);
        let turn = take_turn(&file).unwrap();
        let before = read(&file).unwrap().and_then(|b| parse(&b)).unwrap();
        let slow = std::thread::spawn({
            let file = file.clone();
            move || {
                std::thread::sleep(TURN + Duration::from_millis(700));
                let mut fields = before;
                fields.insert("pinned".into(), serde_json::json!([r"C:\a"]));
                std::fs::write(&file, serde_json::to_vec(&fields).unwrap()).unwrap();
                drop(turn);
            }
        });
        mine.pinned.push(r"C:\b".into());
        mine.save(&file).unwrap();
        slow.join().unwrap();
        let both = Settings::load(&file).pinned;
        assert_eq!(text(&both), "ab");
    }

    #[test]
    fn many_windows_at_once_lose_nothing() {
        let (dir, file) = start(Settings::default());
        std::thread::scope(|scope| {
            for i in 0..6 {
                let file = &file;
                scope.spawn(move || {
                    let mut s = Settings::load(file);
                    for k in 0..5 {
                        s.pinned.push(format!(r"C:\{i}\{k}").into());
                        s.save(file).unwrap();
                    }
                });
            }
        });
        let all: HashSet<PathBuf> = Settings::load(&file).pinned.into_iter().collect();
        assert_eq!(all.len(), 30);
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no lock or temp files left"
        );
    }
}
