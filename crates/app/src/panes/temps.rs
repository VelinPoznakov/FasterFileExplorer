//! Temporary copies of files opened from inside an archive: `%TEMP%\FasterFileExplorer\<process>-<time>-<number>\<file>`, on
//! macOS `~/Library/Application Support/FasterFileExplorer/opened/...`.
//!
//! Programs offer this folder when the user saves the read-only copy under another name, so it can come to hold work that
//! exists nowhere else. A list of what we have put there, with size and time, lies next to the files. Only these files are
//! ever deleted, and only unchanged; whatever else turns up stays, and the user is told where it is.
use fx_core::format::now_filetime;
use fx_core::i18n::tr;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

#[cfg_attr(windows, path = "temps/windows.rs")]
#[cfg_attr(target_os = "macos", path = "temps/macos.rs")]
mod system;

pub use system::base;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const LIST: &str = ".faster-file-explorer.json";
/// A file is given this ending right before it is examined and deleted.
const ASIDE: &str = ".removing";

/// A folder of ours. While this exists, other windows keep their hands off it.
pub struct Temp {
    dir: PathBuf,
    /// The list, held open.
    lock: Option<File>,
}

/// Folders of this session, tidied up at the end.
#[derive(Default)]
pub struct Temps(Vec<Temp>);

impl Temps {
    pub fn add(&mut self, temp: Temp) {
        self.0.push(temp);
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        self.lock = None;
        // What can't be removed now is looked at again at the next start.
        tidy(&self.dir);
    }
}

/// A new folder of our own. The list is there before anything else is.
pub fn create(base: &Path) -> io::Result<Temp> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let (process, next) = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let dir = base.join(format!("{process}-{}-{next}", now_filetime()));
    fs::create_dir_all(base)?;
    if !is_real_folder(base) {
        return Err(io::Error::other(tr(
            "the folder for temporary files is a link",
        )));
    }
    fs::create_dir(&dir)?;
    let mut temp = Temp { dir, lock: None };
    temp.write_list(&[])?;
    Ok(temp)
}

impl Temp {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Make a file that we have put there read-only, and note its final state. Without this it would never be deleted.
    pub fn keep(&mut self, file: &Path) -> io::Result<()> {
        system::protect(file)?;
        let name = file.file_name().and_then(OsStr::to_str);
        let name = name.ok_or_else(|| io::Error::other(tr("the name can't be noted")))?;
        let (size, modified) = state(&fs::symlink_metadata(file)?);
        self.write_list(&[json!({ "name": name, "size": size, "modified": modified })])
    }

    fn write_list(&mut self, files: &[Value]) -> io::Result<()> {
        self.lock = None;
        let list = self.dir.join(LIST);
        fs::write(&list, json!({ "files": files }).to_string())?;
        system::hide(&list);
        self.lock = Some(system::lock(&list)?);
        Ok(())
    }
}

/// Tidy up after sessions that have ended without doing so. Returns folders in which files of the user are left.
pub fn clean_up(base: &Path) -> Vec<PathBuf> {
    clean_up_older(base, DAY)
}

fn clean_up_older(base: &Path, age: Duration) -> Vec<PathBuf> {
    let mut left = Vec::new();
    if !is_real_folder(base) {
        return left;
    }
    for entry in fs::read_dir(base).into_iter().flatten().flatten() {
        let dir = entry.path();
        if !is_ours(&dir) || system::is_locked(&dir.join(LIST)) {
            continue;
        }
        let old = fs::symlink_metadata(&dir)
            .and_then(|m| m.modified())
            .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d >= age));
        if old {
            tidy(&dir);
        }
        if has_work(&dir) {
            left.push(dir);
        }
    }
    left
}

/// The user knows about this folder now.
pub fn acknowledge(dir: &Path) {
    let list = dir.join(LIST);
    if is_ours(dir)
        && let Some(mut content) = read_list(dir)
    {
        content["told"] = json!(true);
        system::show(&list);
        let _ = fs::write(&list, content.to_string());
        system::hide(&list);
    }
}

fn read_list(dir: &Path) -> Option<Value> {
    let content: Value = serde_json::from_slice(&fs::read(dir.join(LIST)).ok()?).ok()?;
    content.get("files")?.is_array().then_some(content)
}

/// Delete our own unchanged files, then the folder if nothing is left in it.
fn tidy(dir: &Path) {
    if !is_ours(dir) {
        return;
    }
    if let Some(list) = read_list(dir) {
        for file in list["files"].as_array().into_iter().flatten() {
            let name = file["name"].as_str().unwrap_or_default();
            // Never anything outside of the folder, whatever the list says.
            if Path::new(name).file_name() == Some(OsStr::new(name))
                && let (Some(size), Some(modified)) =
                    (file["size"].as_u64(), file["modified"].as_u64())
            {
                let _ = remove_unchanged(&dir.join(name), (size, modified));
            }
        }
        let only_list = fs::read_dir(dir).is_ok_and(|all| {
            all.into_iter()
                .all(|e| e.is_ok_and(|e| e.file_name() == LIST))
        });
        if only_list {
            let _ = fs::remove_file(dir.join(LIST));
        }
    }
    // Fails, as it should, when the folder is not empty.
    let _ = fs::remove_dir(dir);
}

/// First out of the way: a program that saves at this very moment then creates a new file, which is not touched.
fn remove_unchanged(file: &Path, expected: (u64, u64)) -> io::Result<()> {
    let mut aside = file.to_path_buf();
    aside.as_mut_os_string().push(ASIDE);
    if fs::symlink_metadata(&aside).is_err() {
        fs::rename(file, &aside)?;
    }
    if !system::in_use(&aside) && state(&fs::symlink_metadata(&aside)?) == expected {
        return fs::remove_file(&aside);
    }
    match fs::symlink_metadata(file) {
        // Something new has taken its place; both stay.
        Ok(_) => Ok(()),
        Err(_) => fs::rename(&aside, file),
    }
}

fn state(m: &fs::Metadata) -> (u64, u64) {
    (m.len(), system::modified(m))
}

/// Holds files that are not ours, or ours after a change, and the user has not been told yet.
fn has_work(dir: &Path) -> bool {
    let Some(list) = read_list(dir) else {
        return false;
    };
    if list["told"] == true {
        return false;
    }
    let ours = |name: &str, m: &fs::Metadata| {
        list["files"].as_array().into_iter().flatten().any(|f| {
            f["name"] == name
                && (f["size"].as_u64(), f["modified"].as_u64())
                    == (Some(m.len()), Some(system::modified(m)))
        })
    };
    fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
        let file_name = e.file_name();
        let name = file_name.to_string_lossy();
        let Ok(m) = fs::symlink_metadata(e.path()) else {
            return false;
        };
        let clutter = system::is_clutter(&file_name, &m);
        name != LIST && !clutter && !ours(name.strip_suffix(ASIDE).unwrap_or(&name), &m)
    })
}

/// Named the way `create` does it, and a folder rather than a link to one.
fn is_ours(dir: &Path) -> bool {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let parts: Vec<&str> = name.split('-').collect();
    let number = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    parts.len() == 3 && parts.iter().all(number) && is_real_folder(dir)
}

fn is_real_folder(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && !system::is_link(&m))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::ZERO;

    /// As when a file is opened from an archive.
    fn opened(base: &Path) -> (Temp, PathBuf) {
        let mut temp = create(base).unwrap();
        let copy = temp.dir().join("report.txt");
        fs::write(&copy, "from the zip").unwrap();
        temp.keep(&copy).unwrap();
        assert!(fs::metadata(&copy).unwrap().permissions().readonly());
        (temp, copy)
    }
    fn names(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = fs::read_dir(dir)
            .map(|d| {
                d.map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        all.retain(|n| n != LIST);
        all.sort();
        all
    }

    #[test]
    fn an_untouched_copy_goes_with_its_folder() {
        let base = tempfile::tempdir().unwrap();
        let (temp, _) = opened(base.path());
        drop(temp);
        assert!(names(base.path()).is_empty());
        // Nothing was extracted.
        drop(create(base.path()).unwrap());
        assert!(names(base.path()).is_empty());
    }

    #[test]
    fn work_saved_next_to_the_copy_is_kept_and_reported() {
        let base = tempfile::tempdir().unwrap();
        let (temp, copy) = opened(base.path());
        let dir = temp.dir().to_path_buf();
        fs::write(dir.join("report edited.txt"), "three hours of work").unwrap();
        assert!(
            clean_up_older(base.path(), NOW).is_empty(),
            "a session is still using it"
        );
        assert!(copy.exists());
        drop(temp);
        assert_eq!(names(&dir), ["report edited.txt"]);
        for _ in 0..2 {
            assert_eq!(
                clean_up_older(base.path(), NOW),
                std::slice::from_ref(&dir),
                "until the user has seen it"
            );
        }
        acknowledge(&dir);
        assert!(clean_up_older(base.path(), NOW).is_empty());
        assert_eq!(names(&dir), ["report edited.txt"], "still there");
        fs::remove_file(dir.join("report edited.txt")).unwrap();
        clean_up_older(base.path(), NOW);
        assert!(!dir.exists());
    }

    #[test]
    fn an_overwritten_copy_is_kept() {
        let base = tempfile::tempdir().unwrap();
        let (temp, copy) = opened(base.path());
        let dir = temp.dir().to_path_buf();
        let mut permissions = fs::metadata(&copy).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&copy, permissions).unwrap();
        fs::write(&copy, "three hours of work").unwrap();
        drop(temp);
        assert_eq!(fs::read_to_string(&copy).unwrap(), "three hours of work");
        assert_eq!(clean_up_older(base.path(), NOW), [dir]);
    }

    #[test]
    fn folders_without_a_list_are_left_alone() {
        let base = tempfile::tempdir().unwrap();
        let unknown = base.path().join("1-2-3");
        fs::create_dir(&unknown).unwrap();
        fs::write(unknown.join("x.txt"), "x").unwrap();
        clean_up_older(base.path(), NOW);
        assert_eq!(names(&unknown), ["x.txt"]);
    }

    /// What is left by a session that could not tidy up goes later.
    #[test]
    fn copies_of_a_killed_session() {
        let base = tempfile::tempdir().unwrap();
        let (mut temp, copy) = opened(base.path());
        let dir = temp.dir().to_path_buf();
        temp.lock = None;
        std::mem::forget(temp);
        assert!(clean_up_older(base.path(), DAY).is_empty() && copy.exists());
        assert!(clean_up_older(base.path(), NOW).is_empty() && !dir.exists());
    }

    /// Elsewhere the program can go on reading a deleted file.
    #[cfg(windows)]
    #[test]
    fn open_files_are_left_alone() {
        let base = tempfile::tempdir().unwrap();
        let (temp, copy) = opened(base.path());
        let dir = temp.dir().to_path_buf();
        let program = File::open(&copy).unwrap();
        drop(temp);
        assert!(copy.exists(), "back under its name");
        assert!(
            clean_up_older(base.path(), NOW).is_empty(),
            "nothing to tell"
        );
        drop(program);
        assert!(
            clean_up_older(base.path(), DAY).is_empty() && copy.exists(),
            "too young"
        );
        clean_up_older(base.path(), NOW);
        assert!(!dir.exists());
    }

    #[test]
    fn links_and_paths_leading_elsewhere_are_not_followed() {
        let root = tempfile::tempdir().unwrap();
        let (base, outside) = (root.path().join("base"), root.path().join("precious"));
        fs::create_dir_all(&base).unwrap();
        fs::create_dir(&outside).unwrap();
        let keep = outside.join("keep.txt");
        fs::write(&keep, "x").unwrap();
        let (size, modified) = state(&fs::metadata(&keep).unwrap());
        let list = |name: &str| {
            json!({ "files": [{ "name": name, "size": size, "modified": modified }] }).to_string()
        };
        fs::write(outside.join(LIST), list("keep.txt")).unwrap();
        #[cfg(target_os = "macos")]
        let link = |at: PathBuf| std::os::unix::fs::symlink(&outside, at).unwrap();
        #[cfg(windows)]
        let link = |at: PathBuf| {
            let mut mklink = std::process::Command::new("cmd");
            let done = mklink
                .args(["/c", "mklink", "/J"])
                .args([&at, &outside])
                .output();
            assert!(done.unwrap().status.success());
        };
        link(base.join("1-2-3"));
        let dir = base.join("4-5-6");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(LIST), list("../../precious/keep.txt")).unwrap();
        link(dir.join("inner"));
        clean_up_older(&base, NOW);
        assert!(keep.exists() && dir.join("inner").exists());
    }
}
