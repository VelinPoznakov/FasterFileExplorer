//! Places whose loss would ruin the system or the account of the user.
use super::disk::Facts;
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const VITAL: [&str; 20] = [
    "/Applications",
    "/Library",
    "/System",
    "/System/Volumes/Data",
    "/Users",
    "/Users/Shared",
    "/Volumes",
    "/Network",
    "/bin",
    "/cores",
    "/dev",
    "/etc",
    "/opt",
    "/private/etc",
    "/private/tmp",
    "/private/var",
    "/sbin",
    "/tmp",
    "/usr",
    "/var",
];
const OF_THE_USER: [&str; 12] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Library",
    // iCloud Drive, and the folders of other services. What goes there is deleted on all devices.
    "Library/CloudStorage",
    "Library/Mobile Documents",
    "Library/Mobile Documents/com~apple~CloudDocs",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    ".Trash",
];

/// By number, because names can be written in many ways, and lead there through links.
pub struct Guard(HashSet<(i32, u64)>);

impl Guard {
    pub fn new() -> Self {
        let home = std::env::home_dir().filter(|h| h.is_absolute());
        let user = home
            .iter()
            .flat_map(|h| OF_THE_USER.map(|name| h.join(name)));
        Self::of(
            VITAL
                .iter()
                .map(PathBuf::from)
                .chain(user)
                .chain(home.clone()),
        )
    }

    /// Of these places, and of whatever contains one of them.
    pub fn of(places: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut ids = HashSet::new();
        for place in places {
            // "/etc" is a link that programs need as well.
            let real = place.canonicalize();
            for path in [Some(place), real.ok()].iter().flatten() {
                ids.extend(path.ancestors().filter_map(id));
            }
        }
        Self(ids)
    }

    /// Why this item must not be deleted or moved.
    pub fn refusal(&self, item: &Facts) -> Option<&'static str> {
        self.0
            .contains(&item.id())
            .then_some("macOS needs this folder. It cannot be deleted or moved.")
    }
}

pub fn id(path: &Path) -> Option<(i32, u64)> {
    let info = std::fs::symlink_metadata(path).ok()?;
    Some((i32::try_from(info.dev()).ok()?, info.ino()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::ops::disk::Dir;

    #[test]
    fn vital_places() {
        let guard = Guard::new();
        let facts = |path: &Path| {
            let dir = Dir::open(path.parent().unwrap()).unwrap();
            dir.stat(path.file_name().unwrap()).unwrap()
        };
        let home = std::env::home_dir().unwrap();
        for path in [
            Path::new("/Users"),
            Path::new("/usr"),
            Path::new("/etc"),
            Path::new("/private/var"),
            Path::new("/private"),
            &home,
            &home.join("Library"),
        ] {
            assert!(guard.refusal(&facts(path)).is_some(), "{path:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(guard.refusal(&facts(dir.path())), None);
        // A link to such a place may go.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert_eq!(guard.refusal(&facts(&link)), None);
    }
}
