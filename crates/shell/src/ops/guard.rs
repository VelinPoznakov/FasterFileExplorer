//! Places whose loss would ruin the system or the user's account.
use super::names::key;
use crate::util::{Apartment, CoStr};
use std::path::{Path, PathBuf};
use windows::Win32::UI::Shell::{
    FOLDERID_Contacts, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_Favorites, FOLDERID_Links, FOLDERID_LocalAppData, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_RoamingAppData, FOLDERID_SavedGames, FOLDERID_SavedSearches, FOLDERID_SkyDrive,
    FOLDERID_System, FOLDERID_Videos, FOLDERID_Windows, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows::core::GUID;

fn paths(ids: &[GUID]) -> Vec<PathBuf> {
    let _com = Apartment::enter();
    ids.iter()
        .filter_map(|id| {
            // SAFETY: plain call; CoStr frees the returned string.
            let path = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }.ok()?;
            Some(PathBuf::from(CoStr(path).os()))
        })
        .collect()
}

pub struct Guard {
    vital: Vec<String>,
    known: Vec<String>,
}

impl Guard {
    pub fn new() -> Self {
        let keys = |ids: &[GUID]| paths(ids).iter().map(|p| key(p)).collect();
        Self {
            vital: keys(&[
                FOLDERID_Windows,
                FOLDERID_System,
                FOLDERID_ProgramFiles,
                FOLDERID_ProgramFilesX86,
                FOLDERID_ProgramData,
                FOLDERID_Profile,
                FOLDERID_LocalAppData,
                FOLDERID_RoamingAppData,
            ]),
            known: keys(&[
                FOLDERID_Desktop,
                FOLDERID_Documents,
                FOLDERID_Downloads,
                FOLDERID_Pictures,
                FOLDERID_Music,
                FOLDERID_Videos,
                FOLDERID_Favorites,
                FOLDERID_Contacts,
                FOLDERID_Links,
                FOLDERID_SavedGames,
                FOLDERID_SavedSearches,
                FOLDERID_SkyDrive,
            ]),
        }
    }

    /// Why `path` must not be deleted or moved: it is one of those places, or contains one ("C:\Users").
    pub fn refusal(&self, path: &Path) -> Option<&'static str> {
        const VITAL: &str = "Windows needs this folder. It cannot be deleted or moved.";
        if path.file_name().is_none() {
            return Some("A whole drive cannot be deleted or moved.");
        }
        // A link to such a place is harmless; other names for it (short names, substituted drives) are not.
        let is_link =
            std::fs::symlink_metadata(crate::util::disk_path(path)).is_ok_and(|m| m.is_symlink());
        let names = [Some(key(path)), (!is_link).then(|| key(&super::real(path)))];
        let hit = |p: &String| {
            names.iter().flatten().any(|own| {
                p == own
                    || p.strip_prefix(own.as_str())
                        .is_some_and(|r| r.starts_with('\\'))
            })
        };
        self.vital.iter().any(hit).then_some(VITAL)
    }

    /// Documents, Downloads, ...: only the shell also updates where such a folder is registered.
    pub fn is_known_folder(&self, path: &Path) -> bool {
        self.known.contains(&key(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vital_places() {
        let guard = Guard::new();
        let windows = crate::util::windows_dir();
        let profile = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        for path in [
            "C:\\".into(),
            r"\\?\C:\".into(),
            windows.clone(),
            windows.join("System32"),
            PathBuf::from(windows.to_str().unwrap().to_uppercase() + "\\"),
            PathBuf::from(r"\\?\").join(&windows),
            profile.parent().unwrap().to_owned(),
            profile.clone(),
            r"C:\Program Files".into(),
            r"C:\PROGRA~1".into(),
        ] {
            assert!(guard.refusal(&path).is_some(), "{path:?}");
        }
        for path in [
            profile.join("some folder"),
            r"C:\Windows2".into(),
            r"C:\Program Files\App".into(),
        ] {
            assert_eq!(guard.refusal(&path), None, "{path:?}");
        }
        assert!(guard.is_known_folder(&paths(&[FOLDERID_Documents])[0]));
        assert!(!guard.is_known_folder(&profile));

        // A link to such a place may go.
        use crate::ops::tests::{LINKS, missing, temp};
        if missing(LINKS) {
            return;
        }
        let (_t, dir) = temp();
        let link = dir.join("link");
        assert!(super::super::fidelity::tool(
            "cmd",
            &[
                "/c",
                "mklink",
                "/J",
                link.to_str().unwrap(),
                windows.to_str().unwrap()
            ]
        ));
        assert_eq!(guard.refusal(&link), None);
        std::fs::remove_dir(&link).unwrap();
    }
}
