mod shared;

pub use shared::{Origin, Turn, take_turn, try_turn};
pub(crate) use shared::{parse, read};

use crate::Location;
use crate::location::{same_path, storage_key};
use crate::view::{Column, GroupBy, SortSpec, ViewMode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

const MAX_FOLDER_VIEWS: usize = 2000;
const MAX_RECENT: usize = 50;
pub const MAX_SAVED_SEARCHES: usize = 100;
/// Longer ones are damage, not something anybody has typed.
const MAX_SEARCH_TEXT: usize = 4000;
const MAX_SEARCH_NAME: usize = 200;
pub const ZOOM: std::ops::RangeInclusive<f32> = 0.5..=3.0;
const COLUMN_WIDTHS: std::ops::RangeInclusive<f32> = 24.0..=4000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartWith {
    Home,
    ThisPc,
    LastSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidePane {
    None,
    Preview,
    Details,
}

/// Per-folder view, remembered like Explorer does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderView {
    pub mode: ViewMode,
    pub sort: SortSpec,
    pub group: GroupBy,
}

impl Default for FolderView {
    fn default() -> Self {
        Self {
            mode: ViewMode::Details,
            sort: SortSpec {
                column: Column::Name,
                descending: false,
            },
            group: GroupBy::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    /// As Windows itself.
    System,
    English,
    Bulgarian,
}

/// What was open next to a location of `Settings::last_session`, in a tab with two panes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SecondPane {
    /// Index into `last_session`.
    pub tab: usize,
    /// The location there. If it is another one, the two do not belong together: other windows may have saved in between.
    pub beside: Location,
    pub location: Location,
    /// This one was the left one.
    pub left: bool,
}

/// A search under a name of its own, shown in the sidebar.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedSearch {
    #[serde(default)]
    pub name: String,
    /// `None`: all drives.
    #[serde(default)]
    pub root: Option<PathBuf>,
    pub query: String,
}

impl SavedSearch {
    /// Looks for the same in the same place, whatever it is called.
    pub fn is_same(&self, other: &Self) -> bool {
        let same_root = match (&self.root, &other.root) {
            (Some(a), Some(b)) => same_path(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        same_root && self.query == other.query
    }
    pub fn location(&self) -> Location {
        Location::Search {
            root: self.root.clone(),
            query: self.query.clone(),
        }
    }
    /// One line, never empty and not endless.
    fn tidy(&mut self) {
        let line = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = line(&self.name);
        let name = if name.is_empty() {
            line(&self.query)
        } else {
            name
        };
        self.name = name.chars().take(MAX_SEARCH_NAME).collect();
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Accent colour of Windows instead of our own blue.
    pub use_system_accent: bool,
    pub language: Language,
    /// Look for a new version once a day and install it at the next start.
    pub auto_update: bool,
    pub start_with: StartWith,
    pub show_hidden: bool,
    pub show_system: bool,
    pub show_extensions: bool,
    pub show_checkboxes: bool,
    pub folders_first: bool,
    pub single_click_open: bool,
    pub compact: bool,
    pub confirm_recycle: bool,
    /// Read every copy of a file back and compare it with the original (Windows).
    pub check_copies: bool,
    pub folder_sizes: bool,
    /// Remember what is on the drives, so that searches need not read all of it (Windows).
    pub search_index: bool,
    /// Remember which words may be in the files of `content_folders`, so that searches need not read all of them.
    pub content_index: bool,
    pub content_folders: Vec<PathBuf>,
    pub side_pane: SidePane,
    pub sidebar_visible: bool,
    pub default_view: FolderView,
    /// Key: lower-cased path. Bounded (oldest dropped) to 2000.
    pub folder_views: HashMap<String, FolderView>,
    /// Keys of `folder_views`, least recently remembered first. Maintained by `remember_view` and `load`.
    pub folder_view_order: Vec<String>,
    /// Details columns in order with widths (points).
    pub columns: Vec<(Column, f32)>,
    /// Quick access.
    pub pinned: Vec<PathBuf>,
    /// Most recent first, max 50.
    pub recent_folders: Vec<PathBuf>,
    /// In the order in which they were saved, max `MAX_SAVED_SEARCHES`.
    pub saved_searches: Vec<SavedSearch>,
    pub last_session: Vec<Location>,
    /// Which of them was in front.
    pub last_tab: usize,
    /// `last_session` has the pane with the focus of each tab; these are the others.
    pub second_panes: Vec<SecondPane>,
    /// Share of the left one of two panes.
    pub pane_split: f32,
    /// Size of the whole interface, 1 = as Windows wants it.
    pub zoom: f32,
    /// x, y, w, h, maximized
    pub window: Option<(f32, f32, f32, f32, bool)>,
    /// Maintained by `load` and `save`.
    #[serde(skip)]
    pub origin: Origin,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            use_system_accent: false,
            language: Language::System,
            auto_update: true,
            start_with: StartWith::Home,
            show_hidden: false,
            show_system: false,
            show_extensions: true,
            show_checkboxes: false,
            folders_first: true,
            single_click_open: false,
            compact: false,
            confirm_recycle: false,
            check_copies: false,
            folder_sizes: false,
            search_index: true,
            content_index: false,
            content_folders: Vec::new(),
            side_pane: SidePane::None,
            sidebar_visible: true,
            default_view: FolderView::default(),
            folder_views: HashMap::new(),
            folder_view_order: Vec::new(),
            columns: vec![
                (Column::Name, 320.0),
                (Column::Modified, 150.0),
                (Column::Type, 160.0),
                (Column::Size, 90.0),
            ],
            pinned: Vec::new(),
            recent_folders: Vec::new(),
            saved_searches: Vec::new(),
            last_session: Vec::new(),
            last_tab: 0,
            second_panes: Vec::new(),
            pane_split: 0.5,
            zoom: 1.0,
            window: None,
            origin: Origin::default(),
        }
    }
}

impl Settings {
    /// Missing file -> defaults. Corrupt file -> kept aside as `<file>.bad`, defaults returned. Unknown fields ignored;
    /// one invalid field must not reset the others.
    /// A file that can't be read (locked by another program) also yields defaults, after some patience; `save` will not
    /// write these over it.
    pub fn load(file: &Path) -> Self {
        let content = shared::read(file);
        let unread = content.is_err();
        let mut settings = match content {
            Ok(Some(bytes)) => match shared::parse(&bytes) {
                Some(fields) => Self::from_fields(fields),
                None => {
                    // Best effort: with or without the backup, the program has to start.
                    let _ = std::fs::rename(file, with_suffix(file, ".bad"));
                    Self::default()
                }
            },
            Ok(None) | Err(_) => Self::default(),
        };
        settings.origin = Origin::of(&settings, unread);
        settings
    }

    fn from_fields(fields: Map<String, Value>) -> Self {
        let accepted: Map<String, Value> = fields
            .into_iter()
            .filter_map(|(name, value)| Some((name.clone(), salvage(&name, value)?)))
            .collect();
        let mut settings: Self =
            serde_json::from_value(Value::Object(accepted)).unwrap_or_default();
        settings.sanitize();
        settings
    }

    /// Re-establish the documented invariants, whatever the file said.
    fn sanitize(&mut self) {
        let mut seen = HashSet::new();
        self.columns.retain(|(column, _)| seen.insert(*column));
        for (_, width) in &mut self.columns {
            *width = width.clamp(*COLUMN_WIDTHS.start(), *COLUMN_WIDTHS.end());
        }
        if self.columns.is_empty() {
            self.columns = Self::default().columns;
        } else if !seen.contains(&Column::Name) {
            self.columns.insert(0, (Column::Name, 320.0));
        }
        self.window = self.window.filter(|&(x, y, w, h, _)| {
            [x, y, w, h].iter().all(|v| v.is_finite()) && w > 0.0 && h > 0.0
        });
        self.zoom = match self.zoom.is_finite() {
            true => self.zoom.clamp(*ZOOM.start(), *ZOOM.end()),
            false => 1.0,
        };
        self.pane_split = match self.pane_split.is_finite() {
            true => self.pane_split.clamp(0.0, 1.0),
            false => 0.5,
        };

        let mut recent: Vec<PathBuf> = Vec::new();
        for folder in std::mem::take(&mut self.recent_folders) {
            if recent.len() < MAX_RECENT && !recent.iter().any(|r| same_path(r, &folder)) {
                recent.push(folder);
            }
        }
        self.recent_folders = recent;

        let mut searches: Vec<SavedSearch> = Vec::new();
        for mut search in std::mem::take(&mut self.saved_searches) {
            let usable = !search.query.trim().is_empty() && search.query.len() <= MAX_SEARCH_TEXT;
            if usable
                && searches.len() < MAX_SAVED_SEARCHES
                && !searches.iter().any(|s| s.is_same(&search))
            {
                search.tidy();
                searches.push(search);
            }
        }
        self.saved_searches = searches;

        let mut listed = HashSet::new();
        let views = &self.folder_views;
        self.folder_view_order
            .retain(|key| views.contains_key(key) && listed.insert(key.clone()));
        let mut unlisted: Vec<String> = views
            .keys()
            .filter(|key| !listed.contains(*key))
            .cloned()
            .collect();
        unlisted.sort_unstable();
        self.folder_view_order.splice(0..0, unlisted);
        self.trim_folder_views();
    }

    /// Atomic: write a temp file next to it, flush, then rename over.
    /// Settings that came from `load` don't replace the file: what has changed in them since is brought into the file as it
    /// is now, item by item for pins, recent folders and folder views. Other windows may have saved in between. Fails, and
    /// leaves the file alone, while it can't be read.
    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let Some(origin) = &self.origin.agreed else {
            let _turn = shared::take_turn(file);
            return write(
                file,
                &serde_json::to_vec_pretty(&self.without_broken_paths())?,
            );
        };
        let mine = self.without_broken_paths();
        let mut base = origin.lock();
        let _turn = shared::take_turn(file);
        let found = shared::read(file)?;
        let fields = found.as_deref().and_then(shared::parse);
        if found.is_some() && fields.is_none() {
            let _ = std::fs::rename(file, with_suffix(file, ".bad"));
        }
        let json = match fields {
            Some(fields) => serde_json::to_vec_pretty(&shared::merge(
                &base.without_broken_paths(),
                &mine,
                fields,
            )?),
            None => serde_json::to_vec_pretty(&mine),
        }?;
        write(file, &json)?;
        *base = Self {
            origin: Origin::default(),
            ..mine
        };
        Ok(())
    }

    /// JSON cannot hold paths that are not valid Unicode; one of those must not prevent saving everything else.
    fn without_broken_paths(&self) -> Self {
        let mut copy = self.clone();
        copy.pinned.retain(|p| p.to_str().is_some());
        copy.recent_folders.retain(|p| p.to_str().is_some());
        copy.saved_searches
            .retain(|s| s.root.as_ref().is_none_or(|r| r.to_str().is_some()));
        copy.content_folders.retain(|p| p.to_str().is_some());
        copy.last_session
            .retain(|l| serde_json::to_value(l).is_ok());
        copy.second_panes
            .retain(|p| serde_json::to_value(p).is_ok());
        copy
    }

    pub fn view_for(&self, folder: &Path) -> FolderView {
        self.folder_views
            .get(&storage_key(folder))
            .unwrap_or(&self.default_view)
            .clone()
    }

    pub fn remember_view(&mut self, folder: &Path, view: FolderView) {
        let key = storage_key(folder);
        if self.folder_views.insert(key.clone(), view).is_some() {
            self.folder_view_order.retain(|k| *k != key);
        }
        self.folder_view_order.push(key);
        self.trim_folder_views();
    }

    fn trim_folder_views(&mut self) {
        let excess = self
            .folder_view_order
            .len()
            .saturating_sub(MAX_FOLDER_VIEWS);
        for key in self.folder_view_order.drain(..excess) {
            self.folder_views.remove(&key);
        }
    }

    pub fn note_recent(&mut self, folder: &Path) {
        self.recent_folders.retain(|r| !same_path(r, folder));
        self.recent_folders.insert(0, folder.to_owned());
        self.recent_folders.truncate(MAX_RECENT);
    }

    /// Adds it at the end, or gives the one that looks for the same the new name. False when there is no room.
    pub fn save_search(&mut self, mut search: SavedSearch) -> bool {
        search.tidy();
        if let Some(known) = self.saved_searches.iter_mut().find(|s| s.is_same(&search)) {
            known.name = search.name;
            return true;
        }
        let fits = self.saved_searches.len() < MAX_SAVED_SEARCHES
            && search.query.len() <= MAX_SEARCH_TEXT
            && !search.query.trim().is_empty();
        if fits {
            self.saved_searches.push(search);
        }
        fits
    }
}

/// The value itself if the field accepts it; otherwise what is left after dropping invalid list or map members.
fn salvage(field: &str, value: Value) -> Option<Value> {
    let accepts = |value: Value| {
        let single = Map::from_iter([(field.to_owned(), value)]);
        serde_json::from_value::<Settings>(Value::Object(single)).is_ok()
    };
    if accepts(value.clone()) {
        return Some(value);
    }
    let rest = match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .filter(|v| accepts(Value::Array(vec![v.clone()])))
                .collect(),
        ),
        Value::Object(members) => Value::Object(
            members
                .into_iter()
                .filter(|(k, v)| accepts(Value::Object(Map::from_iter([(k.clone(), v.clone())]))))
                .collect(),
        ),
        _ => return None,
    };
    accepts(rest.clone()).then_some(rest)
}

pub(crate) fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub(crate) fn write(file: &Path, json: &[u8]) -> io::Result<()> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = with_suffix(file, &format!(".{}-{count}.tmp", std::process::id()));
    let result = write_synced(&temp, json).and_then(|()| replace_file(&temp, file));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn write_synced(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = std::fs::File::create(file)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Virus scanners and indexers open fresh files for a moment, which makes the rename fail; give them some time.
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::path;
    use tempfile::{TempDir, tempdir};

    fn load_text(text: &str) -> (Settings, TempDir) {
        let dir = tempdir().unwrap();
        let file = dir.path().join("settings.json");
        std::fs::write(&file, text).unwrap();
        (Settings::load(&file), dir)
    }
    fn files(dir: &TempDir) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
    fn view(mode: ViewMode) -> FolderView {
        FolderView {
            mode,
            ..FolderView::default()
        }
    }

    #[test]
    fn round_trip() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("sub").join("settings.json");
        assert_eq!(Settings::load(&file), Settings::default());
        let mut s = Settings {
            theme: ThemeChoice::Dark,
            show_hidden: true,
            window: Some((-5.0, 10.0, 800.0, 600.5, true)),
            pinned: vec![r"C:\a".into()],
            last_session: vec![
                Location::Home,
                Location::Folder(r"C:\ж".into()),
                Location::Archive {
                    zip: r"C:\a.zip".into(),
                    inner: "x/y".into(),
                },
                Location::Search {
                    root: None,
                    query: "q".into(),
                },
            ],
            ..Settings::default()
        };
        s.remember_view(Path::new(r"C:\Pics"), view(ViewMode::Large));
        s.note_recent(Path::new(r"C:\Pics"));
        s.save(&file).unwrap();
        s.save(&file).unwrap();
        assert_eq!(Settings::load(&file), s);
        assert_eq!(
            std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1,
            "no temp files left"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_path_with_broken_unicode_does_not_prevent_saving() {
        use std::os::windows::ffi::OsStringExt;
        let broken = PathBuf::from(std::ffi::OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800]));
        let dir = tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let mut s = Settings {
            compact: true,
            last_session: vec![Location::Folder(broken.clone())],
            ..Settings::default()
        };
        s.note_recent(&broken);
        s.note_recent(Path::new(r"C:\ok"));
        s.save(&file).unwrap();
        let back = Settings::load(&file);
        assert!(back.compact && back.last_session.is_empty());
        assert_eq!(back.recent_folders, [PathBuf::from(r"C:\ok")]);
    }

    #[test]
    fn corrupt_file_is_kept_aside() {
        for text in ["", "{\"show_hidden\": tr", "[1,2]", "null", "\0\0\0"] {
            let (s, dir) = load_text(text);
            assert_eq!(s, Settings::default());
            assert_eq!(files(&dir), ["settings.json.bad"]);
            assert_eq!(
                std::fs::read_to_string(dir.path().join("settings.json.bad")).unwrap(),
                text
            );
        }
    }

    #[test]
    fn invalid_fields_do_not_reset_others() {
        let (s, dir) = load_text(
            "\u{feff}{\"theme\": \"Purple\", \"show_hidden\": true, \"compact\": 3, \"from_the_future\": {\"x\": 1},
              \"side_pane\": \"Details\", \"window\": [1, 2, \"x\", 4, true],
              \"default_view\": {\"mode\": \"Tiles\", \"group\": \"Nope\"},
              \"columns\": [[\"Size\", 80], [\"Rating\", 100], [\"Name\", 200], [\"Type\", null], [\"Size\", 90], [\"Created\", 1e9]],
              \"pinned\": [\"C:\\\\a\", 5, \"C:\\\\b\"],
              \"last_session\": [\"Home\", \"Nowhere\", {\"Folder\": \"C:\\\\a\"}],
              \"second_panes\": [{\"tab\": 0}, {\"tab\": 0, \"beside\": \"Home\", \"location\": \"ThisPc\", \"left\": true}],
              \"pane_split\": 7,
              \"folder_views\": {\"c:\\\\a\": {\"mode\": \"List\"}, \"c:\\\\b\": {\"mode\": \"Hologram\"}}}",
        );
        assert_eq!(files(&dir), ["settings.json"]);
        let expected = Settings {
            show_hidden: true,
            side_pane: SidePane::Details,
            default_view: view(ViewMode::Tiles),
            columns: vec![
                (Column::Size, 80.0),
                (Column::Name, 200.0),
                (Column::Created, 4000.0),
            ],
            pinned: vec![r"C:\a".into(), r"C:\b".into()],
            last_session: vec![Location::Home, Location::Folder(r"C:\a".into())],
            second_panes: vec![SecondPane {
                tab: 0,
                beside: Location::Home,
                location: Location::ThisPc,
                left: true,
            }],
            pane_split: 1.0,
            folder_views: HashMap::from([(r"c:\a".into(), view(ViewMode::List))]),
            folder_view_order: vec![r"c:\a".into()],
            ..Settings::default()
        };
        assert_eq!(s, expected);
    }

    #[test]
    fn unusable_columns_and_window_are_repaired() {
        let (s, _dir) =
            load_text(r#"{"columns": [["Size", 80]], "window": [0, 0, 0, 100, false]}"#);
        assert_eq!(s.columns, [(Column::Name, 320.0), (Column::Size, 80.0)]);
        assert_eq!(s.window, None);
        let (s, _dir) = load_text(r#"{"columns": []}"#);
        assert_eq!(s.columns, Settings::default().columns);
    }

    #[test]
    fn a_failed_save_keeps_the_old_file() {
        let dir = tempdir().unwrap();
        // A directory in place of the file makes the final rename fail.
        let file = dir.path().join("settings.json");
        std::fs::create_dir_all(file.join("occupied")).unwrap();
        assert!(Settings::default().save(&file).is_err());
        assert_eq!(files(&dir), ["settings.json"]);
        assert!(file.join("occupied").is_dir());
    }

    #[test]
    fn concurrent_saves_never_leave_a_broken_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("settings.json");
        Settings::default().save(&file).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..5 {
                        // Losing the race for the rename is acceptable, a damaged file is not.
                        let _ = Settings {
                            compact: true,
                            ..Settings::default()
                        }
                        .save(&file);
                    }
                });
            }
        });
        assert!(Settings::load(&file).compact);
        assert_eq!(files(&dir), ["settings.json"]);
    }

    #[test]
    fn folder_views_are_case_insensitive_and_bounded() {
        let mut s = Settings::default();
        assert_eq!(s.view_for(Path::new(r"C:\x")), s.default_view);
        s.remember_view(&path(r"C:\Users\Ме"), view(ViewMode::Tiles));
        assert_eq!(s.view_for(&path(r"c:\users\МЕ\")).mode, ViewMode::Tiles);
        for i in 0..MAX_FOLDER_VIEWS - 1 {
            s.remember_view(Path::new(&format!(r"C:\{i}")), view(ViewMode::List));
        }
        // Remembering again makes it the youngest.
        s.remember_view(&path(r"C:\Users\Ме"), view(ViewMode::Small));
        s.remember_view(Path::new(r"C:\new"), view(ViewMode::Large));
        assert_eq!(s.folder_views.len(), MAX_FOLDER_VIEWS);
        assert_eq!(s.folder_view_order.len(), MAX_FOLDER_VIEWS);
        assert_eq!(s.view_for(Path::new(r"C:\0")), s.default_view);
        assert_eq!(s.view_for(Path::new(r"C:\1")).mode, ViewMode::List);
        assert_eq!(s.view_for(&path(r"C:\Users\Ме")).mode, ViewMode::Small);
    }

    #[test]
    fn oversized_lists_in_the_file_are_trimmed() {
        let views: HashMap<String, FolderView> = (0..2500)
            .map(|i| (format!("c:\\{i}"), FolderView::default()))
            .collect();
        let recent: Vec<String> = (0..80)
            .flat_map(|i| [format!("C:\\{i}\\a"), format!("c:\\{i}\\A")])
            .collect();
        let (s, _dir) = load_text(
            &serde_json::json!({ "folder_views": views, "recent_folders": recent, "folder_view_order": ["c:\\7", "c:\\gone", "c:\\7"] })
                .to_string(),
        );
        assert_eq!(s.folder_views.len(), MAX_FOLDER_VIEWS);
        assert_eq!(
            s.folder_view_order.last().map(String::as_str),
            Some("c:\\7")
        );
        assert_eq!(s.recent_folders.len(), MAX_RECENT);
        assert_eq!(s.recent_folders[1], Path::new(r"C:\1\a"));
    }

    #[test]
    fn settings_of_version_0_4_load_unchanged() {
        let old = r#"{"theme": "Dark", "use_system_accent": false, "language": "Bulgarian", "auto_update": false,
            "start_with": "LastSession", "show_hidden": true, "show_system": false, "show_extensions": true,
            "show_checkboxes": true, "folders_first": true, "single_click_open": false, "compact": true,
            "confirm_recycle": true, "folder_sizes": true, "search_index": false, "side_pane": "Preview",
            "sidebar_visible": true, "pinned": ["C:\\a"], "recent_folders": ["C:\\b"],
            "last_session": ["Home", {"Search": {"root": "C:\\a", "query": "x"}}], "last_tab": 1,
            "zoom": 1.25, "window": [1.0, 2.0, 800.0, 600.0, true]}"#;
        let (s, dir) = load_text(old);
        assert!(s.saved_searches.is_empty());
        let file = dir.path().join("settings.json");
        s.save(&file).unwrap();
        let now: Map<String, Value> =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let old: Map<String, Value> = serde_json::from_str(old).unwrap();
        for (name, value) in old {
            assert_eq!(now.get(&name), Some(&value), "{name}");
        }
    }

    #[test]
    fn saved_searches() {
        let search = |name: &str, root: Option<&str>, query: &str| SavedSearch {
            name: name.into(),
            root: root.map(path),
            query: query.into(),
        };
        let dir = tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let mut s = Settings::default();
        assert!(s.save_search(search("  Big\n files ", Some(r"C:\Ж"), "size:>1gb")));
        assert!(s.save_search(search("", None, "*.pdf  x")));
        assert!(
            s.save_search(search("Huge", Some(r"c:\ж\"), "size:>1gb")),
            "the same one gets the new name"
        );
        assert!(!s.save_search(search("nothing", None, "  ")));
        let names: Vec<_> = s.saved_searches.iter().map(|s| &*s.name).collect();
        assert_eq!(names, ["Huge", "*.pdf x"]);
        s.save(&file).unwrap();
        assert_eq!(Settings::load(&file).saved_searches, s.saved_searches);
        for i in 0..200 {
            s.save_search(search("n", None, &format!("q{i}")));
        }
        assert_eq!(s.saved_searches.len(), MAX_SAVED_SEARCHES);
        assert!(!s.save_search(search("n", None, "one more")));
        assert!(s.save_search(search("known", None, "q0")));
    }

    #[test]
    fn damaged_saved_searches_do_not_harm_the_others() {
        let many: Vec<Value> = (0..150)
            .map(|i| serde_json::json!({"name": "n", "query": format!("q{i}")}))
            .collect();
        let (s, _dir) = load_text(&serde_json::json!({"saved_searches": many}).to_string());
        assert_eq!(s.saved_searches.len(), MAX_SAVED_SEARCHES);
        let long = "x".repeat(MAX_SEARCH_TEXT + 1);
        let (s, _dir) = load_text(
            &serde_json::json!({"compact": true, "saved_searches": [
                {"query": "a"}, 7, {"name": "no query"}, {"name": "b", "query": " "},
                {"name": "a again", "query": "a"}, {"name": "c", "root": 5, "query": "c"},
                {"name": "long", "query": long}, {"name": "ok", "root": "C:\\x", "query": "d", "later": 1}
            ]})
            .to_string(),
        );
        assert!(s.compact);
        let left: Vec<_> = s
            .saved_searches
            .iter()
            .map(|s| (&*s.name, &*s.query))
            .collect();
        assert_eq!(left, [("a", "a"), ("ok", "d")]);
    }

    #[test]
    fn recent_folders() {
        let mut s = Settings::default();
        for i in 0..60 {
            s.note_recent(&path(&format!(r"C:\{i}")));
        }
        s.note_recent(&path(r"C:\Dir"));
        s.note_recent(&path(r"C:\59"));
        s.note_recent(&path(r"c:\DIR\"));
        assert_eq!(s.recent_folders.len(), MAX_RECENT);
        assert_eq!(
            s.recent_folders[..3],
            [r"c:\DIR\", r"C:\59", r"C:\58"].map(path)
        );
    }
}
