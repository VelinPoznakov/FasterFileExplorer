//! What takes up the space below a folder: the sizes of all folders and of the largest files in each of them. It is made
//! for whole drives with millions of files, so names are kept once and paths are put together when they are needed.
use crate::index::{At, Buffers, Known};
use crate::list;
use crate::size::DirSize;
use crate::walk::{self, Visitor};
use fx_core::CancelToken;
use fx_core::entry::{ATTR_OFFLINE, ATTR_RECALL_ON_DATA_ACCESS, ATTR_RECALL_ON_OPEN};
use parking_lot::Mutex;
use std::cmp::Reverse;
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// This many files of a folder are always kept one by one,
const FEW: usize = 64;
/// up to this many if they are large. Of the others only number and total are known.
const MANY: usize = 256;
const LARGE: u64 = 1 << 20;

/// What was asked for has this number.
pub const ROOT: u32 = 0;
/// Not below any of the folders in the root.
const NO_TOP: u32 = u32::MAX;

/// Files are known by their place in a list, which changes when something is removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Item {
    Folder(u32),
    File {
        folder: u32,
        at: u32,
    },
    /// All files of this folder that are not kept one by one.
    Others(u32),
}

/// Something in a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub item: Item,
    pub bytes: u64,
}

/// Place in the list of names. Empty where there is none.
#[derive(Clone, Copy, Default)]
struct Name {
    at: u32,
    len: u16,
}

#[derive(Clone, Copy)]
struct File {
    bytes: u64,
    name: Name,
}

/// `DirSize` in less memory. There cannot be more files on a drive than these numbers can count.
#[derive(Clone, Copy, Default)]
struct Sum {
    bytes: u64,
    files: u32,
    dirs: u32,
    inaccessible: u32,
}

impl Sum {
    fn new(s: DirSize) -> Self {
        let short = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            bytes: s.bytes,
            files: short(s.files),
            dirs: short(s.dirs),
            inaccessible: short(s.inaccessible),
        }
    }

    fn add(&mut self, o: Self) {
        self.bytes = self.bytes.saturating_add(o.bytes);
        self.files = self.files.saturating_add(o.files);
        self.dirs = self.dirs.saturating_add(o.dirs);
        self.inaccessible = self.inaccessible.saturating_add(o.inaccessible);
    }

    fn subtract(&mut self, o: Self) {
        self.bytes = self.bytes.saturating_sub(o.bytes);
        self.files = self.files.saturating_sub(o.files);
        self.dirs = self.dirs.saturating_sub(o.dirs);
        self.inaccessible = self.inaccessible.saturating_sub(o.inaccessible);
    }
}

#[derive(Clone, Copy, Default)]
struct Folder {
    /// Everything below, once the tree is complete.
    sum: Sum,
    others_bytes: u64,
    others: u32,
    parent: u32,
    name: Name,
    /// Its files, largest first.
    files_at: u32,
    files_len: u16,
    /// Its folders in `Usage::children`, largest first.
    children_at: u32,
    children_len: u32,
    unread: bool,
}

impl Folder {
    fn files(&self) -> Range<usize> {
        let at = self.files_at as usize;
        at..at + usize::from(self.files_len)
    }

    fn children(&self) -> Range<usize> {
        let at = self.children_at as usize;
        at..at + self.children_len as usize
    }
}

/// The result of a scan.
pub struct Usage {
    root: PathBuf,
    folders: Vec<Folder>,
    children: Vec<u32>,
    files: Vec<File>,
    names: Vec<u8>,
    cloud: u64,
    error: Option<String>,
}

impl Usage {
    /// As it was asked for.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Why the root itself could not be read.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Size of the files that are only in the cloud and take up no space here. They are part of all sums.
    pub fn cloud(&self) -> u64 {
        self.cloud
    }

    /// Everything below a folder, without the folder itself.
    pub fn total(&self, folder: u32) -> DirSize {
        let sum = self.folder(folder).sum;
        DirSize {
            bytes: sum.bytes,
            files: sum.files.into(),
            dirs: sum.dirs.into(),
            inaccessible: sum.inaccessible.into(),
        }
    }

    pub fn bytes(&self, item: Item) -> u64 {
        match item {
            Item::Folder(id) => self.folder(id).sum.bytes,
            Item::File { at, .. } => self.files.get(at as usize).map_or(0, |f| f.bytes),
            Item::Others(id) => self.folder(id).others_bytes,
        }
    }

    /// How many files `Item::Others` of a folder stands for.
    pub fn others(&self, folder: u32) -> u64 {
        self.folder(folder).others.into()
    }

    /// The folder itself could not be read, or not completely.
    pub fn is_unread(&self, folder: u32) -> bool {
        self.folder(folder).unread
    }

    /// `None` for the root.
    pub fn parent(&self, item: Item) -> Option<u32> {
        match item {
            Item::Folder(ROOT) => None,
            Item::Folder(id) => Some(self.folder(id).parent),
            Item::File { folder, .. } | Item::Others(folder) => Some(folder),
        }
    }

    /// Whether `folder` is `of` or somewhere below it.
    pub fn is_same_or_inside(&self, folder: u32, of: u32) -> bool {
        let mut up = std::iter::successors(Some(folder), |&f| self.parent(Item::Folder(f)));
        up.any(|f| f == of)
    }

    /// Empty for the root and for `Item::Others`.
    pub fn name(&self, item: Item) -> &OsStr {
        let name = match item {
            Item::Folder(id) => self.folder(id).name,
            Item::File { at, .. } => self
                .files
                .get(at as usize)
                .map_or(Name::default(), |f| f.name),
            Item::Others(_) => Name::default(),
        };
        let at = name.at as usize;
        let bytes = self.names.get(at..at + usize::from(name.len));
        // SAFETY: `Batch::name` has put exactly the bytes of one `OsStr` there.
        unsafe { OsStr::from_encoded_bytes_unchecked(bytes.unwrap_or_default()) }
    }

    /// `None` for `Item::Others`.
    pub fn path(&self, item: Item) -> Option<PathBuf> {
        let mut names = Vec::new();
        let mut now = item;
        while let Some(up) = self.parent(now) {
            let name = self.name(now);
            // Never the path of the folder instead of the one of something in it.
            if name.is_empty() {
                return None;
            }
            names.push(name);
            now = Item::Folder(up);
        }
        let start = self.root.clone();
        Some(
            names
                .iter()
                .rev()
                .fold(start, |path, name| list::child(&path, name)),
        )
    }

    /// The opposite of `path`. Files that are not kept one by one are not found.
    pub fn find(&self, path: &Path) -> Option<Item> {
        let mut found = Item::Folder(ROOT);
        for part in path.strip_prefix(&self.root).ok()?.components() {
            let (Component::Normal(name), Item::Folder(folder)) = (part, found) else {
                return None;
            };
            let mut items = self.folders_in(folder).chain(self.files_in(folder));
            found = items.find(|&i| self.name(i) == name)?;
        }
        Some(found)
    }

    fn folder(&self, id: u32) -> &Folder {
        const NONE: &Folder = &Folder {
            sum: Sum {
                bytes: 0,
                files: 0,
                dirs: 0,
                inaccessible: 0,
            },
            others_bytes: 0,
            others: 0,
            parent: ROOT,
            name: Name { at: 0, len: 0 },
            files_at: 0,
            files_len: 0,
            children_at: 0,
            children_len: 0,
            unread: false,
        };
        self.folders.get(id as usize).unwrap_or(NONE)
    }

    fn folders_in(&self, folder: u32) -> impl Iterator<Item = Item> {
        let ids = self.children[self.folder(folder).children()].iter();
        ids.map(|&id| Item::Folder(id))
    }

    fn files_in(&self, folder: u32) -> impl Iterator<Item = Item> + use<> {
        let files = self.folder(folder).files();
        files.map(move |at| Item::File {
            folder,
            at: at as u32,
        })
    }

    /// What is in a folder, largest first; `Item::Others` is the last one.
    pub fn parts(&self, folder: u32) -> Vec<Part> {
        let part = |item| Part {
            item,
            bytes: self.bytes(item),
        };
        let mut folders = self.folders_in(folder).map(part).peekable();
        let mut files = self.files_in(folder).map(part).peekable();
        let about = self.folder(folder);
        let mut parts =
            Vec::with_capacity(about.children_len as usize + usize::from(about.files_len) + 1);
        // Both are in order already.
        while let Some(next) = match (folders.peek(), files.peek()) {
            (Some(a), Some(b)) if a.bytes < b.bytes => files.next(),
            (Some(_), _) => folders.next(),
            _ => files.next(),
        } {
            parts.push(next);
        }
        if about.others > 0 {
            parts.push(part(Item::Others(folder)));
        }
        parts
    }

    #[cfg(test)]
    pub fn memory(&self) -> usize {
        self.folders.capacity() * size_of::<Folder>()
            + self.children.capacity() * size_of::<u32>()
            + self.files.capacity() * size_of::<File>()
            + self.names.capacity()
    }

    /// The item is not there any more. Whatever was known about files in the same folder has to be asked for again.
    /// Returns whether that changed anything.
    pub fn remove(&mut self, item: Item) -> bool {
        let Some(folder) = self.parent(item) else {
            return false;
        };
        let gone = match item {
            Item::Folder(id) => {
                let range = self.folder(folder).children();
                let children = &mut self.children[range];
                let Some(at) = children.iter().position(|&c| c == id) else {
                    return false;
                };
                children[at..].rotate_left(1);
                self.folders[folder as usize].children_len -= 1;
                let mut sum = self.folder(id).sum;
                sum.dirs = sum.dirs.saturating_add(1);
                sum
            }
            Item::File { at, .. } => {
                let range = self.folder(folder).files();
                if !range.contains(&(at as usize)) {
                    return false;
                }
                self.files[at as usize..range.end].rotate_left(1);
                self.folders[folder as usize].files_len -= 1;
                Sum {
                    bytes: self.files[range.end - 1].bytes,
                    files: 1,
                    ..Sum::default()
                }
            }
            Item::Others(_) => return false,
        };
        let mut now = Some(folder);
        while let Some(id) = now {
            self.folders[id as usize].sum.subtract(gone);
            now = self.parent(Item::Folder(id));
            if let Some(up) = now {
                self.sort_children(up);
            }
        }
        true
    }

    fn sort_children(&mut self, folder: u32) {
        let range = self.folder(folder).children();
        let folders = &self.folders;
        self.children[range].sort_by_key(|&c| Reverse(folders[c as usize].sum.bytes));
    }

    /// Put together what the threads have found. The numbers of the folders are below `count`, each one higher than that of
    /// its parent.
    fn new(root: PathBuf, batch: Batch, count: u32) -> Self {
        let mut folders = vec![Folder::default(); count.max(1) as usize];
        for (id, folder) in batch.folders {
            folders[id as usize] = folder;
        }
        for id in (1..folders.len()).rev() {
            let Folder { sum, parent, .. } = folders[id];
            let parent = &mut folders[parent as usize];
            parent.sum.add(sum);
            parent.children_len += 1;
        }
        let mut next = 0;
        for folder in &mut folders {
            folder.children_at = next;
            next += std::mem::take(&mut folder.children_len);
        }
        let mut children = vec![0; next as usize];
        for id in 1..folders.len() {
            let parent = folders[id].parent as usize;
            let parent = &mut folders[parent];
            children[parent.children().end] = id as u32;
            parent.children_len += 1;
        }
        let mut usage = Self {
            root,
            folders,
            children,
            files: batch.files,
            names: batch.names,
            cloud: 0,
            error: None,
        };
        for id in 0..usage.folders.len() {
            usage.sort_children(id as u32);
        }
        usage
    }
}

// ---------------------------------------------------------------------------------------------------------------------

/// The files of one folder: the largest ones and the sum of the others.
#[derive(Clone, Default)]
struct Kept {
    files: Vec<(u64, OsString)>,
    others: u32,
    others_bytes: u64,
    /// Smaller ones certainly do not belong to the largest.
    least: u64,
}

impl Kept {
    fn offer(&mut self, bytes: u64, name: impl FnOnce() -> OsString) {
        if bytes < self.least {
            self.leave_out(bytes);
            return;
        }
        self.files.push((bytes, name()));
        if self.files.len() >= 2 * MANY {
            self.sort_out();
        }
    }

    fn leave_out(&mut self, bytes: u64) {
        self.others = self.others.saturating_add(1);
        self.others_bytes = self.others_bytes.saturating_add(bytes);
    }

    /// Afterwards the largest ones are in order, and there are no more than wanted.
    fn sort_out(&mut self) {
        self.files.sort_by_key(|f| Reverse(f.0));
        let large = self.files.partition_point(|f| f.0 >= LARGE);
        let keep = large.clamp(FEW, MANY).min(self.files.len());
        for (bytes, _) in self.files.split_off(keep) {
            self.leave_out(bytes);
        }
        let last = self.files.last().map_or(0, |f| f.0);
        self.least = match keep {
            MANY => last,
            FEW.. => last.min(LARGE),
            _ => 0,
        };
    }

    fn clear(&mut self) {
        self.files.clear();
        (self.others, self.others_bytes, self.least) = (0, 0, 0);
    }
}

/// Finished folders, in any order. Each thread has its own and hands it in when there is nothing else to do.
#[derive(Default)]
struct Batch {
    folders: Vec<(u32, Folder)>,
    files: Vec<File>,
    names: Vec<u8>,
}

impl Batch {
    fn name(&mut self, name: &OsStr) -> Name {
        let bytes = name.as_encoded_bytes();
        // Without a name an item is still counted, but nothing can be done with it.
        let (Ok(at), Ok(len)) = (u32::try_from(self.names.len()), u16::try_from(bytes.len()))
        else {
            return Name::default();
        };
        self.names.extend_from_slice(bytes);
        Name { at, len }
    }

    /// `own`: what is directly in it.
    fn folder(&mut self, id: u32, parent: u32, name: &OsStr, own: DirSize, kept: &mut Kept) {
        kept.sort_out();
        let files_at = self.files.len() as u32;
        for (bytes, name) in &kept.files {
            let name = self.name(name);
            self.files.push(File {
                bytes: *bytes,
                name,
            });
        }
        let folder = Folder {
            sum: Sum::new(own),
            others: kept.others,
            others_bytes: kept.others_bytes,
            parent,
            name: self.name(name),
            files_at,
            files_len: kept.files.len() as u16,
            unread: own.inaccessible > 0,
            ..Folder::default()
        };
        self.folders.push((id, folder));
        kept.clear();
    }

    fn append(&mut self, other: &mut Self) {
        let (files, names) = (self.files.len() as u32, self.names.len());
        let moved = |name: Name| {
            let at = u32::try_from(name.at as usize + names);
            at.map_or(Name::default(), |at| Name { at, ..name })
        };
        self.names.append(&mut other.names);
        self.files.extend(other.files.drain(..).map(|f| File {
            name: moved(f.name),
            ..f
        }));
        self.folders.extend(other.folders.drain(..).map(|(id, f)| {
            let folder = Folder {
                name: moved(f.name),
                files_at: f.files_at + files,
                ..f
            };
            (id, folder)
        }));
    }
}

/// What a running scan has found so far.
#[derive(Default)]
pub struct Progress(Mutex<Live>);

#[derive(Default)]
struct Live {
    size: DirSize,
    /// The folders in the root.
    tops: Vec<(OsString, DirSize)>,
    /// The files in the root, once it has been read.
    files: Kept,
    own: DirSize,
}

impl Progress {
    pub fn size(&self) -> DirSize {
        self.0.lock().size
    }

    /// The first level only: sizes that are still growing.
    pub fn preview(&self, root: &Path) -> Usage {
        let mut batch = Batch::default();
        let live = self.0.lock();
        let count = live.tops.len() as u32 + 1;
        batch.folder(
            ROOT,
            ROOT,
            OsStr::new(""),
            live.own,
            &mut live.files.clone(),
        );
        let mut none = Kept::default();
        for (id, (name, size)) in (1..).zip(&live.tops) {
            batch.folder(id, ROOT, name, *size, &mut none);
        }
        drop(live);
        Usage::new(root.to_path_buf(), batch, count)
    }
}

/// Read everything below `path`, in parallel. `None` when cancelled. The totals are the same as those of `size::dir_size`:
/// links are not followed, every name of a hard-linked file counts in full. Only `path` itself may be a link, because the
/// user has gone there.
pub fn scan(path: &Path, progress: &Progress, cancel: &CancelToken) -> Option<Usage> {
    scan_in(Known::below, path, progress, cancel)
}

/// `known`: finds out what is known about the folders below the roots.
pub(crate) fn scan_in(
    known: impl FnOnce(&[PathBuf]) -> (Known, Vec<Option<At>>),
    path: &Path,
    progress: &Progress,
    cancel: &CancelToken,
) -> Option<Usage> {
    if cancel.is_cancelled() {
        return None;
    }
    let roots = [list::verbatim(path)];
    let (known, places) = known(&roots);
    let scanner = Scanner {
        known,
        progress,
        cancel,
        next: AtomicU32::new(ROOT + 1),
        result: Mutex::default(),
        error: Mutex::default(),
    };
    let start = roots.into_iter().zip(places).map(|(dir, at)| Task {
        dir,
        at,
        id: ROOT,
        parent: ROOT,
        top: NO_TOP,
    });
    walk::run(&scanner, start.collect());
    if cancel.is_cancelled() {
        return None;
    }
    let Collected { batch, cloud } = scanner.result.into_inner();
    let mut usage = Usage::new(path.to_path_buf(), batch, scanner.next.into_inner());
    usage.cloud = cloud;
    usage.error = scanner.error.into_inner();
    Some(usage)
}

struct Scanner<'a> {
    known: Known,
    progress: &'a Progress,
    cancel: &'a CancelToken,
    /// Number of the next folder.
    next: AtomicU32,
    result: Mutex<Collected>,
    error: Mutex<Option<String>>,
}

#[derive(Default)]
struct Collected {
    batch: Batch,
    cloud: u64,
}

struct Task {
    dir: PathBuf,
    at: Option<At>,
    id: u32,
    parent: u32,
    /// Which folder in the root it belongs to.
    top: u32,
}

struct Local {
    buffers: Buffers,
    kept: Kept,
    found: Collected,
    news: News,
}

/// Not yet added to `Progress`.
#[derive(Default)]
struct News {
    top: u32,
    size: DirSize,
    folders: u32,
}

impl News {
    fn add(&mut self, progress: &Progress, top: u32, size: DirSize) {
        if self.top != top {
            self.publish(progress);
            self.top = top;
        }
        self.size += size;
        self.folders += 1;
        if self.folders >= 32 || self.size.files >= 4096 {
            self.publish(progress);
        }
    }

    fn publish(&mut self, progress: &Progress) {
        if self.folders == 0 {
            return;
        }
        let size = std::mem::take(&mut self.size);
        self.folders = 0;
        let mut live = progress.0.lock();
        live.size += size;
        if let Some((_, sum)) = live.tops.get_mut(self.top as usize) {
            *sum += size;
        }
    }
}

impl Visitor for Scanner<'_> {
    type Task = Task;
    type Local = Local;

    fn local(&self) -> Local {
        Local {
            buffers: Buffers::new(),
            kept: Kept::default(),
            found: Collected::default(),
            news: News::default(),
        }
    }

    fn run(&self, task: Task, local: &mut Local, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        const CLOUD: u32 = ATTR_OFFLINE | ATTR_RECALL_ON_OPEN | ATTR_RECALL_ON_DATA_ACCESS;
        let Task {
            dir,
            at,
            id,
            parent,
            top,
        } = task;
        let Local {
            buffers,
            kept,
            found,
            news,
        } = local;
        let mut own = DirSize::default();
        let mut subdirs = Vec::new();
        let mut tasks = Vec::new();
        let stop = || self.stopped();
        let result = self
            .known
            .enumerate(&dir, at, buffers, &stop, &mut |chunk| {
                let mut size = DirSize::default();
                for raw in chunk {
                    if raw.is_dir() {
                        size.dirs += 1;
                        if !raw.is_link() {
                            subdirs.push((raw.os_name(), self.known.child(at, &raw)));
                        }
                    } else {
                        size.files += 1;
                        size.bytes = size.bytes.saturating_add(raw.size);
                        kept.offer(raw.size, || raw.os_name());
                        if raw.attrs & CLOUD != 0 {
                            found.cloud = found.cloud.saturating_add(raw.size);
                        }
                    }
                }
                own += size;
                news.add(self.progress, top, size);
                if subdirs.is_empty() {
                    return;
                }
                let first = self.next.fetch_add(subdirs.len() as u32, Ordering::Relaxed);
                let mut first_top = 0;
                if id == ROOT {
                    let mut live = self.progress.0.lock();
                    first_top = live.tops.len() as u32;
                    let names = subdirs.iter().map(|(name, _)| name.clone());
                    live.tops
                        .extend(names.map(|name| (name, DirSize::default())));
                }
                tasks.extend((0..).zip(subdirs.drain(..)).map(|(n, (name, at))| Task {
                    dir: list::child(&dir, &name),
                    at,
                    id: first + n,
                    parent: id,
                    top: if id == ROOT { first_top + n } else { top },
                }));
                spawn(&mut tasks);
            });
        if let Err(e) = result {
            own.inaccessible += 1;
            let size = DirSize {
                inaccessible: 1,
                ..DirSize::default()
            };
            news.add(self.progress, top, size);
            if id == ROOT {
                *self.error.lock() = Some(e.to_string());
            }
        }
        let name = if id == ROOT {
            news.publish(self.progress);
            let mut live = self.progress.0.lock();
            (live.own, live.files) = (own, kept.clone());
            OsStr::new("")
        } else {
            dir.file_name().unwrap_or_default()
        };
        found.batch.folder(id, parent, name, own, kept);
    }

    fn flush(&self, local: &mut Local) {
        local.news.publish(self.progress);
        let mut all = self.result.lock();
        all.batch.append(&mut local.found.batch);
        all.cloud = all
            .cloud
            .saturating_add(std::mem::take(&mut local.found.cloud));
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

#[cfg(test)]
mod tests;
