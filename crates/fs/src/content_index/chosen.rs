//! Which folders are to be indexed, as all windows see it: a small file next to the index files. The settings that a window
//! has in its memory may be older. Whoever wants to put an index file in its place asks here first, under the same lock
//! under which folders are taken from the list, so that nothing comes back that somebody has removed.
use super::build::UNFINISHED;
use super::{INDEX, system};
use fx_core::location::same_path;
use fx_core::settings::{take_turn, try_turn};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LIST: &str = "folders";
const NEW_LIST: &str = "folders-new";
/// How long to wait for others to let go of their files. They look every second.
const PATIENCE: Duration = Duration::from_secs(30);

fn is_ours(path: &Path) -> bool {
    let is_lock = path.extension().is_some_and(|e| e == "lock");
    let name = if is_lock {
        path.file_stem()
    } else {
        path.file_name()
    };
    path.extension().is_some_and(|e| e == INDEX)
        || [LIST, NEW_LIST, UNFINISHED]
            .iter()
            .any(|ours| name.is_some_and(|n| n == *ours))
}

fn files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|e| e.path())
}

fn has(list: &[PathBuf], folder: &Path) -> bool {
    list.iter().any(|f| same_path(f, folder))
}

/// `None`: the index has been switched off.
fn read(dir: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    match std::fs::read_to_string(dir.join(LIST)) {
        // No name has a zero in it.
        Ok(text) => Ok(Some(
            text.split_terminator('\0').map(PathBuf::from).collect(),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn write(dir: &Path, folders: &[PathBuf]) -> io::Result<()> {
    let text: String = folders
        .iter()
        .filter_map(|f| f.to_str())
        .flat_map(|f| [f, "\0"])
        .collect();
    std::fs::write(dir.join(NEW_LIST), text)?;
    std::fs::rename(dir.join(NEW_LIST), dir.join(LIST))
}

/// Not certain, but good enough to decide whether to go on with something.
pub(super) fn is_chosen(dir: &Path, folder: &Path) -> bool {
    match read(dir) {
        Ok(list) => list.is_some_and(|l| has(&l, folder)),
        Err(_) => true,
    }
}

/// `work` is only done if the folder is on the list, and nobody can take it from there meanwhile.
pub(super) fn while_chosen(
    dir: &Path,
    folder: &Path,
    work: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let _turn = take_turn(&dir.join(LIST)).ok_or(io::ErrorKind::WouldBlock)?;
    if !read(dir)?.is_some_and(|l| has(&l, folder)) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    work()
}

/// These folders are to be indexed from now on; the files of all others are deleted. `before`: what this window had until
/// now. Then only the difference counts, as other windows may have changed the list as well, or switched the index off. A
/// folder that is not there at the moment, such as one on a drive that is not connected, loses its index and gets a new one
/// later.
pub fn choose(dir: &Path, before: Option<&[PathBuf]>, folders: &[PathBuf]) {
    // The files of the user are not to be written with the rights of an administrator, but what is not wanted has to go.
    if system::is_elevated() && !dir.is_dir() {
        return;
    }
    let file_of = |folder: &Path| system::place(folder).map(|p| super::path(dir, p));
    // A drive in the network may take long to answer, and nobody is to wait for the list meanwhile.
    let known = read(dir).ok().flatten().unwrap_or_default();
    let known = known.into_iter().chain(folders.iter().cloned());
    let known: Vec<_> = known.map(|f| (file_of(&f), f)).collect();
    let mut turn = None;
    // Somebody may be deleting the folder at this moment.
    for _ in 0..3 {
        let _ = std::fs::create_dir_all(dir);
        turn = take_turn(&dir.join(LIST));
        if turn.is_some() {
            break;
        }
    }
    let list = match (before, read(dir)) {
        (Some(before), list) => {
            // Without a list, those that this window had before are not wanted any more either.
            let mut list = list.ok().flatten().unwrap_or_default();
            list.retain(|f| !has(before, f) || has(folders, f));
            let new = folders.iter().filter(|f| !has(before, f));
            for folder in new {
                if !has(&list, folder) {
                    list.push(folder.clone());
                }
            }
            list
        }
        (None, _) => folders.to_vec(),
    };
    if list.is_empty() {
        drop(turn);
        return forget(dir);
    }
    if write(dir, &list).is_err() {
        // Better none than those that were wanted before.
        let _ = std::fs::remove_file(dir.join(LIST));
    }
    let wanted: Vec<PathBuf> = list
        .iter()
        .filter_map(|f| match known.iter().find(|(_, k)| k == f) {
            Some((file, _)) => file.clone(),
            // Added by another window just now.
            None => file_of(f),
        })
        .collect();
    for path in files(dir) {
        if path.extension().is_some_and(|e| e == INDEX) && !wanted.contains(&path) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Delete everything and the folder. Other windows notice it and give up as well, which is waited for.
pub fn forget(dir: &Path) {
    let start = Instant::now();
    let mut is_first = true;
    while dir.is_dir() {
        {
            let _turn = take_turn(&dir.join(LIST));
            if !is_first && dir.join(LIST).exists() {
                // Somebody has switched it on again.
                return;
            }
            is_first = false;
            let _ = std::fs::remove_file(dir.join(LIST));
            let _ = std::fs::remove_file(dir.join(NEW_LIST));
            for path in files(dir) {
                if path.extension().is_some_and(|e| e == INDEX) {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        let unfinished = dir.join(UNFINISHED);
        if let Some(_turn) = try_turn(&unfinished) {
            let _ = std::fs::remove_file(&unfinished);
        }
        // Only if it is empty.
        if std::fs::remove_dir(dir).is_ok()
            || !files(dir).any(|f| is_ours(&f)) && files(dir).next().is_some()
            || start.elapsed() > PATIENCE
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_one_window_removes_stays_removed() {
        if system::is_elevated() {
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("app").join("index");
        let [a, b, c] = ["a", "b", "c"].map(|n| {
            let folder = t.path().join(n);
            std::fs::create_dir(&folder).unwrap();
            folder
        });
        let list = || read(&dir).unwrap().unwrap();
        choose(&dir, None, &[a.clone(), b.clone()]);
        assert_eq!(list(), [a.clone(), b.clone()]);
        let index = |f: &Path| super::super::path(&dir, system::place(f).unwrap());
        for folder in [&a, &b] {
            std::fs::write(index(folder), "").unwrap();
        }
        // One window takes a folder away, the other one still has it and adds one.
        choose(
            &dir,
            Some(&[a.clone(), b.clone()]),
            std::slice::from_ref(&b),
        );
        assert!(!index(&a).exists() && index(&b).exists());
        choose(
            &dir,
            Some(&[a.clone(), b.clone()]),
            &[a.clone(), b.clone(), c.clone()],
        );
        assert_eq!(list(), [b.clone(), c.clone()]);
        assert!(!is_chosen(&dir, &a) && is_chosen(&dir, &c));
        let put = |folder: &Path| while_chosen(&dir, folder, || std::fs::write(index(folder), ""));
        assert!(put(&a).is_err() && !index(&a).exists());
        put(&c).unwrap();

        // Somebody is still writing. That is waited for.
        let turn = try_turn(&dir.join(UNFINISHED)).unwrap();
        std::fs::write(dir.join(UNFINISHED), "x").unwrap();
        std::thread::scope(|scope| {
            let off = scope.spawn(|| forget(&dir));
            while is_chosen(&dir, &b) {
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(put(&b).is_err());
            assert!(dir.is_dir() && !off.is_finished());
            drop(turn);
            off.join().unwrap();
        });
        assert!(!dir.exists());

        // For the other window it is still switched on. Taking a folder away or adding one does not bring back the rest.
        let had = [b.clone(), c.clone()];
        choose(&dir, Some(&had), std::slice::from_ref(&b));
        assert!(!dir.exists());
        choose(&dir, Some(&had), &[b.clone(), c.clone(), a.clone()]);
        assert_eq!(list(), std::slice::from_ref(&a));
        forget(&dir);

        // What is not ours stays.
        choose(&dir, Some(&[]), std::slice::from_ref(&a));
        std::fs::write(dir.join("not ours"), "").unwrap();
        choose(&dir, Some(std::slice::from_ref(&a)), &[]);
        assert_eq!(files(&dir).collect::<Vec<_>>(), [dir.join("not ours")]);
    }
}
