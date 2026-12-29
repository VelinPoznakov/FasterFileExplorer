//! Temporary copies of files opened from inside a .zip: `%TEMP%\FasterFileExplorer\<process>-<time>\<file>`.
use super::pool;
use fx_core::entry::ATTR_REPARSE_POINT;
use fx_core::format::now_filetime;
use std::fs;
use std::io;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

pub fn base() -> PathBuf {
    std::env::temp_dir().join("FasterFileExplorer")
}

/// Folders of this session, removed at the end.
#[derive(Default)]
pub struct Temps(Vec<PathBuf>);

impl Temps {
    pub fn add(&mut self, dir: PathBuf) {
        self.0.push(dir);
    }
}

impl Drop for Temps {
    fn drop(&mut self) {
        for dir in &self.0 {
            // Still in use: the next start after a day takes care of it.
            let _ = remove(dir);
        }
    }
}

/// A new folder of our own.
pub fn create(base: &Path) -> io::Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let (process, next) = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let dir = base.join(format!("{process}-{}-{next}", now_filetime()));
    fs::create_dir_all(base)?;
    if !is_real_folder(base) {
        return Err(io::Error::other("the folder for temporary files is a link"));
    }
    fs::create_dir(&dir)?;
    Ok(dir)
}

/// Remove what crashed or killed sessions left behind.
pub fn clean_up_later() {
    pool::run(|| clean_up(&base(), DAY));
}

fn clean_up(base: &Path, age: Duration) {
    if !is_real_folder(base) {
        return;
    }
    for entry in fs::read_dir(base).into_iter().flatten().flatten() {
        let dir = entry.path();
        let old = fs::symlink_metadata(&dir)
            .and_then(|m| m.modified())
            .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|d| d >= age));
        if old && is_ours(&dir) {
            let _ = remove(&dir);
        }
    }
}

/// Named the way `create` does it (or put aside by `remove`), and a folder rather than a link to one.
fn is_ours(dir: &Path) -> bool {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let name = name.strip_suffix(ASIDE).unwrap_or(&name);
    let parts: Vec<&str> = name.split('-').collect();
    let number = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    parts.len() == 3 && parts.iter().all(number) && is_real_folder(dir)
}

fn is_real_folder(dir: &Path) -> bool {
    fs::symlink_metadata(dir)
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & ATTR_REPARSE_POINT == 0)
}

const ASIDE: &str = ".old";

/// Windows refuses to rename a folder while anything in it is open, which tells whether it is in use.
fn remove(dir: &Path) -> io::Result<()> {
    if !is_ours(dir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut aside = dir.to_path_buf();
    if !dir.to_string_lossy().ends_with(ASIDE) {
        aside.as_mut_os_string().push(ASIDE);
        fs::rename(dir, &aside)?;
    }
    // Does not follow links.
    fs::remove_dir_all(&aside)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_old_and_unused_folders_go() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("ours");
        let foreign = base.join("not ours");
        fs::create_dir_all(&foreign).unwrap();
        let outside = root.path().join("precious");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "x").unwrap();

        let unused = create(&base).unwrap();
        fs::write(unused.join("a.txt"), "x").unwrap();
        fx_shell::launch::set_attributes(&unused.join("a.txt"), fx_core::entry::ATTR_READONLY, 0)
            .unwrap();
        let used = create(&base).unwrap();
        let file = fs::File::create(used.join("b.txt")).unwrap();
        // A link among them, named like one of ours, and one inside.
        let link = |at: &Path| {
            let done = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([at, &outside])
                .output();
            assert!(done.unwrap().status.success());
        };
        let fake = base.join("1-2-3");
        link(&fake);
        link(&unused.join("inner"));

        clean_up(&base, DAY);
        assert!(unused.exists(), "too young");
        clean_up(&base, Duration::ZERO);
        assert!(!unused.exists(), "even with a read-only file");
        assert!(used.join("b.txt").exists(), "open in a program");
        assert!(foreign.exists() && fake.exists() && outside.join("keep.txt").exists());
        drop(file);
        let mut session = Temps::default();
        session.add(used.clone());
        session.add(outside.clone());
        drop(session);
        assert!(!used.exists() && outside.join("keep.txt").exists());
        assert_eq!(fs::read_dir(&base).unwrap().count(), 2);
    }
}
