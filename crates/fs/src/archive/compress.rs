use super::folder::Folder;
use super::job::Job;
use super::output::{create_unique, message};
use super::temporary::{self, Temporary};
use super::time;
use crate::list::{self, DirBuffer, verbatim};
use fx_core::Entry;
use fx_core::entry::ATTR_DIRECTORY;
use fx_core::text::name_key;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use zip::result::{ZipError, ZipResult};
use zip::write::{FullFileOptions, SimpleFileOptions, ZipFileBuilder};
use zip::{CompressionMethod, PreparedZipFile, ZipWriter};

#[cfg_attr(windows, path = "compress/windows.rs")]
#[cfg_attr(target_os = "macos", path = "compress/macos.rs")]
mod system;

mod large;

use system::Details;

const CHUNK: usize = 256 * 1024;
/// Files up to this size are compressed in memory by several threads, bigger ones directly into the archive.
const IN_MEMORY: u64 = 4 * 1024 * 1024;
const MAX_GROWTH: u64 = 128 * 1024 * 1024;
const MAX_THREADS: usize = 16;
/// From this size on the 64-bit format is used; well below 4 GB as the file may still grow.
const LARGE: u64 = 2 * 1024 * 1024 * 1024;

const CHANGED: &str = "The file was changed while it was being compressed. Close the program that uses it and try again.";
const INTERNAL: &str = "Internal error: the operation was stopped";

/// Formats that are compressed already: trying again costs time and gains nothing.
const COMPRESSED: &[&str] = &[
    "7z", "aac", "apk", "appx", "avif", "br", "bz2", "cab", "cbr", "cbz", "crx", "docx", "epub",
    "flac", "gif", "gz", "heic", "heif", "ipa", "jar", "jpeg", "jpg", "jxl", "lz4", "lzma", "m4a",
    "m4b", "m4v", "mkv", "mov", "mp3", "mp4", "mpeg", "mpg", "msix", "nupkg", "odp", "ods", "odt",
    "ogg", "ogv", "opus", "png", "pptx", "rar", "tbz2", "tgz", "txz", "vsix", "webm", "webp",
    "whl", "wma", "wmv", "woff", "woff2", "xlsx", "xpi", "xz", "zip", "zst",
];

struct Source {
    path: PathBuf,
    /// '/' separated name within the archive.
    name: String,
    size: u64,
    modified: u64,
    created: u64,
    attrs: u32,
}

impl Source {
    fn new(path: PathBuf, name: String, entry: &Entry) -> Self {
        let Entry {
            size,
            modified,
            created,
            attrs,
            ..
        } = *entry;
        Self {
            path,
            name,
            size,
            modified,
            created,
            attrs,
        }
    }

    fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }

    fn method(&self) -> CompressionMethod {
        let extension = self
            .name
            .rsplit(['/', '.'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if self.size == 0 || COMPRESSED.contains(&extension.as_str()) {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        }
    }

    /// Whether it needs the 64-bit format.
    fn is_large(&self) -> bool {
        self.size >= LARGE
    }

    fn options(&self, details: &Details) -> ZipResult<FullFileOptions<'static, 'static>> {
        let mut options = details
            .describe(self, SimpleFileOptions::DEFAULT)
            .compression_method(self.method())
            .large_file(self.is_large());
        if let Some(modified) = time::to_dos(self.modified) {
            options = options.last_modified_time(modified);
        }
        if self.modified == 0 {
            return Ok(options.into_full_options());
        }
        // The exact times. The last access is nobody's business.
        let options = options.with_ntfs_times(self.modified, self.modified, self.created)?;
        system::add_times(options, self.modified)
    }

    /// The item in which macOS keeps what this one has besides its content.
    fn companion(&self, size: u64) -> Self {
        let (parent, leaf) = super::index::split(&self.name);
        let slash = if parent.is_empty() { "" } else { "/" };
        Self {
            path: self.path.clone(),
            name: format!("__MACOSX/{parent}{slash}._{leaf}"),
            size,
            attrs: 0,
            ..*self
        }
    }
}

pub(super) fn run(job: &Job, sources: &[PathBuf], zip: &Path) {
    let (Some(folder), Some(wanted)) = (zip.parent(), zip.file_name()) else {
        return job.error(zip, "This is not a valid name for an archive");
    };
    let wanted = wanted.to_string_lossy();
    let created = Folder::open(folder).and_then(|folder| {
        temporary::clean_up(&folder);
        let temporary = Temporary::create(&folder, 0o666)?;
        Ok((folder, temporary.file().try_clone()?, temporary))
    });
    let (target, file, mut temporary) = match created {
        Ok(created) => created,
        Err(e) => return job.error(zip, e.to_string()),
    };

    let found = scan(job, sources, temporary.path().file_name());
    job.set_total(found.iter().fold(0, |sum, s| s.size.saturating_add(sum)));
    let mut writer = Writer {
        job,
        zip: ZipWriter::new(Output::new(file)),
        added: 0,
        large: HashMap::new(),
    };
    let result = writer.add_all(found);
    let (added, large) = (writer.added, writer.large);
    // Also when cancelled, instead of leaving it to the writer, which prints errors when it is dropped.
    let finished = writer
        .zip
        .finish()
        .map_err(|e| message(&e))
        .and_then(|w| close(w).map_err(|e| e.to_string()));
    if let Err(e) = result.and(finished) {
        return job.fail(zip, e);
    }
    if !job.go_on() {
        return;
    }
    if added == 0 {
        return job.error(zip, "There is nothing to compress");
    }
    // Not before this do some servers tell that there was no room. The owner may delete the files that are in the archive.
    if let Err(e) = system::flush(temporary.file()) {
        return job.fail(zip, e.to_string());
    }
    if !large.is_empty()
        && let Err(e) = large::verify(temporary.path(), &large)
    {
        return job.error(zip, e);
    }
    let placed = create_unique(&target, &wanted, false, |name| {
        temporary.place(&target, name)
    });
    match placed {
        Ok((name, ())) => {
            job.completed();
            job.created(list::child(folder, OsStr::new(&name)));
        }
        Err(e) => job.error(zip, e.to_string()),
    }
}

/// The archive. The library asks for the position several times for each item, which would write out what little there is.
struct Output {
    writer: BufWriter<File>,
    position: u64,
}

impl Output {
    fn new(file: File) -> Self {
        Self {
            writer: BufWriter::with_capacity(CHUNK, file),
            position: 0,
        }
    }
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let len = self.writer.write(data)?;
        self.position += len as u64;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

impl Seek for Output {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if !matches!(to, SeekFrom::Current(0)) && to != SeekFrom::Start(self.position) {
            self.position = self.writer.seek(to)?;
        }
        Ok(self.position)
    }
}

/// Flush, and cut off what an item that could not be completed may have left behind the end.
fn close(output: Output) -> io::Result<()> {
    let mut file = output.writer.into_inner().map_err(|e| e.into_error())?;
    let end = file.stream_position()?;
    file.set_len(end)
}

/// Everything to be added, folders before their content.
/// `temporary`: name of the unfinished archive. It is unique, so it is recognised even if a source reaches it by another path.
fn scan(job: &Job, sources: &[PathBuf], temporary: Option<&OsStr>) -> Vec<Source> {
    const LINK: &str = "Skipped: links are not followed";
    let mut out = Vec::new();
    let mut folders = Vec::new();
    let mut seen = HashSet::new();
    let mut names = HashSet::new();
    for source in sources {
        // Only the very same path is a repetition: names that differ in case can be different files.
        if !seen.insert(verbatim(source)) {
            continue;
        }
        let entry = match list::stat(source) {
            Ok(entry) if entry.is_link() => {
                job.error(source, LINK);
                continue;
            }
            Ok(entry) => entry,
            Err(e) => {
                job.error(source, e.to_string());
                continue;
            }
        };
        // The root of a drive has no name but its letter, and that of macOS none at all.
        let mut leaf = source.file_name().map_or_else(
            || {
                source
                    .to_string_lossy()
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect()
            },
            |_| entry.name.to_string(),
        );
        if leaf.is_empty() {
            leaf = "root".into();
        }
        // Items from different folders may have the same name.
        let taken = |n: &str| names.contains(&name_key(n));
        let name = if taken(&leaf) {
            fx_core::rename::unique_name(&leaf, entry.is_dir(), &taken)
        } else {
            leaf
        };
        names.insert(name_key(&name));
        if entry.is_dir() {
            folders.push(out.len());
        }
        out.push(Source::new(source.clone(), name, &entry));
    }
    let mut buffer = DirBuffer::new();
    while let Some(at) = folders.pop() {
        let (path, name) = (out[at].path.clone(), out[at].name.clone());
        job.advance(0, &name);
        let result = list::enumerate(&path, &mut buffer, &|| !job.go_on(), &mut |chunk| {
            for raw in chunk {
                let entry = raw.to_entry();
                if Some(entry.os_name()) == temporary {
                    continue;
                }
                let child = list::child(&path, entry.os_name());
                if raw.is_link() {
                    job.error(child, LINK);
                    continue;
                }
                if raw.is_dir() {
                    folders.push(out.len());
                } else if system::belongs_to_another(&child) {
                    continue;
                }
                out.push(Source::new(child, format!("{name}/{}", entry.name), &entry));
            }
        });
        if let Err(e) = result {
            job.error(path, e.to_string());
        }
    }
    out
}

struct Writer<'a> {
    job: &'a Job,
    zip: ZipWriter<Output>,
    added: usize,
    /// The larger files in it, by name.
    large: HashMap<String, large::Written>,
}

/// Leaves a little of a larger processor to other programs, which costs no time that can be measured.
fn threads(tasks: usize) -> usize {
    let all = std::thread::available_parallelism().map_or(4, usize::from);
    (all - all / 8).min(MAX_THREADS).min(tasks)
}

/// Why the content of a file did not make it into the archive.
enum Failure {
    /// Reported; the rest goes on.
    Source(String),
    Cancelled,
}

impl Writer<'_> {
    /// Errors of single items are only reported; an `Err` means that the archive itself cannot be written.
    fn add_all(&mut self, sources: Vec<Source>) -> Result<(), String> {
        let (dirs, files): (Vec<_>, Vec<_>) = sources.into_iter().partition(Source::is_dir);
        for dir in &dirs {
            if !self.job.go_on() {
                return Ok(());
            }
            let mut details = Details::of_dir(&dir.path).unwrap_or_else(|e| {
                self.job.error(&dir.path, e.to_string());
                Details::default()
            });
            let result = dir
                .options(&details)
                .and_then(|options| self.zip.add_directory(format!("{}/", dir.name), options));
            self.settle(dir, result)?;
            self.add_companion(dir, details.companion())?;
        }
        let (small, large): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.size <= IN_MEMORY);
        self.add_small(&small)?;
        self.add_large(&large)
    }

    fn settle(&mut self, source: &Source, result: ZipResult<()>) -> Result<(), String> {
        match result {
            Ok(()) => self.added += 1,
            Err(ZipError::Io(e)) => return Err(e.to_string()),
            Err(e) => self.job.error(&source.path, message(&e)),
        }
        Ok(())
    }

    fn add_companion(&mut self, source: &Source, data: Option<Vec<u8>>) -> Result<(), String> {
        let Some(data) = data else {
            return Ok(());
        };
        let companion = source.companion(data.len() as u64);
        let prepared = companion
            .options(&Details::default())
            .and_then(|options| pack(&companion.name, options, &data));
        match prepared.and_then(|prepared| self.zip.add_prepared_file(prepared)) {
            Err(ZipError::Io(e)) => return Err(e.to_string()),
            Err(e) => self.job.error(&source.path, message(&e)),
            Ok(()) => {}
        }
        Ok(())
    }

    fn add_small(&mut self, files: &[Source]) -> Result<(), String> {
        let job = self.job;
        let next = AtomicUsize::new(0);
        let threads = threads(files.len());
        std::thread::scope(|scope| {
            // Bounded, so that finished files do not pile up in memory when the disk is slow.
            let (tx, rx) = crossbeam_channel::bounded(threads);
            for _ in 0..threads {
                let tx = tx.clone();
                let next = &next;
                let work = move || {
                    let mut buffer = vec![0; CHUNK];
                    while job.go_on() {
                        let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) else {
                            break;
                        };
                        if tx.send((file, prepare(job, file, &mut buffer))).is_err() {
                            break;
                        }
                    }
                };
                std::thread::Builder::new()
                    .name("fx-compress".into())
                    .spawn_scoped(scope, work)
                    .map_err(|e| e.to_string())?;
            }
            drop(tx);
            // Leaving early drops the receiver, which ends the threads.
            for (file, prepared) in rx {
                match prepared {
                    Ok((prepared, companion)) => {
                        let result = self.zip.add_prepared_file(prepared);
                        self.settle(file, result)?;
                        self.add_companion(file, companion)?;
                    }
                    Err(Failure::Source(e)) => job.error(&file.path, e),
                    Err(Failure::Cancelled) => return Ok(()),
                }
            }
            Ok(())
        })
    }
}

/// A small item that is in memory already.
fn pack(
    name: &str,
    options: FullFileOptions<'static, 'static>,
    data: &[u8],
) -> ZipResult<PreparedZipFile> {
    let mut builder = ZipFileBuilder::new(name, options)?;
    builder.write_all(data)?;
    builder.finish()
}

/// The compressed file, and what is to be stored next to it.
type Prepared = (PreparedZipFile, Option<Vec<u8>>);

fn prepare(job: &Job, file: &Source, buffer: &mut [u8]) -> Result<Prepared, Failure> {
    let zip_error = |e: ZipError| Failure::Source(message(&e));
    let opened = system::open(&file.path).and_then(|f| Ok((Details::of(&f)?, f)));
    let (mut details, mut reader) = match opened {
        Ok(opened) => opened,
        Err(e) => {
            job.advance(file.size, &file.name);
            return Err(Failure::Source(e.to_string()));
        }
    };
    let mut builder = file
        .options(&details)
        .and_then(|o| ZipFileBuilder::new(&file.name, o))
        .map_err(zip_error)?;
    let mut read = 0;
    copy(job, file, &mut reader, buffer, |chunk| {
        // Memory must stay bounded even if somebody writes to the file faster than we read it.
        read += chunk.len() as u64;
        if read > file.size + MAX_GROWTH {
            return Err("The file keeps growing".into());
        }
        builder.write_all(chunk).map_err(|e| e.to_string())
    })?;
    unchanged(&details, &reader, read)?;
    let prepared = builder.finish().map_err(zip_error)?;
    Ok((prepared, details.companion()))
}

/// Better no file than one that is damaged without anybody knowing. `read`: how much of it there was to read; a server may
/// come to an end too early without an error.
fn unchanged(details: &Details, file: &File, read: u64) -> Result<(), Failure> {
    match details.is_current(file) {
        Ok(true) if read == details.size() => Ok(()),
        Ok(_) => Err(Failure::Source(CHANGED.into())),
        Err(e) => Err(Failure::Source(e.to_string())),
    }
}

/// Pass the content to `write` in chunks, with progress.
fn copy(
    job: &Job,
    file: &Source,
    reader: &mut File,
    buffer: &mut [u8],
    mut write: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), Failure> {
    let mut done = 0;
    loop {
        if !job.go_on() {
            return Err(Failure::Cancelled);
        }
        let len = match reader.read(buffer) {
            Ok(0) => break,
            Ok(len) => len,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                job.advance(file.size.saturating_sub(done), &file.name);
                return Err(Failure::Source(e.to_string()));
            }
        };
        write(&buffer[..len]).map_err(Failure::Source)?;
        done += len as u64;
        job.advance(len as u64, &file.name);
    }
    Ok(())
}
