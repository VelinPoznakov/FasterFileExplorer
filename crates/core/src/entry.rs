use std::ffi::{OsStr, OsString};
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf};
use std::sync::Arc;

pub const ATTR_READONLY: u32 = 0x1;
pub const ATTR_HIDDEN: u32 = 0x2;
pub const ATTR_SYSTEM: u32 = 0x4;
pub const ATTR_DIRECTORY: u32 = 0x10;
pub const ATTR_ARCHIVE: u32 = 0x20;
pub const ATTR_REPARSE_POINT: u32 = 0x400;
pub const ATTR_COMPRESSED: u32 = 0x800;
pub const ATTR_OFFLINE: u32 = 0x1000;
pub const ATTR_ENCRYPTED: u32 = 0x4000;
pub const ATTR_PINNED: u32 = 0x8_0000;
pub const ATTR_UNPINNED: u32 = 0x10_0000;
pub const ATTR_RECALL_ON_OPEN: u32 = 0x4_0000;
pub const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// Not an attribute of Windows, which has no use for this bit: a folder that macOS shows as one file, such as a program.
pub const ATTR_PACKAGE: u32 = 0x8000_0000;

pub const REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
pub const REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

/// Folders that Finder shows as one file. It asks Launch Services, which also knows the types that installed programs
/// have declared; these are the usual ones.
pub fn is_package_name(name: &[u8]) -> bool {
    const EXTENSIONS: &[&str] = &[
        "action",
        "app",
        "appex",
        "aplibrary",
        "band",
        "bundle",
        "component",
        "download",
        "dsym",
        "fcpbundle",
        "idea",
        "imovielibrary",
        "kext",
        "key",
        "logicx",
        "mdimporter",
        "mpkg",
        "musiclibrary",
        "numbers",
        "pages",
        "photoslibrary",
        "pkg",
        "playground",
        "plugin",
        "prefpane",
        "qlgenerator",
        "rtfd",
        "saver",
        "scptd",
        "sparsebundle",
        "tvlibrary",
        "vst",
        "vst3",
        "wdgt",
        "webarchive",
        "workflow",
        "xcarchive",
        "xcdatamodeld",
        "xcodeproj",
        "xcworkspace",
        "xpc",
    ];
    match name.iter().rposition(|&b| b == b'.') {
        None | Some(0) => false,
        Some(dot) => EXTENSIONS
            .iter()
            .any(|e| e.as_bytes().eq_ignore_ascii_case(&name[dot + 1..])),
    }
}

/// Extra data for an item shown in the Recycle Bin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycleInfo {
    /// Physical path inside `$Recycle.Bin` (the `$R...` item). This is the identity of the item.
    pub physical: PathBuf,
    /// Folder it was deleted from.
    pub original_dir: PathBuf,
    /// Deletion time, FILETIME ticks (UTC).
    pub deleted: u64,
}

/// One file-system item. Kept small: folders with 100k+ entries are routine.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Display name (lossy only when the on-disk name is not valid Unicode).
    pub name: Box<str>,
    /// Exact on-disk name, present only when `name` is lossy.
    pub raw_name: Option<Box<OsStr>>,
    /// Containing folder; `None` means "the folder being listed". Set for search results.
    pub parent: Option<Arc<Path>>,
    pub size: u64,
    /// FILETIME ticks (100 ns since 1601-01-01 UTC). 0 = unknown.
    pub modified: u64,
    pub created: u64,
    pub attrs: u32,
    /// Valid only when ATTR_REPARSE_POINT is set.
    pub reparse_tag: u32,
    pub recycle: Option<Box<RecycleInfo>>,
}

impl Entry {
    pub fn new(name: &OsStr, attrs: u32, size: u64, modified: u64, created: u64) -> Self {
        let (name, raw_name) = match name.to_str() {
            Some(s) => (s.into(), None),
            None => (
                name.to_string_lossy().into_owned().into_boxed_str(),
                Some(name.into()),
            ),
        };
        Self {
            name,
            raw_name,
            parent: None,
            size,
            modified,
            created,
            attrs,
            reparse_tag: 0,
            recycle: None,
        }
    }

    #[inline]
    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    /// A folder that is meant to be opened with a program instead of being looked into (macOS).
    pub fn is_package(&self) -> bool {
        self.attrs & ATTR_PACKAGE != 0
    }
    #[inline]
    pub fn is_hidden(&self) -> bool {
        self.attrs & ATTR_HIDDEN != 0
    }
    #[inline]
    pub fn is_system(&self) -> bool {
        self.attrs & ATTR_SYSTEM != 0
    }
    #[inline]
    pub fn is_link(&self) -> bool {
        self.attrs & ATTR_REPARSE_POINT != 0
            && matches!(
                self.reparse_tag,
                REPARSE_TAG_SYMLINK | REPARSE_TAG_MOUNT_POINT
            )
    }
    /// Contents live in the cloud: reading them would trigger a download, so never do it implicitly.
    #[inline]
    pub fn is_cloud_only(&self) -> bool {
        self.attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE) != 0
    }

    /// Exact on-disk name; use this (never `name`) to build paths.
    pub fn os_name(&self) -> &OsStr {
        self.raw_name
            .as_deref()
            .unwrap_or_else(|| OsStr::new(&*self.name))
    }

    /// Full path given the folder being listed. Recycle Bin items yield their physical path.
    pub fn path(&self, dir: &Path) -> PathBuf {
        if let Some(r) = &self.recycle {
            return r.physical.clone();
        }
        let base = self.parent.as_deref().unwrap_or(dir);
        let mut s = OsString::from(base);
        let last = s.as_encoded_bytes().last();
        if last.is_some_and(|&b| !std::path::is_separator(b.into())) {
            s.push(MAIN_SEPARATOR_STR);
        }
        s.push(self.os_name());
        PathBuf::from(s)
    }

    /// Extension without the dot, original case; "" for folders, dotfiles and extension-less files.
    pub fn ext(&self) -> &str {
        if self.is_dir() {
            return "";
        }
        match self.name.rfind('.') {
            Some(i) if i > 0 => &self.name[i + 1..],
            _ => "",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let e = Entry::new("a.txt".as_ref(), 0, 0, 0, 0);
        #[cfg(windows)]
        let cases = [
            (r"C:\", r"C:\a.txt"),
            (r"C:\d", r"C:\d\a.txt"),
            (r"\\s\d", r"\\s\d\a.txt"),
            ("C:/d/", "C:/d/a.txt"),
            ("", "a.txt"),
        ];
        #[cfg(not(windows))]
        let cases = [
            ("/", "/a.txt"),
            ("/d", "/d/a.txt"),
            (r"/d\", r"/d\/a.txt"),
            ("", "a.txt"),
        ];
        for (dir, path) in cases {
            assert_eq!(e.path(Path::new(dir)).as_os_str(), path);
        }
        let found = Entry {
            parent: Some(Path::new(r"D:\x").into()),
            ..e.clone()
        };
        assert_eq!(
            found.path(Path::new(r"C:\")),
            Path::new(r"D:\x").join("a.txt")
        );
        let info = RecycleInfo {
            physical: r"C:\bin\$R1.txt".into(),
            original_dir: r"C:\d".into(),
            deleted: 1,
        };
        let recycled = Entry {
            recycle: Some(Box::new(info)),
            ..e
        };
        assert_eq!(
            recycled.path(Path::new(r"C:\")).as_os_str(),
            r"C:\bin\$R1.txt"
        );
    }

    #[test]
    fn extensions() {
        let ext = |name: &str, attrs| Entry::new(name.as_ref(), attrs, 0, 0, 0).ext().to_owned();
        assert_eq!(ext("a.TXT", 0), "TXT");
        assert_eq!(ext("a.tar.gz", 0), "gz");
        assert_eq!(ext(".gitignore", 0), "");
        assert_eq!(ext("Makefile", 0), "");
        assert_eq!(ext("dir.d", ATTR_DIRECTORY), "");
        assert_eq!(ext("", 0), "");
    }

    #[test]
    fn links_need_a_known_tag() {
        let mut e = Entry::new("l".as_ref(), ATTR_REPARSE_POINT, 0, 0, 0);
        assert!(!e.is_link(), "cloud placeholders are reparse points too");
        e.reparse_tag = REPARSE_TAG_SYMLINK;
        assert!(e.is_link());
    }

    #[cfg(windows)]
    #[test]
    fn invalid_unicode_keeps_the_exact_name() {
        use std::os::windows::ffi::OsStringExt;
        let raw = OsString::from_wide(&[0x61, 0xD800, 0x62]);
        let e = Entry::new(&raw, 0, 0, 0, 0);
        assert_eq!(&*e.name, "a\u{FFFD}b");
        assert_eq!(e.os_name(), raw);
        assert_eq!(e.path(Path::new(r"C:\")).file_name(), Some(&*raw));
    }
}
