//! Files with the same content. They are looked for in three steps, each of which leaves less to do for the next: the size
//! (known from the folders), a sample of the content, all of the content. What is reported as equal has been compared byte
//! by byte. Whoever deletes something has to do that again right before (`OpRequest::RecycleCopies`).
mod compare;
mod hash;
#[cfg_attr(windows, path = "duplicates/windows.rs")]
#[cfg_attr(target_os = "macos", path = "duplicates/macos.rs")]
mod system;
#[cfg(test)]
mod tests;

use crate::index::{At, Buffers, Known};
use crate::list::{self, RawEntry};
use crate::read;
use crate::walk::{self, Visitor};
use fx_core::CancelToken;
use fx_core::entry::{
    ATTR_HIDDEN, ATTR_OFFLINE, ATTR_PACKAGE, ATTR_RECALL_ON_DATA_ACCESS, ATTR_RECALL_ON_OPEN,
    ATTR_SYSTEM,
};
use fx_core::location::same_path;
use fx_core::ops::Compared;
use parking_lot::Mutex;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Smaller files are left out, empty ones always.
    pub min_size: u64,
    /// Also hidden items, and those whose names begin with a dot. Protected files of the system are always left out, and so
    /// is what `is_always_left_out` names.
    pub hidden: bool,
    /// Folders that are not looked into, such as that of the system.
    pub skip: Vec<PathBuf>,
    /// The drive becomes slow when several large files are read at the same time.
    pub one_by_one: bool,
}

/// Live numbers for whoever is waiting.
#[derive(Debug, Default)]
pub struct Progress {
    /// Files seen in the folders so far.
    pub files: AtomicU64,
    /// Work of the comparison; 0 while folders are still being read.
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub groups: AtomicU64,
    /// Bytes that all but one file of each group take up.
    pub spare: AtomicU64,
}

/// How a file was when it was compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: u64,
    /// Unlike the date, no program can set this one. 0 where the file system does not have it.
    changed: u64,
    volume: u64,
    id: u128,
}

struct Facts {
    stamp: Stamp,
    /// Number of names (hard links).
    links: u32,
    attrs: u32,
}

/// One of several files with the same content.
#[derive(Clone, Debug)]
pub struct Duplicate {
    pub path: PathBuf,
    /// FILETIME ticks.
    pub modified: u64,
    /// The file has further names (hard links), maybe elsewhere. Deleting one of them frees nothing.
    pub shared: bool,
    /// It carries something that is not compared, such as tags, comments or further streams.
    pub extras: bool,
    stamp: Stamp,
}

/// Files with the same content, at least two, and at least one of them is not `shared`.
#[derive(Clone, Debug)]
pub struct Group {
    /// Of each file.
    pub size: u64,
    /// In the order of their paths.
    pub files: Vec<Duplicate>,
}

impl Group {
    /// What can be freed at most: one file stays.
    pub fn spare(&self) -> u64 {
        let own = self.files.iter().filter(|f| !f.shared).count();
        self.size * own.min(self.files.len() - 1) as u64
    }
}

#[derive(Clone, Debug, Default)]
pub struct Found {
    /// The largest gain first.
    pub groups: Vec<Group>,
    /// Files looked at.
    pub files: u64,
    /// Files that could not be read.
    pub unreadable: u64,
    /// Files that changed meanwhile.
    pub changed: u64,
    pub unread_folders: u64,
}

/// Looks for files with the same content in `root` and below. Links are not followed; files that are only in the cloud are
/// left out. `None` when cancelled.
pub fn find(
    root: &Path,
    options: &Options,
    cancel: &CancelToken,
    progress: &Progress,
) -> Option<Found> {
    find_in(Known::below, root, options, cancel, progress)
}

/// `known`: finds out what is known about the folders below the root.
fn find_in(
    known: impl FnOnce(&[PathBuf]) -> (Known, Vec<Option<At>>),
    root: &Path,
    options: &Options,
    cancel: &CancelToken,
    progress: &Progress,
) -> Option<Found> {
    let (known, places) = known(&[root.to_path_buf()]);
    let finder = Finder {
        known,
        options,
        cancel,
        progress,
        files: Mutex::default(),
        unread: AtomicU64::new(0),
    };
    let start = places.into_iter().map(|at| (Arc::from(root), at)).collect();
    walk::run(&finder, start);
    if cancel.is_cancelled() {
        return None;
    }
    let mut found = Found {
        files: progress.files.load(Relaxed),
        unread_folders: finder.unread.into_inner(),
        ..Found::default()
    };
    compare::run(
        finder.files.into_inner(),
        options.one_by_one,
        cancel,
        progress,
        &mut found,
    );
    if cancel.is_cancelled() {
        return None;
    }
    found.groups.sort_unstable_by(|a, b| {
        (b.spare().cmp(&a.spare())).then_with(|| a.files[0].path.cmp(&b.files[0].path))
    });
    Some(found)
}

/// A file as its folder describes it.
struct Candidate {
    folder: Arc<Path>,
    name: Box<OsStr>,
    size: u64,
}

struct Finder<'a> {
    known: Known,
    options: &'a Options,
    cancel: &'a CancelToken,
    progress: &'a Progress,
    files: Mutex<Vec<Candidate>>,
    unread: AtomicU64,
}

struct Local {
    buffers: Buffers,
    files: Vec<Candidate>,
}

impl Finder<'_> {
    fn is_left_out(&self, raw: &RawEntry) -> bool {
        const DOT: u32 = '.' as u32;
        let starts_with_dot = raw.name.first().is_some_and(|&c| u32::from(c) == DOT);
        let hidden = raw.attrs & ATTR_HIDDEN != 0;
        // Folders with an icon of their own are often marked as "system" as well.
        let system = raw.attrs & ATTR_SYSTEM != 0 && (hidden || !raw.is_dir());
        // Finder writes these next to files on drives that cannot hold everything about them.
        let companion = !raw.is_dir() && raw.name.len() > 1 && starts_with_dot && {
            let second = raw.name[1];
            u32::from(second) == '_' as u32
        };
        if companion || raw.is_dir() && is_always_left_out(&raw.os_name()) {
            return true;
        }
        raw.is_link() || system || (hidden || starts_with_dot) && !self.options.hidden
    }

    /// Also the insides of what macOS shows as one file: they belong to a program or a document.
    fn is_closed(&self, folder: &Path, raw: &RawEntry) -> bool {
        let name = folder.file_name().unwrap_or_default();
        let is_skipped = |skip: &PathBuf| {
            let same_name = skip.file_name().unwrap_or_default();
            same_name.eq_ignore_ascii_case(name) && same_path(skip, folder)
        };
        raw.attrs & ATTR_PACKAGE != 0 || self.options.skip.iter().any(is_skipped)
    }
}

impl Visitor for Finder<'_> {
    type Task = (Arc<Path>, Option<At>);
    type Local = Local;

    fn local(&self) -> Local {
        Local {
            buffers: Buffers::new(),
            files: Vec::new(),
        }
    }

    fn run(
        &self,
        (folder, at): Self::Task,
        local: &mut Local,
        spawn: &mut dyn FnMut(&mut Vec<Self::Task>),
    ) {
        let Local { buffers, files } = local;
        let mut folders = Vec::new();
        let smallest = self.options.min_size.max(1);
        let result = self
            .known
            .enumerate(&folder, at, buffers, &|| self.stopped(), &mut |chunk| {
                let mut seen = 0;
                for raw in chunk {
                    seen += u64::from(!raw.is_dir());
                    if self.is_left_out(&raw) {
                        continue;
                    }
                    if raw.is_dir() {
                        let path = list::child(&folder, &raw.os_name());
                        if !self.is_closed(&path, &raw) {
                            folders.push((path.into(), self.known.child(at, &raw)));
                        }
                    } else if raw.size >= smallest && !is_cloud_only(raw.attrs) {
                        files.push(Candidate {
                            folder: folder.clone(),
                            name: raw.os_name().into(),
                            size: raw.size,
                        });
                    }
                }
                self.progress.files.fetch_add(seen, Relaxed);
                spawn(&mut folders);
            });
        if result.is_err() {
            self.unread.fetch_add(1, Relaxed);
        }
    }

    fn flush(&self, local: &mut Local) {
        self.files.lock().append(&mut local.files);
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// Folders in which nothing may count as a copy, whatever the options are: what has been deleted already, on any system, and
/// the stores of version control.
pub fn is_always_left_out(folder: &OsStr) -> bool {
    const NAMES: [&str; 9] = [
        "$recycle.bin",
        ".trash",
        ".trashes",
        "#recycle",
        "@recycle",
        "system volume information",
        ".git",
        ".hg",
        ".svn",
    ];
    let Some(name) = folder.to_str() else {
        return false;
    };
    let trash = name
        .get(..7)
        .is_some_and(|n| n.eq_ignore_ascii_case(".trash-"));
    trash || NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
}

fn is_cloud_only(attrs: u32) -> bool {
    attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE) != 0
}

impl Duplicate {
    /// What the engine needs in order to recognize the file.
    pub fn compared(&self) -> Compared {
        let Stamp {
            size,
            modified,
            changed,
            volume,
            id,
        } = self.stamp;
        Compared {
            path: self.path.clone(),
            size,
            modified,
            changed,
            volume,
            id,
        }
    }

    /// Fails if it is not the file that was compared, or if that has changed.
    fn open(&self) -> io::Result<File> {
        let file = read::open(&self.path)?;
        self.check(&file)?;
        Ok(file)
    }

    fn check(&self, file: &File) -> io::Result<()> {
        if system::facts(file)?.stamp == self.stamp {
            Ok(())
        } else {
            Err(changed())
        }
    }

    fn is_same_file(&self, other: &Self) -> bool {
        (self.stamp.volume, self.stamp.id) == (other.stamp.volume, other.stamp.id)
    }
}

fn changed() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
