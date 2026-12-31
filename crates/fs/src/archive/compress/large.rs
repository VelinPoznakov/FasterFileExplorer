//! Larger files go directly into the archive, in blocks that several threads compress at the same time.
//!
//! Every block becomes a piece of a DEFLATE stream that ends with a whole byte, so that the pieces only have to be written
//! one after the other. A compressor is told what comes before its block, and can refer to it as if it had done that, too.
use super::{CHANGED, Details, Failure, INTERNAL, Source, Writer, system, threads, unchanged};
use crate::archive::index::Index;
use crate::archive::job::Job;
use crate::archive::output::{fill, message};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use flate2::{Compress, Compression, Crc, Decompress, FlushCompress, FlushDecompress, Status};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use zip::result::ZipResult;
use zip::write::FullFileOptions;
use zip::{CompressionMethod, ZipReadOptions};

const BLOCK: usize = 1024 * 1024;
/// How far back DEFLATE can refer.
const WINDOW: usize = 32 * 1024;
/// Sizes from here on are only possible in the 64-bit format.
const LIMIT_32: u64 = u32::MAX as u64;
/// What the library adds at the end of a DEFLATE stream to which it has contributed nothing: an empty last block.
const LAST_BLOCK: u64 = 2;

const WRONG: &str = "The archive was not written correctly and has been removed. Try again.";

/// What has to be written, in this order.
enum Step<'a> {
    Start {
        file: &'a Source,
        options: ZipResult<FullFileOptions<'static, 'static>>,
        companion: Option<Vec<u8>>,
    },
    /// Comes as soon as it is compressed. If it never does, its thread has crashed.
    Block(Receiver<Result<Packed, String>>),
    /// The whole file has been read, or something went wrong.
    End(Result<(), Failure>),
}

struct Packed {
    data: Vec<u8>,
    crc: Crc,
    size: usize,
}

/// A block of a file, and before it what the compressor may refer to.
struct Raw {
    buffer: Box<[u8]>,
    start: usize,
    end: usize,
}

impl Raw {
    fn new() -> Self {
        Self {
            buffer: vec![0; WINDOW + BLOCK].into(),
            start: 0,
            end: 0,
        }
    }

    fn before(&self) -> &[u8] {
        &self.buffer[..self.start]
    }

    fn block(&self) -> &[u8] {
        &self.buffer[self.start..self.end]
    }
}

struct Reading<'a> {
    file: &'a Source,
    details: Details,
    reader: File,
    done: u64,
    method: CompressionMethod,
    /// The end of the last block.
    before: Vec<u8>,
}

/// Reads one file after the other, for whichever thread has nothing to do.
struct Queue<'a> {
    job: &'a Job,
    files: std::slice::Iter<'a, Source>,
    reading: Option<Reading<'a>>,
    /// `None` when there is nothing more to come. Only this much is worked on in advance.
    steps: Option<Sender<Step<'a>>>,
}

/// Somebody waits for the block that has just been read.
struct Task {
    method: CompressionMethod,
    result: Sender<Result<Packed, String>>,
}

impl<'a> Queue<'a> {
    fn next(&mut self, raw: &mut Raw) -> Option<Task> {
        let task = self.advance(raw);
        if task.is_none() {
            self.steps = None;
        }
        task
    }

    fn advance(&mut self, raw: &mut Raw) -> Option<Task> {
        loop {
            // Fails when nobody writes any longer.
            let steps = self.steps.as_ref()?;
            if !self.job.go_on() {
                return None;
            }
            let Some(reading) = &mut self.reading else {
                let file = self.files.next()?;
                match open(file) {
                    Ok((reading, start)) => {
                        steps.send(start).ok()?;
                        self.reading = Some(reading);
                    }
                    Err(e) => {
                        self.job.advance(file.size, &file.name);
                        self.job.error(&file.path, e.to_string());
                    }
                }
                continue;
            };
            let result = match reading.read(raw) {
                Ok(0) => unchanged(&reading.details, &reading.reader, reading.done),
                // It cannot be the file that was opened, and might grow forever.
                Ok(_) if reading.done > reading.details.size() => {
                    Err(Failure::Source(CHANGED.into()))
                }
                Ok(len) => {
                    let (result, block) = bounded(1);
                    steps.send(Step::Block(block)).ok()?;
                    self.job.advance(len as u64, &reading.file.name);
                    let method = reading.method;
                    return Some(Task { method, result });
                }
                Err(e) => {
                    let missing = reading.file.size.saturating_sub(reading.done);
                    self.job.advance(missing, &reading.file.name);
                    Err(Failure::Source(e.to_string()))
                }
            };
            steps.send(Step::End(result)).ok()?;
            self.reading = None;
        }
    }
}

/// Most failures happen here, before anything is written.
fn open(file: &Source) -> std::io::Result<(Reading<'_>, Step<'_>)> {
    let reader = system::open(&file.path)?;
    let mut details = Details::of(&reader)?;
    let start = Step::Start {
        file,
        options: file.options(&details),
        companion: details.companion(),
    };
    let reading = Reading {
        file,
        details,
        reader,
        done: 0,
        method: file.method(),
        before: Vec::new(),
    };
    Ok((reading, start))
}

impl Reading<'_> {
    fn read(&mut self, raw: &mut Raw) -> std::io::Result<usize> {
        raw.start = self.before.len();
        raw.buffer[..raw.start].copy_from_slice(&self.before);
        let len = fill(
            &mut self.reader,
            &mut raw.buffer[raw.start..raw.start + BLOCK],
        )?;
        raw.end = raw.start + len;
        self.done += len as u64;
        if self.method == CompressionMethod::Deflated {
            self.before.clear();
            let from = raw.end.saturating_sub(WINDOW);
            self.before.extend_from_slice(&raw.buffer[from..raw.end]);
        }
        Ok(len)
    }
}

/// What a thread uses again and again.
struct Packer {
    compressor: Compress,
    decompressor: Decompress,
    check: Vec<u8>,
}

/// `data`: any buffer, for the result.
fn pack(
    raw: &Raw,
    method: CompressionMethod,
    packer: &mut Packer,
    mut data: Vec<u8>,
) -> Result<Packed, String> {
    let block = raw.block();
    let mut crc = Crc::new();
    crc.update(block);
    data.clear();
    if method == CompressionMethod::Deflated {
        deflate(&mut packer.compressor, raw.before(), block, &mut data)?;
        if !packer.is_right(raw, &data) {
            return Err(WRONG.into());
        }
    } else {
        data.extend_from_slice(block);
    }
    Ok(Packed {
        data,
        crc,
        size: block.len(),
    })
}

impl Packer {
    fn new() -> Self {
        Self {
            compressor: Compress::new(Compression::default(), false),
            decompressor: Decompress::new(false),
            check: Vec::new(),
        }
    }

    /// Whether `data` really becomes the block again. The owner may delete the file that it comes from.
    fn is_right(&mut self, raw: &Raw, data: &[u8]) -> bool {
        self.decompressor.reset(false);
        if raw.start > 0 && self.decompressor.set_dictionary(raw.before()).is_err() {
            return false;
        }
        self.check.clear();
        // More than needed, so that it does not stop before the end of `data`.
        self.check.reserve(BLOCK + 1024);
        let result = self
            .decompressor
            .decompress_vec(data, &mut self.check, FlushDecompress::Sync);
        // It must also end with a whole byte, or the next block could not follow.
        matches!(result, Ok(Status::Ok))
            && data.ends_with(&[0, 0, 0xFF, 0xFF])
            && self.decompressor.total_in() == data.len() as u64
            && self.check == raw.block()
    }
}

fn deflate(
    compressor: &mut Compress,
    before: &[u8],
    block: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), String> {
    compressor.reset();
    if !before.is_empty() {
        compressor
            .set_dictionary(before)
            .map_err(|e| e.to_string())?;
    }
    // Enough at the first attempt, whatever the content.
    out.reserve(block.len() + block.len() / 64 + 1024);
    loop {
        let done = compressor.total_in() as usize;
        compressor
            .compress_vec(&block[done..], out, FlushCompress::Sync)
            .map_err(|e| e.to_string())?;
        // Room that is left is the sign that nothing was held back.
        if compressor.total_in() == block.len() as u64 && out.len() < out.capacity() {
            return Ok(());
        }
        out.reserve(BLOCK);
    }
}

/// A file that is being written.
struct Open<'a> {
    file: &'a Source,
    companion: Option<Vec<u8>>,
    crc: Crc,
    size: u64,
    packed: u64,
}

/// What the finished archive must say about a file.
#[derive(PartialEq, Debug)]
pub(super) struct Written {
    method: CompressionMethod,
    crc: u32,
    size: u64,
    packed: u64,
}

impl Writer<'_> {
    pub fn add_large(&mut self, files: &[Source]) -> Result<(), String> {
        if files.is_empty() {
            return Ok(());
        }
        let blocks: u64 = files.iter().map(|f| f.size.div_ceil(BLOCK as u64)).sum();
        let threads = threads(usize::try_from(blocks).unwrap_or(usize::MAX));
        std::thread::scope(|scope| {
            // Bounded, so that blocks do not pile up in memory when the disk is slow.
            let (steps_tx, steps) = bounded(threads);
            let (spare, spares) = unbounded::<Vec<u8>>();
            let queue = Arc::new(Mutex::new(Queue {
                job: self.job,
                files: files.iter(),
                reading: None,
                steps: Some(steps_tx),
            }));
            for _ in 0..threads {
                let (queue, spares) = (queue.clone(), spares.clone());
                let work = move || {
                    let mut raw = Raw::new();
                    let mut packer = Packer::new();
                    loop {
                        let task = queue.lock().next(&mut raw);
                        let Some(Task { method, result }) = task else {
                            break;
                        };
                        let data = spares.try_recv().unwrap_or_default();
                        // Nobody may be waiting any longer.
                        let _ = result.send(pack(&raw, method, &mut packer, data));
                    }
                };
                std::thread::Builder::new()
                    .name("fx-compress".into())
                    .spawn_scoped(scope, work)
                    .map_err(|e| e.to_string())?;
            }
            // Then nothing is waited for even if all threads crash.
            drop(queue);
            // Leaving early drops the receiver, which ends the threads.
            self.write_steps(steps, spare)
        })
    }

    fn write_steps(
        &mut self,
        steps: Receiver<Step<'_>>,
        spare: Sender<Vec<u8>>,
    ) -> Result<(), String> {
        let mut open: Option<Open> = None;
        for step in steps {
            match step {
                Step::Start {
                    file,
                    options,
                    companion,
                } => {
                    let started = options.and_then(|o| self.zip.start_file(file.name.as_str(), o));
                    if started.is_err() {
                        self.settle(file, started)?;
                        continue;
                    }
                    open = Some(Open {
                        file,
                        companion,
                        crc: Crc::new(),
                        size: 0,
                        packed: 0,
                    });
                }
                Step::Block(block) => {
                    let block = block.recv().map_err(|_| INTERNAL)??;
                    // Otherwise it could not be started, which has been reported.
                    if let Some(open) = &mut open {
                        self.write_packed(&block.data)?;
                        open.crc.combine(&block.crc);
                        open.size += block.size as u64;
                        open.packed += block.data.len() as u64;
                    }
                    let _ = spare.send(block.data);
                }
                Step::End(result) => {
                    let Some(open) = open.take() else {
                        continue;
                    };
                    let too_large = open.size.max(open.packed + LAST_BLOCK) >= LIMIT_32
                        && !open.file.is_large();
                    match result {
                        Ok(()) if !too_large => self.complete(open)?,
                        // It was small when it was found.
                        Ok(()) => self.give_up(open.file, Failure::Source(CHANGED.into()))?,
                        Err(failure) => self.give_up(open.file, failure)?,
                    }
                }
            }
        }
        match open {
            Some(open) if !self.job.go_on() => self.give_up(open.file, Failure::Cancelled),
            Some(_) => Err(INTERNAL.into()),
            None => Ok(()),
        }
    }

    /// Past the library, which would compress it once more.
    fn write_packed(&mut self, data: &[u8]) -> Result<(), String> {
        // SAFETY: this only appends to the item being written; `complete` tells the library what it is.
        let writer = unsafe { self.zip.get_mut() }.ok_or(INTERNAL)?;
        writer.write_all(data).map_err(|e| e.to_string())
    }

    fn complete(&mut self, open: Open) -> Result<(), String> {
        let crc = open.crc.sum();
        // SAFETY: the item is still being written, and these are the size and the checksum of all that is in it.
        unsafe { self.zip.set_file_metadata(open.size, crc) }.map_err(|e| message(&e))?;
        let method = open.file.method();
        let last = if method == CompressionMethod::Deflated {
            LAST_BLOCK
        } else {
            0
        };
        let written = Written {
            method,
            crc,
            size: open.size,
            packed: open.packed + last,
        };
        self.large.insert(open.file.name.clone(), written);
        self.added += 1;
        self.add_companion(open.file, open.companion)
    }

    fn give_up(&mut self, file: &Source, failure: Failure) -> Result<(), String> {
        self.zip.abort_file().map_err(|e| message(&e))?;
        if let Failure::Source(e) = failure {
            self.job.error(&file.path, e);
        }
        Ok(())
    }
}

/// Read the directory of the finished archive the way we read any other, and what is written in front of the larger files.
/// Their contents have been checked block by block.
pub(super) fn verify(zip: &Path, large: &HashMap<String, Written>) -> Result<(), String> {
    let file = File::open(zip).map_err(|e| e.to_string())?;
    let mut reader = file.try_clone().map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let wrong = |_| WRONG.to_owned();
    let index = Index::read(file, len, crate::text::oem()).map_err(|_| WRONG)?;
    let mut found = 0;
    for (at, item) in index.items.iter().enumerate() {
        let Some(expected) = large.get(&item.name) else {
            continue;
        };
        let entry = index.metadata.entry(at).map_err(wrong)?;
        let there = Written {
            method: entry.compression(),
            crc: entry.crc32(),
            size: entry.size(),
            packed: entry.compressed_size(),
        };
        // This also compares with what is written in front of the content.
        let options = ZipReadOptions::new().enforce_header_consistency(true);
        entry.with_reader(&mut reader, options).map_err(wrong)?;
        if there != *expected {
            return Err(WRONG.into());
        }
        found += 1;
    }
    if found != large.len() {
        return Err(WRONG.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};

    /// Pseudo-random numbers with much repetition in them.
    fn content(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        let mut roll = |most: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) as usize % most
        };
        let mut out: Vec<u8> = Vec::new();
        while out.len() < len {
            match roll(3) {
                0 => out.resize(out.len() + roll(5000), roll(256) as u8),
                1 => out.extend((0..roll(3000)).map(|_| roll(256) as u8)),
                _ => {
                    // From as far away as possible, and farther.
                    let from = out.len().saturating_sub(roll(WINDOW + 1000));
                    let copied = out[from..(from + roll(40_000)).min(out.len())].to_vec();
                    out.extend(copied);
                }
            }
        }
        out.truncate(len);
        out
    }

    #[test]
    fn pieces_make_a_stream() {
        let mut packer = Packer::new();
        for seed in 0..60 {
            let data = content(300_000, seed);
            let mut stream = Vec::new();
            let mut crc = Crc::new();
            let mut at = 0;
            // Blocks of all sizes, also smaller than the window.
            while at < data.len() {
                let end = data
                    .len()
                    .min(at + 1 + (seed as usize * 7919 + at) % 90_000);
                let start = at.min(WINDOW);
                let mut raw = Raw {
                    buffer: data[at - start..end].into(),
                    start,
                    end: end - at + start,
                };
                let deflated = CompressionMethod::Deflated;
                // A buffer that has been used, and is too small.
                let packed = pack(&raw, deflated, &mut packer, vec![1; 10]).unwrap();
                assert_eq!(packed.size, end - at);
                assert!(packer.is_right(&raw, &packed.data));
                assert!(!packer.is_right(&raw, &packed.data[..packed.data.len() - 1]));
                raw.buffer[raw.start + packed.size / 2] ^= 4;
                assert!(!packer.is_right(&raw, &packed.data));
                stream.extend(packed.data);
                crc.combine(&packed.crc);
                at = end;
            }
            stream.extend([3, 0]);
            let mut whole = Crc::new();
            whole.update(&data);
            assert_eq!(crc.sum(), whole.sum());
            let mut back = Vec::with_capacity(data.len() + 1);
            let mut decompressor = Decompress::new(false);
            let status = decompressor
                .decompress_vec(&stream, &mut back, FlushDecompress::Finish)
                .unwrap();
            assert_eq!(status, Status::StreamEnd);
            assert_eq!(decompressor.total_in(), stream.len() as u64);
            assert!(back == data, "seed {seed}");
        }
    }

    #[test]
    fn output_that_does_not_fit_at_once() {
        let data = content(500_000, 5);
        let mut compressor = Compress::new(Compression::default(), false);
        let (mut whole, mut parts) = (Vec::new(), Vec::new());
        deflate(&mut compressor, &[], &data, &mut whole).unwrap();
        compressor.reset();
        // As in `deflate`, but with hardly any room.
        loop {
            parts.reserve_exact(1000);
            let done = compressor.total_in() as usize;
            compressor
                .compress_vec(&data[done..], &mut parts, FlushCompress::Sync)
                .unwrap();
            if compressor.total_in() == data.len() as u64 && parts.len() < parts.capacity() {
                break;
            }
        }
        for mut stream in [whole, parts] {
            stream.extend([3, 0]);
            let mut back = Vec::with_capacity(data.len() + 1);
            let status = Decompress::new(false)
                .decompress_vec(&stream, &mut back, FlushDecompress::Finish)
                .unwrap();
            assert!(status == Status::StreamEnd && back == data);
        }
    }

    /// As a server may do it: no error, and nothing else to see.
    #[test]
    fn files_that_end_too_early_are_noticed() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("file");
        std::fs::write(&path, [1; 100]).unwrap();
        let file = system::open(&path).unwrap();
        let details = Details::of(&file).unwrap();
        assert!(unchanged(&details, &file, 100).is_ok());
        for read in [0, 99, 101] {
            let result = unchanged(&details, &file, read);
            assert!(matches!(result, Err(Failure::Source(e)) if e == CHANGED));
        }
    }

    #[test]
    fn wrong_archives_are_noticed() {
        let t = tempfile::tempdir().unwrap();
        let (big, zip) = (t.path().join("big"), t.path().join("a.zip"));
        std::fs::write(&big, content(5 << 20, 1)).unwrap();
        let handle = crate::archive::start_compress(
            vec![big.clone()],
            zip.clone(),
            std::sync::Arc::new(|| {}),
        );
        assert!(handle.outcome.recv().unwrap().errors.is_empty());
        let right = || {
            let mut archive = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
            let entry = archive.by_name("big").unwrap();
            Written {
                method: entry.compression(),
                crc: entry.crc32(),
                size: entry.size(),
                packed: entry.compressed_size(),
            }
        };
        let check = |name: &str, written| verify(&zip, &HashMap::from([(name.into(), written)]));
        assert_eq!(check("big", right()), Ok(()));
        assert!(check("other", right()).is_err());
        let mut wrong = [right(), right(), right(), right()];
        wrong[0].method = CompressionMethod::Stored;
        wrong[1].crc ^= 1;
        wrong[2].size += 1;
        wrong[3].packed -= 1;
        for written in wrong {
            assert!(check("big", written).is_err());
        }
        // Method, checksum and sizes in front of the content.
        for at in [8, 14, 18, 22] {
            let expected = right();
            let mut file = File::options().read(true).write(true).open(&zip).unwrap();
            let mut byte = [0];
            file.seek(SeekFrom::Start(at)).unwrap();
            file.read_exact(&mut byte).unwrap();
            file.seek(SeekFrom::Start(at)).unwrap();
            file.write_all(&[byte[0] ^ 1]).unwrap();
            assert!(check("big", expected).is_err(), "{at}");
            file.seek(SeekFrom::Start(at)).unwrap();
            file.write_all(&byte).unwrap();
        }
        assert_eq!(check("big", right()), Ok(()));
    }
}
