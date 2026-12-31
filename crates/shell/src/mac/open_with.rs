//! The programs that can open an item, as the system knows them.
use super::ops::is_in_trash;
use super::places::display_name;
use crate::types::Program;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSURL;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// The default program comes first, the others by name.
pub fn programs_for(path: &Path) -> Result<Vec<Program>, String> {
    let info = path.metadata().map_err(|e| e.to_string())?;
    autoreleasepool(|_| {
        let url =
            NSURL::from_path(path, info.is_dir(), None).ok_or("The name is not valid there.")?;
        let workspace = NSWorkspace::sharedWorkspace();
        let default = workspace.URLForApplicationToOpenURL(&url);
        let default = default.and_then(|url| url.to_file_path());
        let all = workspace.URLsForApplicationsToOpenURL(&url);
        let all = all.iter().filter_map(|url| url.to_file_path());
        Ok(list(
            default.iter().cloned().chain(all).collect(),
            default.as_deref(),
        ))
    })
}

/// Everything in the folders for programs.
pub fn all_programs() -> Vec<Program> {
    /// Some programs have a folder of their own there.
    fn collect(folder: &Path, deeper: bool, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension() == Some(OsStr::new("app")) {
                out.push(path);
            } else if deeper && entry.file_type().is_ok_and(|t| t.is_dir()) {
                collect(&path, false, out);
            }
        }
    }
    let home = std::env::home_dir().map(|h| h.join("Applications"));
    let mut paths = Vec::new();
    for folder in ["/Applications".into(), "/System/Applications".into()]
        .into_iter()
        .chain(home)
    {
        collect(&folder, true, &mut paths);
    }
    autoreleasepool(|_| list(paths, None))
}

fn list(paths: Vec<PathBuf>, default: Option<&Path>) -> Vec<Program> {
    let mut seen = HashSet::new();
    let mut all: Vec<Program> = paths
        .into_iter()
        .filter(|p| p.is_absolute() && !is_in_trash(p) && seen.insert(p.clone()))
        .map(|path| Program {
            name: display_name(&path).trim_end_matches(".app").to_owned(),
            is_default: default == Some(path.as_path()),
            path,
        })
        .collect();
    all.sort_by_cached_key(|p| (!p.is_default, p.name.to_lowercase(), p.path.clone()));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_can_be_opened() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Бележка.txt");
        std::fs::write(&file, "text").unwrap();
        let all = programs_for(&file).unwrap();
        assert!(
            all.iter().any(|p| p.path.ends_with("TextEdit.app")),
            "{all:?}"
        );
        assert_eq!(all.iter().filter(|p| p.is_default).count(), 1, "{all:?}");
        assert!(all[0].is_default);
        assert!(
            all.iter()
                .all(|p| p.path.is_absolute() && !p.name.ends_with(".app"))
        );
        let mut paths: Vec<_> = all.iter().map(|p| &p.path).collect();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), all.len());

        let folders = programs_for(dir.path()).unwrap();
        assert!(
            folders.iter().any(|p| p.path.ends_with("Finder.app")),
            "{folders:?}"
        );
        assert!(programs_for(&dir.path().join("none.txt")).is_err());
        // Nobody can open it, which is no error.
        let odd = dir.path().join("a.fxunknown7");
        std::fs::write(&odd, [0, 1, 2]).unwrap();
        programs_for(&odd).unwrap();
    }

    #[test]
    fn all_of_them() {
        let all = all_programs();
        assert!(
            all.iter().any(|p| p.path.ends_with("TextEdit.app")),
            "{all:?}"
        );
        assert!(
            all.iter().any(|p| p.path.ends_with("Terminal.app")),
            "{all:?}"
        );
        assert!(all.iter().all(|p| !p.is_default));
    }

    #[test]
    fn order() {
        let path = |name: &str| PathBuf::from(format!("/none/{name}.app"));
        let default = path("Zed");
        let all = list(
            vec![
                path("b"),
                path("A"),
                default.clone(),
                path("b"),
                "relative.app".into(),
            ],
            Some(&default),
        );
        let paths: Vec<_> = all.into_iter().map(|p| p.path).collect();
        assert_eq!(paths, [default, path("A"), path("b")]);
    }
}
