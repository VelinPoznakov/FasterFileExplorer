//! Superfluous copies of files go to the Recycle Bin (this file belongs to the engines of Windows and macOS). Right before
//! that, each is compared byte by byte with one that stays: dates do not tell everything, because programs can set them, and
//! because writing through a memory mapping may not change them at all. In doubt, the copy stays as well.
use super::Engine;
use fx_core::ops::{Compared, EqualFiles, OpRecord};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek};
use std::path::{Path, PathBuf};

/// Only so much is compared before it goes, so that not much can happen in between.
pub(super) const ROUND_FILES: usize = 200;
const ROUND_BYTES: u64 = 256 << 20;
/// Read at a time from each file.
const PIECE: usize = 1 << 20;

pub(super) const CHANGED: &str = "It has changed since it was compared, or it is gone.";
pub(super) const NOTHING_STAYS: &str =
    "The equal file that was to stay is gone, has changed, or is in use.";
pub(super) const IN_USE: &str = "It is in use, or it is the same file as the one that was to stay.";
const DENIED: &str = "Access was denied.";
const NO_BIN: &str = "It does not fit into the Recycle Bin, or its drive has none.";
const REFUSED: &str = "The item cannot be moved to the Recycle Bin.";
const GONE: &str = "It is gone, but it has not arrived in the Recycle Bin.";
const FOREVER: &str = "It was deleted for good instead of being moved to the Recycle Bin.";

#[cfg(test)]
type Hook = Box<dyn Fn(&Path) + Send>;

/// The only files that may go at the moment, each with the equal one that stays, asked again at the last possible moment.
/// While nothing has been set, anything may go.
#[derive(Default)]
pub struct Expected {
    files: Mutex<Option<HashMap<PathBuf, (Compared, Compared)>>>,
    /// Called before each answer.
    #[cfg(test)]
    pub(super) hook: Mutex<Option<Hook>>,
}

impl Expected {
    /// Pairs of what goes and what stays.
    pub(super) fn set(&self, files: &[(&Compared, &Compared)]) {
        let copy = |(file, stays): &(&Compared, &Compared)| {
            (file.path.clone(), ((*file).clone(), (*stays).clone()))
        };
        *self.files.lock() = Some(files.iter().map(copy).collect());
    }
    fn clear(&self) {
        *self.files.lock() = None;
    }
    pub fn is_set(&self) -> bool {
        self.files.lock().is_some()
    }
    /// Or why it has to stay. `None`: nobody knows which file it is.
    pub fn allows(&self, path: Option<&Path>) -> Result<(), &'static str> {
        #[cfg(test)]
        if let (Some(hook), Some(path)) = (&*self.hook.lock(), path) {
            hook(path);
        }
        let files = self.files.lock();
        let Some(files) = &*files else {
            return Ok(());
        };
        let (file, stays) = path.and_then(|p| files.get(p)).ok_or(CHANGED)?;
        let is_there = |f: &Compared| look(&f.path).is_ok_and(|now| is_as_before(&now, f));
        if !is_there(file) {
            Err(CHANGED)
        } else if !is_there(stays) {
            Err(NOTHING_STAYS)
        } else {
            Ok(())
        }
    }
}

/// The file of a group that stays, open as long as others of the group may go.
type Kept<'a> = (File, &'a Compared);

impl Engine {
    pub(super) fn recycle_copies(&self, groups: &[EqualFiles]) {
        let all = groups
            .iter()
            .flat_map(|g| g.remove.iter().map(move |f| (g, f)));
        let total = all.clone().map(|(_, f)| f.size).sum();
        let mut rest = all.peekable();
        let mut done = 0;
        let mut limits: HashMap<&Path, Option<u64>> = HashMap::new();
        let mut buffers = [Vec::new(), Vec::new()];
        while rest.peek().is_some() {
            let mut kept: Vec<Option<Kept>> = Vec::new();
            let mut group: Option<&EqualFiles> = None;
            let mut round: Vec<(&Compared, &Compared)> = Vec::new();
            let (mut tried, mut bytes) = (0, 0);
            while let Some((of, file)) = rest.next_if(|(_, f)| {
                tried == 0 || tried < ROUND_FILES && bytes + f.size <= ROUND_BYTES
            }) {
                self.shared.show(None, done, total, true);
                if !self.shared.step(&file.path) {
                    return;
                }
                if !group.is_some_and(|g| std::ptr::eq(g, of)) {
                    group = Some(of);
                    kept.push(hold(of));
                }
                let folder = file.path.parent().unwrap_or(&file.path);
                let limit = *limits.entry(folder).or_insert_with(|| limit_of(folder));
                let checked = match kept.last_mut() {
                    _ if limit.is_some_and(|l| file.size >= l) => Err(NO_BIN),
                    Some(Some(kept)) => self
                        .compare_again(file, kept, &mut buffers)
                        .map(|()| kept.1),
                    _ => Err(NOTHING_STAYS),
                };
                match checked {
                    Ok(_) if self.shared.cancelled() => return,
                    Ok(stays) => round.push((file, stays)),
                    Err(why) => self.shared.error(&file.path, why),
                }
                tried += 1;
                bytes += file.size;
                done += file.size;
            }
            if !round.is_empty() {
                self.shared.expected.set(&round);
                self.recycle_round(round.iter().map(|(f, _)| f.path.clone()).collect());
                self.shared.expected.clear();
            }
            drop(kept);
            if self.shared.cancelled() {
                return;
            }
        }
    }

    /// Whether the file may go. Also `Ok` when cancelled.
    fn compare_again(
        &self,
        file: &Compared,
        kept: &mut Kept,
        buffers: &mut [Vec<u8>; 2],
    ) -> Result<(), &'static str> {
        let (stays, known) = kept;
        let mut copy = open_copy(&file.path).map_err(|e| match e.kind() {
            _ if is_in_use(&e) => IN_USE,
            ErrorKind::PermissionDenied => DENIED,
            _ => CHANGED,
        })?;
        if !is_as_before(&copy, file) {
            return Err(CHANGED);
        }
        let go_on = || self.shared.checkpoint();
        match are_equal(&mut copy, stays, file.size, buffers, &go_on) {
            Ok(None) => return Ok(()),
            Ok(Some(true)) => {}
            Ok(Some(false)) | Err(_) => return Err(CHANGED),
        }
        if !is_as_before(stays, known) {
            return Err(NOTHING_STAYS);
        }
        is_as_before(&copy, file).then_some(()).ok_or(CHANGED)
    }

    fn recycle_round(&self, mut left: Vec<PathBuf>) {
        while !left.is_empty() && !self.shared.cancelled() {
            let (records, errors) = (self.shared.record_count(), self.shared.error_count());
            self.recycle(&left);
            let records = self.shared.take_records_since(records);
            let mut dealt_with = self.shared.failed_since(errors);
            dealt_with.extend(records.iter().filter_map(|r| match r {
                OpRecord::Recycled { original, .. }
                | OpRecord::DeletedForever { path: original } => Some(original.clone()),
                _ => None,
            }));
            for record in records {
                if let OpRecord::DeletedForever { path } = &record {
                    self.shared.error(path, FOREVER);
                }
                self.shared.record(record);
            }
            let before = left.len();
            left.retain(|path| !dealt_with.contains(path));
            let stuck = left.len() == before;
            // After the first item that the Recycle Bin does not take, Windows leaves out all others without a word.
            left.retain(|path| {
                let gone = std::fs::symlink_metadata(on_disk(path))
                    .is_err_and(|e| e.kind() == ErrorKind::NotFound);
                if gone {
                    self.shared.error(path, GONE);
                } else if stuck && !self.shared.cancelled() {
                    let why = self.shared.expected.allows(Some(path)).err();
                    self.shared.error(path, why.unwrap_or(REFUSED));
                }
                !gone && !stuck
            });
        }
    }
}

/// Opens a file that stays so that, on Windows, nobody can write to it, rename or delete it for as long as it is open.
fn hold(group: &EqualFiles) -> Option<Kept<'_>> {
    let removed: HashSet<(u64, u128)> = group.remove.iter().map(|f| (f.volume, f.id)).collect();
    group.keep.iter().find_map(|known| {
        if removed.contains(&(known.volume, known.id)) {
            return None;
        }
        let file = open_kept(&known.path).ok()?;
        is_as_before(&file, known).then_some((file, known))
    })
}

/// `None` when cancelled.
fn are_equal(
    a: &mut File,
    b: &mut File,
    size: u64,
    [left, right]: &mut [Vec<u8>; 2],
    go_on: &dyn Fn() -> bool,
) -> io::Result<Option<bool>> {
    a.rewind()?;
    b.rewind()?;
    let (mut a, mut b) = (a.take(size), b.take(size));
    let mut read = 0;
    while read < size {
        if !go_on() {
            return Ok(None);
        }
        for (file, buffer) in [(&mut a, &mut *left), (&mut b, &mut *right)] {
            buffer.clear();
            file.by_ref().take(PIECE as u64).read_to_end(buffer)?;
        }
        if left != right || left.is_empty() {
            return Ok(Some(false));
        }
        read += left.len() as u64;
    }
    Ok(Some(true))
}

fn is_as_before(file: &File, before: &Compared) -> bool {
    facts(file, &before.path).is_some_and(|now| now == *before)
}

fn on_disk(path: &Path) -> PathBuf {
    #[cfg(windows)]
    return crate::util::disk_path(path);
    #[cfg(not(windows))]
    path.to_owned()
}

/// Of the Recycle Bin for this folder. Tests have one of their own.
fn limit_of(folder: &Path) -> Option<u64> {
    if cfg!(test) {
        None
    } else {
        crate::bin_limit::bin_limit(folder)
    }
}

#[cfg(windows)]
mod system {
    use super::super::held::facts_of;
    use super::*;
    use fx_core::entry::{ATTR_OFFLINE, ATTR_RECALL_ON_DATA_ACCESS, ATTR_RECALL_ON_OPEN};
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Foundation::{ERROR_SHARING_VIOLATION, GENERIC_READ};
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_NO_RECALL, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
    };

    pub fn open_kept(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL.0)
            .open(on_disk(path))
    }

    /// Asks for the right to delete as well. That is refused if the path leads to the file that stays, in whatever way.
    pub fn open_copy(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(GENERIC_READ.0 | DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL.0)
            .open(on_disk(path))
    }

    pub fn look(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL.0)
            .open(on_disk(path))
    }

    pub fn is_in_use(error: &io::Error) -> bool {
        error.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32)
    }

    /// `None`: not a file whose content is on this computer, or nobody can say which one it is.
    pub fn facts(file: &File, path: &Path) -> Option<Compared> {
        const CLOUD: u32 = ATTR_OFFLINE | ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN;
        let facts = facts_of(file).ok()?;
        let fine = facts.id.is_known() && !facts.is_dir() && facts.attrs & CLOUD == 0;
        fine.then(|| Compared {
            path: path.to_owned(),
            size: facts.size,
            modified: facts.modified,
            changed: facts.changed,
            volume: facts.id.volume,
            id: facts.id.number(),
        })
    }
}

#[cfg(not(windows))]
mod system {
    use super::super::disk::SF_DATALESS;
    use super::*;
    use std::os::macos::fs::MetadataExt;
    use std::os::unix::fs::OpenOptionsExt;

    /// The path itself must not be a link. A pipe would let us wait.
    pub fn look(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
    }

    pub fn open_kept(path: &Path) -> io::Result<File> {
        look(path)
    }

    pub fn open_copy(path: &Path) -> io::Result<File> {
        look(path)
    }

    pub fn is_in_use(_: &io::Error) -> bool {
        false
    }

    /// `None`: not a file whose content is on this computer.
    pub fn facts(file: &File, path: &Path) -> Option<Compared> {
        let info = file.metadata().ok()?;
        let ticks = |seconds: i64, nanoseconds: i64| {
            seconds
                .checked_add(11_644_473_600)
                .and_then(|s| s.checked_mul(10_000_000)?.checked_add(nanoseconds / 100))
                .and_then(|t| u64::try_from(t).ok())
                .unwrap_or(0)
        };
        (info.is_file() && info.st_flags() & SF_DATALESS == 0).then(|| Compared {
            path: path.to_owned(),
            size: info.st_size(),
            modified: ticks(info.st_mtime(), info.st_mtime_nsec()),
            changed: ticks(info.st_ctime(), info.st_ctime_nsec()),
            volume: info.st_dev(),
            id: info.st_ino().into(),
        })
    }
}
use system::{facts, is_in_use, look, open_copy, open_kept};

/// As a search would describe the file now.
#[cfg(test)]
pub(super) fn compared(path: &Path) -> Compared {
    facts(&look(path).unwrap(), path).unwrap()
}
