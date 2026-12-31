//! Finds out which files of the same size are equal. Small files are read once: each is compared with the first of its kind,
//! which stays in memory for that. Of large ones a sample comes first; those with the same sample are read side by side.
use super::hash::Keys;
use super::{Candidate, Duplicate, Facts, Found, Group, Progress, Stamp, changed, is_cloud_only};
use crate::list;
use crate::read;
use crate::walk::{self, Visitor};
use fx_core::CancelToken;
use fx_core::format::now_filetime;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};

/// Of larger files, this much of the beginning and of the end is read first.
const SAMPLE: usize = 32 * 1024;
/// Files up to this size are read as a whole at once: opening them again would take longer.
const WHOLE: usize = 128 * 1024;
/// Contents of small files that are kept in memory to compare others with them. What does not fit is read again.
const KEPT: usize = 128 << 20;
/// Fits into the cache of the processor together with its counterpart.
const CHUNK: usize = 256 * 1024;
/// Where every change from one file to the other moves a head, or is slow for other reasons.
const LARGE_CHUNK: usize = 4 << 20;
/// Parts of large files that different threads can compare.
const PART: u64 = 32 << 20;
/// Files that are read side by side.
const SIDE_BY_SIDE: usize = 16;
/// Files of one size that one thread takes a sample of before it looks for other work.
const FILES_PER_TASK: usize = 16;
/// Opening a file takes as long as reading this much; for the progress only.
const OPENING: u64 = 64 * 1024;
/// Some file systems store times in steps of two seconds.
const FRESH: u64 = 3 * 10_000_000;

/// Adds the groups of equal files among `files` to `found`.
pub(super) fn run(
    mut files: Vec<Candidate>,
    one_by_one: bool,
    cancel: &CancelToken,
    progress: &Progress,
    found: &mut Found,
) {
    files.sort_unstable_by_key(|f| f.size);
    let mut tasks = Vec::new();
    let mut total = 0;
    let mut files = files.into_iter().peekable();
    while let Some(first) = files.next() {
        let size = first.size;
        let mut same = vec![first];
        while let Some(next) = files.next_if(|f| f.size == size) {
            same.push(next);
        }
        let count = same.len();
        if count < 2 {
            continue;
        }
        total += (size + OPENING) * count as u64;
        let group = Arc::new(SameSize {
            size,
            left: AtomicUsize::new(count),
            files: same,
            kinds: Mutex::default(),
        });
        for from in (0..count).step_by(FILES_PER_TASK) {
            let range = from..count.min(from + FILES_PER_TASK);
            tasks.push(Task::Sample(group.clone(), range));
        }
    }
    progress.total.store(total, Relaxed);
    let comparer = Comparer {
        keys: Keys::new(),
        one_by_one: one_by_one.then(Mutex::default),
        cancel,
        progress,
        kept: AtomicUsize::new(0),
        unreadable: AtomicU64::new(0),
        changed: AtomicU64::new(0),
        groups: Mutex::default(),
    };
    let start = vec![Task::Start(tasks)];
    if one_by_one {
        walk::run_on(&comparer, start, 2);
    } else {
        walk::run(&comparer, start);
    }
    found.unreadable = comparer.unreadable.into_inner();
    found.changed = comparer.changed.into_inner();
    found.groups = comparer.groups.into_inner();
}

enum Task {
    Start(Vec<Task>),
    Sample(Arc<SameSize>, Range<usize>),
    /// Hash one of them.
    Hash(Arc<Many>, usize),
    /// Compare one part, counted from 0.
    Compare(Arc<Few>, u64),
}

struct SameSize {
    size: u64,
    files: Vec<Candidate>,
    /// Files whose sample is still to be taken.
    left: AtomicUsize,
    /// By the hash of the sample.
    kinds: Mutex<HashMap<u64, Kind>>,
}

/// Files with the same sample.
struct Kind {
    files: Vec<Duplicate>,
    /// Of the first file. If it is there, all others have been compared with it already.
    content: Option<Arc<[u8]>>,
}

/// Too many files with the same sample to read them side by side.
struct Many {
    size: u64,
    files: Vec<Duplicate>,
    left: AtomicUsize,
    /// Hashes of the whole content and what they belong to.
    hashes: Mutex<Vec<(u64, usize)>>,
}

/// Files to be read side by side.
struct Few {
    size: u64,
    files: Vec<Duplicate>,
    state: Mutex<Vec<Class>>,
    /// Parts still to be compared.
    left: AtomicU64,
    /// No two of them are equal, so there is no need to go on.
    all_differ: AtomicBool,
    /// Set if these are only some of the files with this content; the first one is among all others as well.
    whole: Option<Arc<Whole>>,
}

struct Whole {
    files: Mutex<Vec<Duplicate>>,
    left: AtomicUsize,
}

/// What is known about a file so far: equal to all files with the same number, which is that of the first one.
type Class = Option<usize>;

struct Comparer<'a> {
    keys: Keys,
    /// Held while a large file is read, if only one should be read at a time.
    one_by_one: Option<Mutex<()>>,
    cancel: &'a CancelToken,
    progress: &'a Progress,
    /// Bytes in memory.
    kept: AtomicUsize,
    unreadable: AtomicU64,
    changed: AtomicU64,
    groups: Mutex<Vec<Group>>,
}

impl Visitor for Comparer<'_> {
    type Task = Task;
    type Local = Vec<Vec<u8>>;

    fn local(&self) -> Self::Local {
        Vec::new()
    }

    fn run(&self, task: Task, buffers: &mut Self::Local, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        match task {
            Task::Start(mut tasks) => {
                // Each call wakes up one more thread.
                let step = tasks.len().div_ceil(16).max(1);
                while !tasks.is_empty() {
                    spawn(&mut tasks.drain(..step.min(tasks.len())).collect());
                }
            }
            Task::Sample(group, range) => self.sample(&group, range, buffers, spawn),
            Task::Hash(many, n) => self.hash(&many, n, buffers, spawn),
            Task::Compare(few, part) => {
                let _turn = self.one_by_one.as_ref().map(Mutex::lock);
                self.compare(&few, part, buffers);
            }
        }
    }

    fn flush(&self, _: &mut Self::Local) {}

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

impl Comparer<'_> {
    fn count(&self, error: &io::Error) {
        let counter = match error.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::NotFound => &self.changed,
            _ => &self.unreadable,
        };
        counter.fetch_add(1, Relaxed);
    }

    fn done(&self, work: u64) {
        self.progress.done.fetch_add(work, Relaxed);
    }

    fn sample(
        &self,
        group: &Arc<SameSize>,
        range: Range<usize>,
        buffers: &mut Vec<Vec<u8>>,
        spawn: &mut dyn FnMut(&mut Vec<Task>),
    ) {
        let count = range.len();
        for n in range {
            if self.stopped() {
                return;
            }
            let buffer = &mut buffer(buffers, 0, WHOLE)[..WHOLE];
            match self.read_sample(&group.files[n], buffer) {
                Ok(Some((file, len))) => self.add(group, file, &buffer[..len]),
                Ok(None) => {}
                Err(e) => self.count(&e),
            }
            self.done(OPENING);
        }
        if group.left.fetch_sub(count, Ordering::AcqRel) == count {
            self.sampled(group, spawn);
        }
    }

    /// The sample is in the buffer, with the length returned. `None`: the file is not to be compared.
    fn read_sample(
        &self,
        file: &Candidate,
        buffer: &mut [u8],
    ) -> io::Result<Option<(Duplicate, usize)>> {
        let path = list::child(&file.folder, &file.name);
        let open = read::open(&path)?;
        let Facts {
            stamp,
            links,
            attrs,
        } = super::system::facts(&open)?;
        if is_cloud_only(attrs) {
            return Ok(None);
        }
        if stamp.id == 0 {
            // There is no telling whether two names lead to the same file.
            return Err(io::ErrorKind::Unsupported.into());
        }
        if stamp.size != file.size {
            return Err(changed());
        }
        let len = if stamp.size <= WHOLE as u64 {
            let len = stamp.size as usize;
            fill(&open, &mut buffer[..len], 0)?;
            len
        } else {
            let (head, tail) = buffer[..2 * SAMPLE].split_at_mut(SAMPLE);
            fill(&open, head, 0)?;
            fill(&open, tail, stamp.size - SAMPLE as u64)?;
            2 * SAMPLE
        };
        let file = Duplicate {
            path,
            modified: stamp.modified,
            shared: links > 1,
            fresh: is_fresh(&stamp),
            stamp,
        };
        file.check(&open)?;
        Ok(Some((file, len)))
    }

    fn add(&self, group: &SameSize, file: Duplicate, sample: &[u8]) {
        let hash = self.keys.hash(0, sample);
        let first = match group.kinds.lock().entry(hash) {
            Entry::Vacant(place) => {
                let is_whole = group.size <= WHOLE as u64;
                let keep = is_whole && self.keep(sample.len());
                place.insert(Kind {
                    files: vec![file],
                    content: keep.then(|| sample.into()),
                });
                return;
            }
            Entry::Occupied(mut kind) => match &kind.get().content {
                Some(first) => first.clone(),
                None => {
                    kind.get_mut().files.push(file);
                    return;
                }
            },
        };
        // Files that differ in spite of the same hash practically do not exist; one of them would be left out.
        if *first == *sample
            && let Some(kind) = group.kinds.lock().get_mut(&hash)
        {
            kind.files.push(file);
        }
    }

    /// Whether there is still room in memory; if so, it is taken.
    fn keep(&self, len: usize) -> bool {
        let more = |kept: usize| Some(kept + len).filter(|all| *all <= KEPT);
        self.kept.try_update(Relaxed, Relaxed, more).is_ok()
    }

    /// All samples of this size have been taken.
    fn sampled(&self, group: &SameSize, spawn: &mut dyn FnMut(&mut Vec<Task>)) {
        let size = group.size;
        let mut settled = group.files.len();
        let mut tasks = Vec::new();
        for kind in std::mem::take(&mut *group.kinds.lock()).into_values() {
            let equal = kind.content.is_some();
            if let Some(content) = kind.content {
                self.kept.fetch_sub(content.len(), Relaxed);
            }
            let files = single_names(kind.files);
            if !is_worthwhile(&files) {
                continue;
            }
            if equal {
                self.report(size, files);
                continue;
            }
            settled -= files.len();
            if files.len() <= SIDE_BY_SIDE {
                self.side_by_side(size, files, None, &mut tasks);
            } else {
                let count = files.len();
                let many = Arc::new(Many {
                    size,
                    files,
                    left: AtomicUsize::new(count),
                    hashes: Mutex::default(),
                });
                tasks.extend((0..count).map(|n| Task::Hash(many.clone(), n)));
            }
        }
        self.done(size * settled as u64);
        spawn(&mut tasks);
    }

    fn hash(
        &self,
        many: &Arc<Many>,
        n: usize,
        buffers: &mut Vec<Vec<u8>>,
        spawn: &mut dyn FnMut(&mut Vec<Task>),
    ) {
        let turn = self.one_by_one.as_ref().map(Mutex::lock);
        let result = self.hash_of(&many.files[n], buffer(buffers, 0, self.chunk()));
        drop(turn);
        if self.stopped() {
            return;
        }
        match result {
            Ok(hash) => many.hashes.lock().push((hash, n)),
            Err(e) => self.count(&e),
        }
        if many.left.fetch_sub(1, Ordering::AcqRel) > 1 {
            return;
        }
        let mut hashes = std::mem::take(&mut *many.hashes.lock());
        hashes.sort_unstable();
        let mut settled = many.files.len();
        let mut tasks = Vec::new();
        for same in hashes.chunk_by(|a, b| a.0 == b.0) {
            let files: Vec<Duplicate> = same.iter().map(|&(_, n)| many.files[n].clone()).collect();
            if !is_worthwhile(&files) {
                continue;
            }
            settled -= files.len();
            if files.len() <= SIDE_BY_SIDE {
                self.side_by_side(many.size, files, None, &mut tasks);
                continue;
            }
            // Each part of them is compared with the first one, which counts once.
            settled += 1;
            let (first, others) = (&files[0], &files[1..]);
            let parts = others.chunks(SIDE_BY_SIDE - 1);
            let whole = Arc::new(Whole {
                files: Mutex::new(vec![first.clone()]),
                left: AtomicUsize::new(parts.len()),
            });
            for part in parts {
                let files = std::iter::once(first).chain(part).cloned().collect();
                self.side_by_side(many.size, files, Some(whole.clone()), &mut tasks);
            }
        }
        self.done(many.size * settled as u64);
        spawn(&mut tasks);
    }

    fn hash_of(&self, file: &Duplicate, buffer: &mut [u8]) -> io::Result<u64> {
        let open = file.open()?;
        let (mut hash, mut at) = (0, 0);
        while at < file.stamp.size && !self.stopped() {
            let len = (file.stamp.size - at).min(buffer.len() as u64) as usize;
            fill(&open, &mut buffer[..len], at)?;
            hash = self.keys.hash(hash, &buffer[..len]);
            at += len as u64;
        }
        file.check(&open)?;
        Ok(hash)
    }

    fn chunk(&self) -> usize {
        if self.one_by_one.is_some() {
            LARGE_CHUNK
        } else {
            CHUNK
        }
    }

    /// Bytes of a file that one task compares.
    fn part(&self) -> u64 {
        if self.one_by_one.is_some() {
            u64::MAX
        } else {
            PART
        }
    }

    fn side_by_side(
        &self,
        size: u64,
        files: Vec<Duplicate>,
        whole: Option<Arc<Whole>>,
        tasks: &mut Vec<Task>,
    ) {
        let parts = size.div_ceil(self.part());
        let few = Arc::new(Few {
            size,
            state: Mutex::new(vec![Some(0); files.len()]),
            files,
            left: AtomicU64::new(parts),
            all_differ: AtomicBool::new(false),
            whole,
        });
        // The last one is done first.
        tasks.extend((0..parts).rev().map(|n| Task::Compare(few.clone(), n)));
    }

    fn compare(&self, few: &Few, part: u64, buffers: &mut Vec<Vec<u8>>) {
        let from = part * self.part();
        let to = few.size.min(from.saturating_add(self.part()));
        let mut classes = few.state.lock().clone();
        self.compare_range(few, from..to, &mut classes, buffers);
        if self.stopped() {
            return;
        }
        {
            let mut state = few.state.lock();
            // Counted by whoever notices it first.
            let gone = state.iter().zip(&classes);
            let gone = gone.filter(|(state, now)| state.is_some() && now.is_none());
            self.changed.fetch_add(gone.count() as u64, Relaxed);
            let joined: Vec<Option<(usize, usize)>> =
                state.iter().zip(&classes).map(|(a, b)| a.zip(*b)).collect();
            *state = classes_of(&joined, |a, b| joined[a] == joined[b]);
            if !has_equal(&state) {
                few.all_differ.store(true, Relaxed);
            }
        }
        // The first file of a part has been counted with the others.
        let counted = few.files.len() - usize::from(few.whole.is_some());
        self.done((to - from) * counted as u64);
        if few.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.compared(few);
        }
    }

    fn compare_range(
        &self,
        few: &Few,
        range: Range<u64>,
        classes: &mut Vec<Class>,
        buffers: &mut Vec<Vec<u8>>,
    ) {
        let mut open: Vec<Option<File>> = Vec::new();
        for (n, file) in few.files.iter().enumerate() {
            let result = has_partner(classes, n).then(|| file.open());
            if matches!(result, Some(Err(_))) {
                classes[n] = None;
            }
            open.push(result.and_then(Result::ok));
        }
        let chunk = self.chunk();
        let mut at = range.start;
        while at < range.end && has_equal(classes) {
            if self.stopped() || few.all_differ.load(Relaxed) {
                break;
            }
            let len = (range.end - at).min(chunk as u64) as usize;
            for n in 0..few.files.len() {
                if let Some(file) = open[n].as_ref().filter(|_| has_partner(classes, n))
                    && fill(file, &mut buffer(buffers, n, chunk)[..len], at).is_err()
                {
                    classes[n] = None;
                }
            }
            // Those that were equal so far have all been read just now.
            *classes = classes_of(classes, |a, b| {
                classes[a] == classes[b] && buffers[a][..len] == buffers[b][..len]
            });
            at += len as u64;
        }
        for (n, file) in few.files.iter().enumerate() {
            if let (Some(_), Some(open)) = (classes[n], &open[n])
                && file.check(open).is_err()
            {
                classes[n] = None;
            }
        }
    }

    /// All parts have been compared.
    fn compared(&self, few: &Few) {
        let state = few.state.lock().clone();
        let members = |class: usize| -> Vec<Duplicate> {
            (0..state.len())
                .filter(|&n| state[n] == Some(class))
                .map(|n| few.files[n].clone())
                .collect()
        };
        if let Some(whole) = &few.whole {
            if state[0].is_some() {
                whole.files.lock().extend(members(0).into_iter().skip(1));
            }
            if whole.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                let files = std::mem::take(&mut *whole.files.lock());
                // Others may have been left out because it has changed.
                if few.files[0].open().is_ok() {
                    self.report(few.size, files);
                }
            }
            return;
        }
        for class in 0..state.len() {
            self.report(few.size, members(class));
        }
    }

    fn report(&self, size: u64, mut files: Vec<Duplicate>) {
        if !is_worthwhile(&files) {
            return;
        }
        files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let group = Group { size, files };
        self.progress.groups.fetch_add(1, Relaxed);
        self.progress.spare.fetch_add(group.spare(), Relaxed);
        self.groups.lock().push(group);
    }
}

fn is_fresh(stamp: &Stamp) -> bool {
    // Without the time that no program can set there is no certainty.
    stamp.changed == 0 || stamp.modified.max(stamp.changed) > now_filetime().saturating_sub(FRESH)
}

/// Something can be freed.
fn is_worthwhile(files: &[Duplicate]) -> bool {
    files.len() > 1 && files.iter().any(|f| !f.shared)
}

/// Several names of one file are one file.
fn single_names(mut files: Vec<Duplicate>) -> Vec<Duplicate> {
    files.sort_unstable_by(|a, b| {
        let key = |f: &Duplicate| (f.stamp.volume, f.stamp.id);
        key(a).cmp(&key(b)).then_with(|| a.path.cmp(&b.path))
    });
    files.dedup_by(|again, first| {
        let same = again.is_same_file(first);
        first.shared |= same;
        same
    });
    files
}

fn has_partner(classes: &[Class], n: usize) -> bool {
    classes[n].is_some() && (0..classes.len()).any(|m| m != n && classes[m] == classes[n])
}

fn has_equal(classes: &[Class]) -> bool {
    (0..classes.len()).any(|n| has_partner(classes, n))
}

/// Puts everything into the class of the first one that is the `same`. `None` stays `None`.
fn classes_of<T>(items: &[Option<T>], same: impl Fn(usize, usize) -> bool) -> Vec<Class> {
    let mut classes: Vec<Class> = Vec::with_capacity(items.len());
    for (n, item) in items.iter().enumerate() {
        let class = item.as_ref().map(|_| {
            let earlier = (0..n).find(|&first| classes[first] == Some(first) && same(first, n));
            earlier.unwrap_or(n)
        });
        classes.push(class);
    }
    classes
}

fn buffer(buffers: &mut Vec<Vec<u8>>, n: usize, size: usize) -> &mut [u8] {
    if buffers.len() <= n {
        buffers.resize_with(n + 1, Vec::new);
    }
    if buffers[n].len() < size {
        buffers[n].resize(size, 0);
    }
    &mut buffers[n][..size]
}

/// Reads exactly as much as fits. A file that ends before has changed.
fn fill(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        match super::system::read_at(file, buffer, offset) {
            Ok(0) => return Err(changed()),
            Ok(len) => {
                buffer = &mut buffer[len..];
                offset += len as u64;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// `None` when cancelled.
pub(super) fn same_content(a: &File, b: &File, size: u64, cancel: &CancelToken) -> Option<bool> {
    let mut buffers = [vec![0; CHUNK], vec![0; CHUNK]];
    let mut at = 0;
    while at < size {
        if cancel.is_cancelled() {
            return None;
        }
        let len = (size - at).min(CHUNK as u64) as usize;
        for (file, buffer) in [a, b].into_iter().zip(&mut buffers) {
            if fill(file, &mut buffer[..len], at).is_err() {
                return Some(false);
            }
        }
        if buffers[0][..len] != buffers[1][..len] {
            return Some(false);
        }
        at += len as u64;
    }
    Some(true)
}
