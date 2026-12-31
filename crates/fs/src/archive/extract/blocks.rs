//! Extracting from .7z files: a block is unpacked once, by one thread, whatever is wanted from it. Creating files takes most
//! of the time when there are many, so other threads do that for the smaller ones.
use super::{Created, Failure, LARGE, MAX_THREADS, Run, Worker, fill, read_error};
use crate::archive::plan::Plan;
use crate::archive::sevenzip::{Blocks, Content, DAMAGED, Source};
use crate::list;
use crossbeam_channel::{Receiver, Sender};
use std::fs::File;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// How many complete files may wait for being written. None of them is large.
const WAITING: usize = 64;

/// A file that is wanted. An item can be wanted several times, on its own and with its folder.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Wanted {
    item: usize,
    /// Index into `Plan::files`.
    file: usize,
}

/// What has to be read, and in which order.
pub(super) struct Work {
    /// Files without content.
    empty: Vec<Wanted>,
    /// Sorted, so that what is in the same block is together.
    wanted: Vec<Wanted>,
    /// Blocks with their part of `wanted`. A block is there again for each time that one of its items is wanted again.
    tasks: Vec<(usize, Range<usize>)>,
    /// Bytes that are unpacked only to get to something behind them.
    pub skipped: u64,
}

impl Work {
    pub fn new(plan: &Plan, blocks: &Blocks, size: impl Fn(usize) -> u64) -> Self {
        let files = plan.files.iter().enumerate();
        let all = files.map(|(file, f)| Wanted { item: f.item, file });
        let (mut rest, empty): (Vec<_>, Vec<_>) =
            all.partition(|w| blocks.block_of(w.item).is_some());
        rest.sort_unstable();
        let mut wanted: Vec<Wanted> = Vec::with_capacity(rest.len());
        let mut tasks: Vec<(usize, Range<usize>)> = Vec::new();
        while !rest.is_empty() {
            let mut again = Vec::new();
            let start = wanted.len();
            for w in rest {
                if wanted[start..].last().is_some_and(|l| l.item == w.item) {
                    again.push(w);
                    continue;
                }
                let block = blocks.block_of(w.item).unwrap_or_default();
                match tasks.last_mut() {
                    Some((b, range)) if *b == block && range.end > start => range.end += 1,
                    _ => tasks.push((block, wanted.len()..wanted.len() + 1)),
                }
                wanted.push(w);
            }
            rest = again;
        }
        let read = |(block, range): &(usize, Range<usize>)| -> u64 {
            let part = &wanted[range.clone()];
            let all: u64 = (blocks.first_item(*block)..=part[part.len() - 1].item)
                .map(&size)
                .fold(0, u64::saturating_add);
            part.iter()
                .fold(all, |all, w| all.saturating_sub(size(w.item)))
        };
        let skipped = tasks.iter().map(read).fold(0, u64::saturating_add);
        Self {
            empty,
            wanted,
            tasks,
            skipped,
        }
    }
}

/// A file with its complete, verified content.
type Ready = (usize, Vec<u8>);

impl Run<'_> {
    pub(super) fn extract_blocks(
        &self,
        blocks: &Blocks,
        work: &Work,
        dirs: &[Option<PathBuf>],
    ) -> Vec<Created> {
        let threads = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(MAX_THREADS);
        let small = work
            .wanted
            .iter()
            .filter(|w| self.index.items[w.item].size < LARGE)
            .count();
        let writers = threads.min(small + work.empty.len());
        let readers = threads
            .min(work.tasks.len())
            .min(blocks.at_once(work.tasks.iter().map(|(block, _)| *block)));
        let next = AtomicUsize::new(0);
        let (to_writers, ready) = crossbeam_channel::bounded(WAITING);
        std::thread::scope(|scope| {
            let mut threads = Vec::new();
            for _ in 0..writers {
                let ready = ready.clone();
                let write = move || self.write_ready(&ready, dirs);
                threads.extend(spawn(scope, write));
            }
            // Without a writer nothing may wait for one.
            let to_writers = (!threads.is_empty()).then_some(to_writers);
            drop(ready);
            for _ in 1..readers {
                let to_writers = to_writers.clone();
                let next = &next;
                let read = move || self.read_blocks(blocks, work, dirs, next, to_writers.as_ref());
                threads.extend(spawn(scope, read));
            }
            let mut created = self.read_blocks(blocks, work, dirs, &next, to_writers.as_ref());
            created.extend(self.create_empty(work, dirs, to_writers.as_ref()));
            // Lets the writers come to their end.
            drop(to_writers);
            for thread in threads {
                match thread.join() {
                    Ok(more) => created.extend(more),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
            created
        })
    }

    fn write_ready(&self, ready: &Receiver<Ready>, dirs: &[Option<PathBuf>]) -> Vec<Created> {
        let mut worker = Worker::new(self);
        let mut created = Vec::new();
        for (file, content) in ready {
            if !self.job.go_on() {
                break;
            }
            created.extend(worker.write(dirs, file, &content[..]));
        }
        created
    }

    fn create_empty(
        &self,
        work: &Work,
        dirs: &[Option<PathBuf>],
        to_writers: Option<&Sender<Ready>>,
    ) -> Vec<Created> {
        let mut worker = Worker::new(self);
        let mut created = Vec::new();
        for w in &work.empty {
            if !self.job.go_on() {
                break;
            }
            created.extend(worker.pass_on(dirs, w.file, Vec::new(), to_writers));
        }
        created
    }

    fn read_blocks(
        &self,
        blocks: &Blocks,
        work: &Work,
        dirs: &[Option<PathBuf>],
        next: &AtomicUsize,
        to_writers: Option<&Sender<Ready>>,
    ) -> Vec<Created> {
        let mut created = Vec::new();
        let mut worker = Worker::new(self);
        let go_on = || self.job.go_on();
        let mut source = None;
        while self.job.go_on() {
            let Some((block, range)) = work.tasks.get(next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            let wanted = &work.wanted[range.clone()];
            let source = match &mut source {
                Some(open) => open,
                None => match File::open(list::verbatim(self.zip)) {
                    Ok(file) => source.insert(Source::new(file, &go_on)),
                    Err(e) => {
                        self.not_read(wanted, &e.to_string());
                        continue;
                    }
                },
            };
            // `taking` is still set afterwards if the library or our own code panicked while it had the item.
            let (mut done, mut taking) = (0, None);
            let result = blocks.unpack(*block, source, &mut |item, content| {
                let Some(w) = wanted.get(done) else {
                    return false;
                };
                if w.item != item {
                    let next = &self.plan.files[w.file].name;
                    return worker.skip(content, next);
                }
                done += 1;
                taking = Some(*w);
                created.extend(worker.take(dirs, w.file, content, to_writers));
                taking = None;
                self.job.go_on() && done < wanted.len()
            });
            let disk_error = source.error.take();
            if !self.job.go_on() {
                break;
            }
            if let Some(w) = taking {
                self.not_read(&[w], disk_error.as_deref().unwrap_or("The item is damaged"));
            }
            if done < wanted.len() {
                let reason = disk_error.unwrap_or_else(|| match result {
                    Err(e) if e != DAMAGED => e,
                    _ => "The archive is damaged, and the item cannot be reached".into(),
                });
                self.not_read(&wanted[done..], &reason);
            }
        }
        created
    }

    fn not_read(&self, wanted: &[Wanted], reason: &str) {
        for w in wanted {
            self.report(w.item, (reason.to_owned(), false), 0);
        }
    }
}

fn spawn<'scope, T: Send + 'scope>(
    scope: &'scope std::thread::Scope<'scope, '_>,
    work: impl FnOnce() -> T + Send + 'scope,
) -> Option<std::thread::ScopedJoinHandle<'scope, T>> {
    std::thread::Builder::new()
        .name("fx-extract".into())
        .spawn_scoped(scope, work)
        .ok()
}

impl Worker<'_> {
    /// The file that is wanted has been reached.
    fn take(
        &mut self,
        dirs: &[Option<PathBuf>],
        file: usize,
        content: &mut Content,
        to_writers: Option<&Sender<Ready>>,
    ) -> Option<Created> {
        let item = self.run.plan.files[file].item;
        let size = self.run.index.items[item].size;
        if size >= LARGE {
            return self.write(dirs, file, content);
        }
        let mut data = vec![0; size as usize];
        let read = fill(content, &mut data).and_then(|len| {
            // Only at the end is the checksum verified.
            Ok((len, fill(content, &mut [0])?))
        });
        let failure: Failure = match read {
            Ok((len, 0)) if len == data.len() => {
                return self.pass_on(dirs, file, data, to_writers);
            }
            Ok((_, 0)) => ("The item is incomplete".into(), false),
            Ok(_) => ("The item is larger than the archive says".into(), false),
            Err(e) => read_error(e),
        };
        self.run.report_unless_cancelled(item, failure, 0);
        None
    }

    /// Create the file now or let one of the writers do it.
    fn pass_on(
        &mut self,
        dirs: &[Option<PathBuf>],
        file: usize,
        content: Vec<u8>,
        to_writers: Option<&Sender<Ready>>,
    ) -> Option<Created> {
        match to_writers {
            // If they are gone, the operation is over.
            Some(writers) => {
                let _ = writers.send((file, content));
                None
            }
            None => self.write(dirs, file, &content[..]),
        }
    }

    /// False = there is no way to get past it, or the operation was cancelled.
    fn skip(&mut self, content: &mut Content, next: &str) -> bool {
        while self.run.job.go_on() {
            match fill(content, &mut self.buffer) {
                Ok(0) => return true,
                Ok(len) => self.run.job.advance(len as u64, next),
                // A wrong checksum is no problem of the others.
                Err(_) => return !content.broken,
            }
        }
        false
    }
}
