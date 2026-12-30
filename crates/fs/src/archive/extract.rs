use super::index::{self, Index, Item};
use super::job::Job;
use super::output::{Unfinished, create_unique, is_disk_full, message};
use super::plan::{self, Plan};
use super::temporary::{self, Temporary};
use crate::list;
use fx_core::text::name_key;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES, GetDiskFreeSpaceExW,
};
use windows::core::PCWSTR;
use zip::ZipReadOptions;

const CHUNK: usize = 256 * 1024;
/// Creating files costs more time than decompressing them, mostly because of virus scanners, and that runs in parallel.
const MAX_THREADS: usize = 8;

pub(super) fn run(job: &Job, zip: &Path, dest_dir: &Path, entries: Option<&[String]>) {
    let index = match index::open(zip) {
        Ok(index) => index,
        Err(e) => return job.error(zip, e.to_string()),
    };
    if index.metadata.has_duplicate_names() {
        job.error(zip, "The archive has several items of the same name; only the last one of each is extracted");
    }
    let dest = list::verbatim(dest_dir);
    temporary::clean_up(&dest);
    let existing = match list::read_all(dest_dir) {
        Ok(entries) => entries.iter().map(|e| name_key(&e.name)).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => HashSet::new(),
        Err(e) => return job.error(dest_dir, e.to_string()),
    };
    let mut plan = plan::plan(&index.items, entries, existing, &|| !job.go_on());
    if !job.go_on() {
        return;
    }
    for (name, reason) in plan.errors.drain(..) {
        job.error(zip.join(shown(&name)), reason);
    }
    if plan.dirs.is_empty() && plan.files.is_empty() && !index.items.is_empty() {
        return;
    }
    let created_dest = match create_dest(dest_dir) {
        Ok(created) => created,
        Err(e) => return job.error(dest_dir, e.to_string()),
    };
    if let Some(created) = &created_dest {
        job.created(created.clone());
    }
    if let Some(free) = free_space(&dest)
        && free < plan.bytes
    {
        let (need, free) = (
            fx_core::format::size(plan.bytes),
            fx_core::format::size(free),
        );
        return job.error(
            dest_dir,
            format!("There is not enough space: {need} needed, {free} free"),
        );
    }
    job.set_total(plan.bytes);
    let run = Run {
        job,
        zip,
        index: &index,
        plan: &plan,
        dest: &dest,
        mark: read_mark(zip),
    };
    let (dirs, mut created) = run.create_dirs();
    created.extend(run.extract_files(&dirs));
    // The times of folders change with every item created in them, so they come last, innermost first.
    for (dir, path) in plan.dirs.iter().zip(&dirs).rev() {
        if let (Some(item), Some(path)) = (dir.item, path) {
            let _ = set_dir_times(path, &index.items[item]);
        }
    }
    if created_dest.is_none() {
        created.sort_by_key(|(order, _)| *order);
        for (_, name) in created {
            job.created(list::child(dest_dir, OsStr::new(&name)));
        }
    }
    if job.go_on() {
        job.completed();
    }
}

/// For error messages only: hostile names must not look like other places.
fn shown(name: &str) -> String {
    name.replace('/', "\\")
        .trim_start_matches('\\')
        .replace(':', "\u{A789}")
}

/// Create the destination with its parents. Returns the topmost folder that was missing.
fn create_dest(dest_dir: &Path) -> io::Result<Option<PathBuf>> {
    let mut missing = None;
    for dir in dest_dir
        .ancestors()
        .take_while(|d| !d.as_os_str().is_empty())
    {
        match list::verbatim(dir).metadata() {
            Ok(m) if m.is_dir() => break,
            Ok(_) => return Err(io::ErrorKind::NotADirectory.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing = Some(dir.to_path_buf()),
            Err(e) => return Err(e),
        }
    }
    if missing.is_some() {
        fs::create_dir_all(list::verbatim(dest_dir))?;
    }
    Ok(missing)
}

/// Bytes available to the user, if known.
fn free_space(dir: &Path) -> Option<u64> {
    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.extend([u16::from(b'\\'), 0]);
    let mut free = 0;
    // SAFETY: `wide` is NUL-terminated and `free` a valid out pointer.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(wide.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Windows remembers in this alternate stream that a file comes from the internet and warns before running it. The
/// content of a downloaded archive is just as suspicious as the archive.
fn mark_path(file: &Path) -> PathBuf {
    let mut path = list::verbatim(file).into_os_string();
    path.push(":Zone.Identifier");
    path.into()
}

fn read_mark(zip: &Path) -> Option<Vec<u8>> {
    let mut mark = Vec::new();
    File::open(mark_path(zip))
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut mark)
        .ok()?;
    Some(mark)
}

fn system_time(ticks: u64) -> Option<SystemTime> {
    // `SystemTime` cannot be made from ticks directly, but it counts from the same epoch on Windows.
    let epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(11_644_473_600);
    let since = Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    if ticks == 0 {
        None
    } else {
        epoch.checked_add(since)
    }
}

fn times(item: &Item) -> FileTimes {
    let mut times = FileTimes::new();
    if let Some(t) = system_time(item.modified) {
        times = times.set_modified(t);
    }
    if let Some(t) = system_time(item.created) {
        times = times.set_created(t);
    }
    times
}

fn set_dir_times(path: &Path, item: &Item) -> io::Result<()> {
    OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?
        .set_times(times(item))
}

struct Run<'a> {
    job: &'a Job,
    zip: &'a Path,
    index: &'a Index,
    plan: &'a Plan,
    /// Verbatim.
    dest: &'a Path,
    mark: Option<Vec<u8>>,
}

/// A new top-level item: position in the archive (for a stable order) and name.
type Created = (usize, String);

impl Run<'_> {
    /// Verbatim paths of the planned folders (`None` = could not be created), and the top-level ones among them.
    fn create_dirs(&self) -> (Vec<Option<PathBuf>>, Vec<Created>) {
        let mut paths: Vec<Option<PathBuf>> = Vec::with_capacity(self.plan.dirs.len());
        let mut created = Vec::new();
        for (i, dir) in self.plan.dirs.iter().enumerate() {
            if !self.job.go_on() {
                paths.resize(self.plan.dirs.len(), None);
                break;
            }
            let result = match dir.parent {
                None => create_unique(self.dest, &dir.name, true, |p| fs::create_dir(p)).map(
                    |(name, ())| {
                        let path = list::child(self.dest, OsStr::new(&name));
                        created.push((i, name));
                        path
                    },
                ),
                Some(parent) => {
                    // Without its parent there is nothing to do; that has been reported already.
                    let Some(parent) = &paths[parent] else {
                        paths.push(None);
                        continue;
                    };
                    let path = list::child(parent, OsStr::new(&dir.name));
                    match fs::create_dir(&path) {
                        // Within our own new folder: names that only the file system considers equal.
                        Err(e) if e.kind() != io::ErrorKind::AlreadyExists || !path.is_dir() => {
                            Err(e)
                        }
                        _ => Ok(path),
                    }
                }
            };
            paths.push(match result {
                Ok(path) => Some(path),
                Err(e) => {
                    self.failed(&dir.name, &e);
                    None
                }
            });
        }
        (paths, created)
    }

    fn failed(&self, name: &str, e: &io::Error) {
        let path = self.zip.join(shown(name));
        if is_disk_full(e) {
            self.job.fail(path, e.to_string())
        } else {
            self.job.error(path, e.to_string())
        }
    }

    fn extract_files(&self, dirs: &[Option<PathBuf>]) -> Vec<Created> {
        let files = &self.plan.files;
        let order = across_folders(files.iter().map(|f| f.parent));
        let next = AtomicUsize::new(0);
        let work = || {
            let mut created = Vec::new();
            let mut worker = Worker {
                run: self,
                archive: None,
                buffer: vec![0; CHUNK],
            };
            while self.job.go_on() {
                let Some(&at) = order.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    break;
                };
                let file = &files[at];
                let dir = match file.parent {
                    None => self.dest,
                    Some(parent) => match &dirs[parent] {
                        Some(path) => path,
                        None => continue,
                    },
                };
                if let Some(name) = worker.extract(dir, &file.name, file.item)
                    && file.parent.is_none()
                {
                    created.push((dirs.len() + file.item, name));
                }
            }
            created
        };
        let threads = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(MAX_THREADS)
            .min(files.len());
        std::thread::scope(|scope| {
            let helpers: Vec<_> = (1..threads)
                .filter_map(|_| {
                    std::thread::Builder::new()
                        .name("fx-extract".into())
                        .spawn_scoped(scope, work)
                        .ok()
                })
                .collect();
            let mut created = work();
            for helper in helpers {
                match helper.join() {
                    Ok(more) => created.extend(more),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            created
        })
    }
}

/// An order in which neighbours are in different folders as far as possible: threads that create files in the same folder
/// have to wait for each other (measured: 3,000 small files in 30 folders take 0.54 s instead of 0.88). Only a few folders are mixed at a time, so that the archive is still read more or less from
/// front to back. `folders`: that of each file.
fn across_folders(folders: impl Iterator<Item = Option<usize>>) -> Vec<usize> {
    let mut groups: Vec<VecDeque<usize>> = Vec::new();
    let mut group_of = HashMap::new();
    let mut count = 0;
    for (file, folder) in folders.enumerate() {
        let group = *group_of.entry(folder).or_insert_with(|| {
            groups.push(VecDeque::new());
            groups.len() - 1
        });
        groups[group].push_back(file);
        count += 1;
    }
    let mut waiting = groups.into_iter();
    let mut active: VecDeque<_> = waiting.by_ref().take(MAX_THREADS).collect();
    let mut order = Vec::with_capacity(count);
    while let Some(mut group) = active.pop_front() {
        order.extend(group.pop_front());
        if !group.is_empty() {
            active.push_back(group);
        } else if let Some(next) = waiting.next() {
            active.push_back(next);
        }
    }
    order
}

struct Worker<'a> {
    run: &'a Run<'a>,
    /// Own handle, as threads must not share a file position.
    archive: Option<BufReader<File>>,
    buffer: Vec<u8>,
}

impl Worker<'_> {
    /// The name of the new file, or `None` after a failure (already reported) or cancellation.
    fn extract(&mut self, dir: &Path, name: &str, item: usize) -> Option<String> {
        let meta = &self.run.index.items[item];
        let mut done = 0;
        let result = self.try_extract(dir, name, item, &mut done);
        match result {
            Ok(name) => name,
            Err((e, full)) => {
                let path = self.run.zip.join(shown(&meta.name));
                if full {
                    self.run.job.fail(path, e)
                } else {
                    self.run.job.error(path, e)
                }
                // Count it as dealt with, so that the bar gets to its end.
                self.run.job.advance(meta.size.saturating_sub(done), name);
                None
            }
        }
    }

    /// An error comes with its text and whether the disk is full.
    fn try_extract(
        &mut self,
        dir: &Path,
        name: &str,
        item: usize,
        done: &mut u64,
    ) -> Result<Option<String>, (String, bool)> {
        let Self {
            run,
            archive,
            buffer,
        } = self;
        let meta = &run.index.items[item];
        let zip_error = |e| (message(&e), false);
        let read_error = |e: io::Error| (e.to_string(), false);
        let write_error = |e: io::Error| (e.to_string(), is_disk_full(&e));

        let archive = match archive {
            Some(open) => open,
            None => archive.insert(BufReader::with_capacity(
                64 * 1024,
                File::open(list::verbatim(run.zip)).map_err(read_error)?,
            )),
        };
        let entry = run.index.metadata.entry(item).map_err(zip_error)?;
        let mut source = entry
            .with_reader(archive, ZipReadOptions::new())
            .map_err(zip_error)?;

        let output = Output::create(dir, name, meta.size).map_err(write_error)?;
        let copied = (|| {
            loop {
                let len = fill(&mut source, buffer).map_err(read_error)?;
                if len > 0 {
                    // The declared size is only a claim, but a wrong one means that the archive is damaged or a trap.
                    if *done + len as u64 > meta.size {
                        return Err(("The item is larger than the archive says".into(), false));
                    }
                    output
                        .file()
                        .write_all(&buffer[..len])
                        .map_err(write_error)?;
                    *done += len as u64;
                    run.job.advance(len as u64, name);
                }
                if len < buffer.len() {
                    break;
                }
                if !run.job.go_on() {
                    return Ok(false);
                }
            }
            if *done != meta.size {
                return Err(("The item is incomplete".into(), false));
            }
            Ok(true)
        })();
        if !copied? {
            return Ok(None);
        }
        if let Some(mark) = &run.mark {
            // Not possible on FAT, which is no reason to fail.
            let _ = fs::write(mark_path(output.path()), mark);
        }
        output
            .finish(dir, name, times(meta))
            .map(Some)
            .map_err(write_error)
    }
}

/// From this size on a file has a temporary name until it is complete. Writing the smaller ones takes a few milliseconds,
/// and there may be very many of them.
const LARGE: u64 = 1024 * 1024;

/// A file being extracted. It is removed if it is dropped before it is finished.
enum Output {
    /// Under its final name.
    Small {
        // Closed before it is possibly removed.
        file: File,
        unfinished: Unfinished,
        name: String,
    },
    Large(Temporary),
}

impl Output {
    fn create(dir: &Path, name: &str, size: u64) -> io::Result<Self> {
        if size >= LARGE {
            // In the folder where it is going to stay: renaming into another one takes 150 ms instead of 7 on NTFS while
            // eight threads are at it, and could leave the file with the permissions of the wrong folder.
            return Temporary::create(dir).map(Self::Large);
        }
        let (name, file) = create_unique(dir, name, false, |p| {
            OpenOptions::new().write(true).create_new(true).open(p)
        })?;
        let unfinished = Unfinished::new(&list::child(dir, OsStr::new(&name)));
        Ok(Self::Small {
            file,
            unfinished,
            name,
        })
    }

    fn file(&self) -> &File {
        match self {
            Self::Small { file, .. } => file,
            Self::Large(temporary) => temporary.file(),
        }
    }

    fn path(&self) -> &Path {
        match self {
            Self::Small { unfinished, .. } => &unfinished.path,
            Self::Large(temporary) => temporary.path(),
        }
    }

    /// The content is complete. Returns the final name.
    fn finish(self, dir: &Path, name: &str, times: FileTimes) -> io::Result<String> {
        // After everything has been written, because that changes the time.
        let _ = self.file().set_times(times);
        match self {
            Self::Small {
                mut unfinished,
                name,
                ..
            } => {
                unfinished.keep = true;
                Ok(name)
            }
            Self::Large(mut temporary) => {
                let (name, ()) = create_unique(dir, name, false, |p| temporary.place(p))?;
                // Windows passes the creation time of a file just removed on to the next one of that name.
                let _ = temporary.file().set_times(times);
                Ok(name)
            }
        }
    }
}

/// Read until the buffer is full or the item ends (then the checksum has been verified).
fn fill(source: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buffer.len() {
        match source.read(&mut buffer[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_mixes_folders() {
        let order = |folders: &[usize]| across_folders(folders.iter().map(|f| Some(*f)));
        assert_eq!(order(&[]), [0; 0]);
        assert_eq!(
            order(&[5, 5, 5]),
            [0, 1, 2],
            "a flat archive stays as it is"
        );
        assert_eq!(order(&[0, 0, 0, 1, 1, 2]), [0, 3, 5, 1, 4, 2]);
        // Many folders: every file exactly once, and never far from its place.
        let folders: Vec<usize> = (0..1000).map(|i| i / 10).collect();
        let order = order(&folders);
        let mut sorted = order.clone();
        sorted.sort();
        assert!(sorted.into_iter().eq(0..1000));
        assert!(
            order
                .iter()
                .enumerate()
                .all(|(at, file)| at.abs_diff(*file) < 10 * MAX_THREADS)
        );
        assert!(
            order[..900]
                .windows(4)
                .all(|w| w[1..].iter().all(|f| folders[*f] != folders[w[0]]))
        );
    }
}
