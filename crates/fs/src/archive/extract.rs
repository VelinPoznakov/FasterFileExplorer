use super::folder::Folder;
use super::index::{self, Content, Index, Item, NEW_DIR_MODE};
use super::job::Job;
use super::output::{Unfinished, create_unique, is_disk_full, message};
use super::plan::{self, Plan};
use super::sevenzip::TOO_MUCH_MEMORY;
#[cfg(windows)]
use super::temporary::Vanishing;
use super::temporary::{self, Temporary};
use crate::list;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes};
use std::io::{self, BufReader, Read, Write};
#[cfg(target_os = "macos")]
use std::os::macos::fs::FileTimesExt;
#[cfg(windows)]
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};
use zip::ZipReadOptions;

#[cfg_attr(windows, path = "extract/windows.rs")]
#[cfg_attr(target_os = "macos", path = "extract/macos.rs")]
mod system;

mod blocks;

use blocks::Work;
use system::Mark;

const CHUNK: usize = 256 * 1024;
/// Creating files costs more time than decompressing them, mostly because of virus scanners, and that runs in parallel.
const MAX_THREADS: usize = 8;

pub(super) fn run(job: &Job, zip: &Path, dest_dir: &Path, entries: Option<&[String]>) {
    let index = match index::open(zip) {
        Ok(index) => index,
        Err(e) => return job.error(zip, e.to_string()),
    };
    if let Content::Zip(metadata) = &index.content
        && metadata.has_duplicate_names()
    {
        job.error(zip, "The archive has several items of the same name; only the last one of each is extracted");
    }
    if let Ok(dest) = Folder::open(dest_dir) {
        temporary::clean_up(&dest);
    }
    let existing = match list::read_all(dest_dir) {
        Ok(entries) => entries.iter().map(|e| plan::key(&e.name)).collect(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => HashSet::new(),
        Err(e) => return job.error(dest_dir, e.to_string()),
    };
    let mut plan = plan::plan(
        &index.items,
        entries,
        existing,
        matches!(index.content, Content::Zip(_)),
        &|| !job.go_on(),
    );
    if !job.go_on() {
        return;
    }
    if plan.too_large {
        return job.error(zip, TOO_MUCH_MEMORY);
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
    let dest = match Folder::open(dest_dir) {
        Ok(dest) => dest,
        Err(e) => return job.error(dest_dir, e.to_string()),
    };
    if let Some(free) = dest.free_space()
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
    let work = match &index.content {
        Content::SevenZip(blocks) => {
            let work = Work::new(&plan, blocks, |item| index.items[item].size);
            Some((blocks, work))
        }
        Content::Zip(_) => None,
    };
    let skipped = work.as_ref().map_or(0, |(_, work)| work.skipped);
    job.set_total(plan.bytes.saturating_add(skipped));
    let run = Run {
        job,
        zip,
        index: &index,
        plan: &plan,
        dest: &dest,
        mark: Mark::of(zip),
        #[cfg(windows)]
        can_keep: OnceLock::new(),
    };
    let (dirs, mut created) = run.create_dirs();
    created.extend(match &work {
        Some((blocks, work)) => run.extract_blocks(blocks, work, &dirs),
        None => run.extract_files(&dirs),
    });
    created.extend(run.complete_dirs(&dirs));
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
pub(super) fn shown(name: &str) -> String {
    #[cfg(windows)]
    let name = name.replace('/', "\\").replace(':', "\u{A789}");
    name.trim_start_matches(std::path::MAIN_SEPARATOR)
        .to_owned()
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

fn system_time(ticks: u64) -> Option<SystemTime> {
    // `SystemTime` cannot be made from ticks directly, but it counts from the same epoch on Windows, and elsewhere
    // reaches far enough back.
    let epoch = SystemTime::UNIX_EPOCH - Duration::from_secs(11_644_473_600);
    let since = Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    if ticks == 0 {
        None
    } else {
        epoch.checked_add(since)
    }
}

fn set_times(file: &File, item: &Item) {
    let mut times = FileTimes::new();
    if let Some(t) = system_time(item.modified) {
        times = times.set_modified(t);
    }
    let created = system_time(item.created);
    let all = created.map_or(times, |t| times.set_created(t));
    // Not every file system keeps the time of creation, which must not cost the other one.
    if file.set_times(all).is_err() && created.is_some() {
        let _ = file.set_times(times);
    }
}

struct Run<'a> {
    job: &'a Job,
    zip: &'a Path,
    index: &'a Index,
    plan: &'a Plan,
    dest: &'a Folder,
    mark: Option<Mark>,
    /// `Vanishing::can_keep`: everything is extracted to the same disk.
    #[cfg(windows)]
    can_keep: OnceLock<bool>,
}

/// Error text and whether the disk is full.
type Failure = (String, bool);

fn read_error(e: io::Error) -> Failure {
    (e.to_string(), false)
}

fn write_error(e: io::Error) -> Failure {
    (e.to_string(), is_disk_full(&e))
}

/// A new top-level item: position in the archive (for a stable order) and name.
type Created = (usize, String);

impl Run<'_> {
    /// Paths of the planned folders within the destination (`None` = could not be created), and the top-level ones among
    /// them.
    fn create_dirs(&self) -> (Vec<Option<PathBuf>>, Vec<Created>) {
        let mut paths: Vec<Option<PathBuf>> = Vec::with_capacity(self.plan.dirs.len());
        let mut created = Vec::new();
        for (i, dir) in self.plan.dirs.iter().enumerate() {
            if !self.job.go_on() {
                paths.resize(self.plan.dirs.len(), None);
                break;
            }
            let mode = dir
                .item
                .map_or(NEW_DIR_MODE, |item| self.index.items[item].dir_mode());
            let create = |parent: &Folder, name: &OsStr| {
                system::create_dir(parent, name, mode, self.mark.as_ref())
            };
            let result = match dir.parent {
                None => create_unique(self.dest, &dir.name, true, |name| create(self.dest, name))
                    .map(|(name, ())| {
                        let path = PathBuf::from(&name);
                        created.push((i, name));
                        path
                    }),
                Some(parent) => {
                    // Without its parent there is nothing to do; that has been reported already.
                    let Some(parent) = &paths[parent] else {
                        paths.push(None);
                        continue;
                    };
                    let name = OsStr::new(&dir.name);
                    self.dest
                        .below(parent)
                        .and_then(|folder| match create(&folder, name) {
                            // Within our own new folder: names that only the file system considers equal.
                            Err(e)
                                if e.kind() == io::ErrorKind::AlreadyExists
                                    && folder.holds_folder(name) =>
                            {
                                Ok(())
                            }
                            result => result,
                        })
                        .map(|()| list::child(parent, name))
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

    /// What had to wait until everything is in the folders: their times change with every item created in them. Innermost
    /// first. Returns new top-level items.
    fn complete_dirs(&self, dirs: &[Option<PathBuf>]) -> Vec<Created> {
        #[cfg(target_os = "macos")]
        let mut worker = Worker::new(self);
        #[cfg_attr(windows, allow(unused_mut))]
        let mut created = Vec::new();
        for (dir, path) in self.plan.dirs.iter().zip(dirs).rev() {
            if let (Some(item), Some(path)) = (dir.item, path)
                && let Ok(folder) = self.dest.below(path)
            {
                #[cfg(target_os = "macos")]
                created.extend(worker.complete_dir(&folder, path, item));
                if let Ok(folder) = system::dir_handle(&folder) {
                    set_times(&folder, &self.index.items[item]);
                }
            }
        }
        created
    }

    fn failed(&self, name: &str, e: &io::Error) {
        let path = self.zip.join(shown(name));
        if is_disk_full(e) {
            self.job.fail(path, e.to_string())
        } else {
            self.job.error(path, e.to_string())
        }
    }

    /// Run `work` with the folder of this file. `None` = there is none, which has been reported.
    fn in_folder<T>(
        &self,
        dirs: &[Option<PathBuf>],
        file: &plan::File,
        work: impl FnOnce(&Folder) -> T,
    ) -> Option<T> {
        let Some(parent) = file.parent else {
            return Some(work(self.dest));
        };
        match self.dest.below(dirs[parent].as_ref()?) {
            Ok(folder) => Some(work(&folder)),
            Err(e) => {
                self.failed(&self.index.items[file.item].name, &e);
                None
            }
        }
    }

    /// The item could not be extracted. `done`: how much of it has been counted as progress.
    fn report(&self, item: usize, (message, full): Failure, done: u64) {
        let meta = &self.index.items[item];
        let path = self.zip.join(shown(&meta.name));
        if full {
            self.job.fail(path, message)
        } else {
            self.job.error(path, message)
        }
        // Count it as dealt with, so that the bar gets to its end.
        self.job.advance(meta.size.saturating_sub(done), "");
    }

    /// For archives read with `Source`, where reading fails once the operation is cancelled.
    fn report_unless_cancelled(&self, item: usize, failure: Failure, done: u64) {
        if self.job.go_on() {
            self.report(item, failure, done);
        }
    }

    fn extract_files(&self, dirs: &[Option<PathBuf>]) -> Vec<Created> {
        let files = &self.plan.files;
        let order = across_folders(files.iter().map(|f| f.parent));
        let next = AtomicUsize::new(0);
        let work = || {
            let mut created = Vec::new();
            let mut worker = Worker::new(self);
            while self.job.go_on() {
                let Some(&at) = order.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    break;
                };
                let file = &files[at];
                let Some(names) = self.in_folder(dirs, file, |dir| {
                    worker.extract_whole(dir, &file.name, file.item)
                }) else {
                    continue;
                };
                if file.parent.is_none() {
                    created.extend(names.map(|name| (dirs.len() + file.item, name)));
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
    /// The companion of the item just extracted, if it has to become a file of its own.
    #[cfg(target_os = "macos")]
    unattached: Option<usize>,
}

impl<'a> Worker<'a> {
    fn new(run: &'a Run<'a>) -> Self {
        Self {
            run,
            archive: None,
            buffer: vec![0; CHUNK],
            #[cfg(target_os = "macos")]
            unattached: None,
        }
    }

    #[cfg(windows)]
    fn extract_whole(
        &mut self,
        dir: &Folder,
        name: &str,
        item: usize,
    ) -> impl Iterator<Item = String> + use<> {
        self.extract(dir, name, item).into_iter()
    }

    /// The file, and its companion next to it if that could not become a part of it. The names of both.
    #[cfg(target_os = "macos")]
    fn extract_whole(
        &mut self,
        dir: &Folder,
        name: &str,
        item: usize,
    ) -> impl Iterator<Item = String> + use<> {
        let file = self.extract(dir, name, item);
        let companion = self.unattached.take();
        let companion = companion.and_then(|c| self.extract(dir, &format!("._{name}"), c));
        file.into_iter().chain(companion)
    }

    /// Give the folder at `path` the attributes that the archive has for it. If that is not possible, they become a file
    /// next to it.
    #[cfg(target_os = "macos")]
    fn complete_dir(&mut self, folder: &Folder, path: &Path, item: usize) -> Option<Created> {
        if !self.run.job.go_on() {
            return None;
        }
        self.attach_companion(item, folder.handle());
        let companion = self.unattached.take()?;
        let name = format!("._{}", path.file_name()?.to_str()?);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent = self.run.dest.below(parent).ok()?;
            self.extract(&parent, &name, companion);
            return None;
        }
        let name = self.extract(self.run.dest, &name, companion)?;
        Some((self.run.plan.dirs.len() + companion, name))
    }

    /// Leaves it in `unattached` if it is not what it seems to be, or something in it cannot be kept.
    #[cfg(target_os = "macos")]
    fn attach_companion(&mut self, item: usize, to: &File) {
        let Some(&companion) = self.run.plan.companions.get(&item) else {
            return;
        };
        let size = self.run.index.items[companion].size;
        let mut data = Vec::new();
        let read = open_item(self.run, &mut self.archive, companion).and_then(|source| {
            let read = source.take(size + 1).read_to_end(&mut data);
            read.map_err(|e| (e.to_string(), false))
        });
        if read.is_ok_and(|len| len as u64 == size) && super::apple_double::apply(&data, to).is_ok()
        {
            self.run.job.advance(size, "");
        } else {
            self.unattached = Some(companion);
        }
    }

    /// The name of the new file, or `None` after a failure (already reported) or cancellation.
    fn extract(&mut self, dir: &Folder, name: &str, item: usize) -> Option<String> {
        let mut done = 0;
        let result = self.try_extract(dir, name, item, &mut done);
        result.unwrap_or_else(|failure| {
            self.run.report(item, failure, done);
            None
        })
    }

    fn try_extract(
        &mut self,
        dir: &Folder,
        name: &str,
        item: usize,
        done: &mut u64,
    ) -> Result<Option<String>, Failure> {
        let source = open_item(self.run, &mut self.archive, item)?;
        let Some(output) = self
            .run
            .copy(dir, name, item, source, &mut self.buffer, done)?
        else {
            return Ok(None);
        };
        #[cfg(target_os = "macos")]
        self.attach_companion(item, output.file());
        self.run.complete(output, dir, name, item).map(Some)
    }

    /// Create the planned file with the content from `source`. Returns it if it is a top-level one.
    fn write(
        &mut self,
        dirs: &[Option<PathBuf>],
        file: usize,
        source: impl Read,
    ) -> Option<Created> {
        let run = self.run;
        let file = &run.plan.files[file];
        let mut done = 0;
        let name = run.in_folder(dirs, file, |dir| {
            let output = run.copy(
                dir,
                &file.name,
                file.item,
                source,
                &mut self.buffer,
                &mut done,
            )?;
            output
                .map(|output| run.complete(output, dir, &file.name, file.item))
                .transpose()
        })?;
        let name = name.unwrap_or_else(|failure| {
            run.report_unless_cancelled(file.item, failure, done);
            None
        })?;
        let top_level = file.parent.is_none();
        top_level.then_some((dirs.len() + file.item, name))
    }
}

impl Run<'_> {
    /// Everything from `source` into a new file. `None` = cancelled.
    fn copy<'a>(
        &self,
        dir: &'a Folder,
        name: &str,
        item: usize,
        mut source: impl Read,
        buffer: &mut [u8],
        done: &mut u64,
    ) -> Result<Option<Output<'a>>, Failure> {
        let meta = &self.index.items[item];
        let output = Output::create(self, dir, name, meta).map_err(write_error)?;
        if let Some(mark) = &self.mark {
            mark.begin(output.file(), name).map_err(write_error)?;
        }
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
                self.job.advance(len as u64, name);
            }
            if len < buffer.len() {
                break;
            }
            if !self.job.go_on() {
                return Ok(None);
            }
        }
        if *done != meta.size {
            return Err(("The item is incomplete".into(), false));
        }
        Ok(Some(output))
    }

    /// The content is there. Returns the final name.
    fn complete(
        &self,
        output: Output,
        dir: &Folder,
        name: &str,
        item: usize,
    ) -> Result<String, Failure> {
        if let Some(mark) = &self.mark {
            mark.complete(&output.path());
        }
        output
            .finish(dir, name, &self.index.items[item])
            .map_err(write_error)
    }
}

/// For archives whose items can be read in any order.
fn open_item<'a>(
    run: &'a Run,
    archive: &'a mut Option<BufReader<File>>,
    item: usize,
) -> Result<impl Read + 'a, Failure> {
    let zip_error = |e| (message(&e), false);
    let Content::Zip(metadata) = &run.index.content else {
        return Err(("The compression method is not supported".into(), false));
    };
    let archive = match archive {
        Some(open) => open,
        None => {
            let file = File::open(list::verbatim(run.zip)).map_err(read_error)?;
            archive.insert(BufReader::with_capacity(64 * 1024, file))
        }
    };
    let entry = metadata.entry(item).map_err(zip_error)?;
    entry
        .with_reader(archive, ZipReadOptions::new())
        .map_err(zip_error)
}

/// From this size on a file has a temporary name until it is complete. There may be very many smaller ones, which would take
/// more than one and a half times as long (measured: 10,000 files of a few KB).
const LARGE: u64 = 1024 * 1024;

/// A file being extracted. It is removed if it is dropped before it is finished.
enum Output<'a> {
    /// Under its final name. Not even a killed process leaves it behind unfinished.
    #[cfg(windows)]
    Vanishing(String, Vanishing),
    /// Under its final name, where nothing better is possible.
    Small(Unfinished<'a>),
    Large(Temporary),
}

impl<'a> Output<'a> {
    #[cfg_attr(target_os = "macos", allow(unused_variables))]
    fn create(run: &Run, dir: &'a Folder, name: &str, item: &Item) -> io::Result<Self> {
        let mode = item.file_mode();
        if item.size >= LARGE {
            // In the folder where it is going to stay: renaming into another one takes 150 ms instead of 7 on NTFS while
            // eight threads are at it, and could leave the file with the permissions of the wrong folder.
            return Temporary::create(dir, mode).map(Self::Large);
        }
        #[cfg(windows)]
        if *run.can_keep.get_or_init(|| Vanishing::can_keep(dir)) {
            let create = |name: &OsStr| Vanishing::create(dir, name);
            let (name, file) = create_unique(dir, name, false, create)?;
            return Ok(Self::Vanishing(name, file));
        }
        let (name, file) = create_unique(dir, name, false, |name| dir.create_file(name, mode))?;
        Ok(Self::Small(Unfinished::new(dir, name, file)))
    }

    fn file(&self) -> &File {
        match self {
            #[cfg(windows)]
            Self::Vanishing(_, file) => file.file(),
            Self::Small(unfinished) => &unfinished.file,
            Self::Large(temporary) => temporary.file(),
        }
    }

    fn path(&self) -> Cow<'_, Path> {
        match self {
            #[cfg(windows)]
            Self::Vanishing(_, file) => file.path().into(),
            Self::Small(unfinished) => unfinished.path().into(),
            Self::Large(temporary) => temporary.path().into(),
        }
    }

    /// The content is complete. Returns the final name.
    fn finish(self, dir: &Folder, name: &str, item: &Item) -> io::Result<String> {
        // After everything has been written, because that changes the time.
        set_times(self.file(), item);
        match self {
            #[cfg(windows)]
            Self::Vanishing(name, file) => file.keep().map(|()| name),
            Self::Small(unfinished) => Ok(unfinished.finish()),
            Self::Large(mut temporary) => {
                let (name, ()) =
                    create_unique(dir, name, false, |name| temporary.place(dir, name))?;
                // Windows passes the creation time of a file just removed on to the next one of that name.
                set_times(temporary.file(), item);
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
