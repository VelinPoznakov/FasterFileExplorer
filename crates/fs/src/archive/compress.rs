use super::job::Job;
use super::{Unfinished, create_unique, message, time};
use crate::list::{self, DirBuffer, verbatim};
use crate::win;
use fx_core::Entry;
use fx_core::entry::{ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use fx_core::text::name_key;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_SEQUENTIAL_SCAN, MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::core::PCWSTR;
use zip::result::{ZipError, ZipResult};
use zip::write::{FullFileOptions, SimpleFileOptions, ZipFileBuilder};
use zip::{CompressionMethod, PreparedZipFile, System, ZipWriter};

const CHUNK: usize = 256 * 1024;
/// Files up to this size are compressed in memory by several threads, bigger ones directly into the archive.
const IN_MEMORY: u64 = 4 * 1024 * 1024;
const MAX_GROWTH: u64 = 128 * 1024 * 1024;
const MAX_THREADS: usize = 8;
/// From this size on the 64-bit format is used; well below 4 GB as the file may still grow.
const LARGE: u64 = 2 * 1024 * 1024 * 1024;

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

    fn options(&self) -> ZipResult<FullFileOptions<'static, 'static>> {
        let extension = self
            .name
            .rsplit(['/', '.'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let method = if self.size == 0 || COMPRESSED.contains(&extension.as_str()) {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        let kept = ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_DIRECTORY | ATTR_ARCHIVE;
        let mut options = SimpleFileOptions::DEFAULT
            .system(System::Dos)
            .external_attributes(self.attrs & kept)
            .compression_method(method)
            .large_file(self.size >= LARGE);
        if let Some(modified) = time::to_dos(self.modified) {
            options = options.last_modified_time(modified);
        }
        if self.modified == 0 {
            return Ok(options.into_full_options());
        }
        // The exact times. The last access is nobody's business.
        options.with_ntfs_times(self.modified, self.modified, self.created)
    }
}

pub(super) fn run(job: &Job, sources: &[PathBuf], zip: &Path) {
    let (Some(folder), Some(wanted)) = (zip.parent(), zip.file_name()) else {
        return job.error(zip, "This is not a valid name for an archive");
    };
    let wanted = wanted.to_string_lossy();
    // Unique, so that it is recognised by its name alone, even if a source reaches it by another path.
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let unique = (
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        fx_core::format::now_filetime(),
    );
    let temp_name = format!("~{:x}-{:x}-{:x}.zip.tmp", unique.0, unique.1, unique.2);
    let temp = list::child(&verbatim(folder), OsStr::new(&temp_name));
    let file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
        Ok(file) => file,
        Err(e) => return job.error(zip, e.to_string()),
    };
    let mut unfinished = Unfinished::new(&temp);

    let found = scan(job, sources, &temp_name);
    job.set_total(found.iter().fold(0, |sum, s| s.size.saturating_add(sum)));
    let mut writer = Writer {
        job,
        zip: ZipWriter::new(BufWriter::with_capacity(CHUNK, file)),
        added: 0,
    };
    let result = writer.add_all(found);
    let added = writer.added;
    // Also when cancelled: the writer would finish the archive on its own when dropped, later than the file is removed.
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
    match create_unique(folder, &wanted, false, |target| rename_new(&temp, target)) {
        Ok((name, ())) => {
            unfinished.keep = true;
            job.completed();
            job.created(list::child(folder, OsStr::new(&name)));
        }
        Err(e) => job.error(zip, e.to_string()),
    }
}

/// Flush, and cut off what an item that could not be completed may have left behind the end.
fn close(writer: BufWriter<File>) -> io::Result<()> {
    let mut file = writer.into_inner().map_err(|e| e.into_error())?;
    let end = file.stream_position()?;
    file.set_len(end)
}

/// Rename that fails if the target exists, unlike `std::fs::rename`.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (win::wide(from)?, win::wide(to)?);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    }?;
    Ok(())
}

/// Everything to be added, folders before their content.
fn scan(job: &Job, sources: &[PathBuf], temp_name: &str) -> Vec<Source> {
    const LINK: &str = "Skipped: links are not followed";
    let mut out = Vec::new();
    let mut folders = Vec::new();
    let mut seen = HashSet::new();
    let mut names = HashSet::new();
    for source in sources {
        if !seen.insert(name_key(&verbatim(source).to_string_lossy())) {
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
        // The root of a drive has no name but its letter.
        let leaf = source.file_name().map_or_else(
            || {
                source
                    .to_string_lossy()
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect()
            },
            |_| entry.name.to_string(),
        );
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
                if &*entry.name == temp_name {
                    continue;
                }
                let child = list::child(&path, entry.os_name());
                if raw.is_link() {
                    job.error(child, LINK);
                    continue;
                }
                if raw.is_dir() {
                    folders.push(out.len());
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
    zip: ZipWriter<BufWriter<File>>,
    added: usize,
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
            let result = dir
                .options()
                .and_then(|options| self.zip.add_directory(dir.name.as_str(), options));
            self.settle(dir, result)?;
        }
        let (small, large): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.size <= IN_MEMORY);
        self.add_small(&small)?;
        let mut buffer = vec![0; CHUNK];
        for file in &large {
            if !self.job.go_on() {
                return Ok(());
            }
            self.add_large(file, &mut buffer)?;
        }
        Ok(())
    }

    fn settle(&mut self, source: &Source, result: ZipResult<()>) -> Result<(), String> {
        match result {
            Ok(()) => self.added += 1,
            Err(ZipError::Io(e)) => return Err(e.to_string()),
            Err(e) => self.job.error(&source.path, message(&e)),
        }
        Ok(())
    }

    fn add_small(&mut self, files: &[Source]) -> Result<(), String> {
        let job = self.job;
        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .min(MAX_THREADS)
            .min(files.len());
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
                    Ok(prepared) => {
                        let result = self.zip.add_prepared_file(prepared);
                        self.settle(file, result)?;
                    }
                    Err(Failure::Source(e)) => job.error(&file.path, e),
                    Err(Failure::Cancelled) => return Ok(()),
                }
            }
            Ok(())
        })
    }

    fn add_large(&mut self, file: &Source, buffer: &mut [u8]) -> Result<(), String> {
        // Opened first: most failures happen here, before anything is written.
        let mut reader = match open(&file.path) {
            Ok(reader) => reader,
            Err(e) => {
                self.job.advance(file.size, &file.name);
                self.job.error(&file.path, e.to_string());
                return Ok(());
            }
        };
        let started = file
            .options()
            .and_then(|options| self.zip.start_file(file.name.as_str(), options));
        if let Err(e) = started {
            return self.settle(file, Err(e));
        }
        let mut write_error = None;
        let copied = copy(self.job, file, &mut reader, buffer, |chunk| {
            self.zip.write_all(chunk).map_err(|e| {
                write_error = Some(e.to_string());
                e.to_string()
            })
        });
        if let Some(e) = write_error {
            return Err(e);
        }
        if let Err(failure) = copied {
            self.zip.abort_file().map_err(|e| message(&e))?;
            if let Failure::Source(e) = failure {
                self.job.error(&file.path, e);
            }
            return Ok(());
        }
        self.added += 1;
        Ok(())
    }
}

fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0)
        .open(verbatim(path))
}

fn prepare(job: &Job, file: &Source, buffer: &mut [u8]) -> Result<PreparedZipFile, Failure> {
    let zip_error = |e: ZipError| Failure::Source(message(&e));
    let mut builder = file
        .options()
        .and_then(|o| ZipFileBuilder::new(&file.name, o))
        .map_err(zip_error)?;
    let mut reader = match open(&file.path) {
        Ok(reader) => reader,
        Err(e) => {
            job.advance(file.size, &file.name);
            return Err(Failure::Source(e.to_string()));
        }
    };
    let mut read = 0;
    copy(job, file, &mut reader, buffer, |chunk| {
        // Memory must stay bounded even if somebody writes to the file faster than we read it.
        read += chunk.len() as u64;
        if read > file.size + MAX_GROWTH {
            return Err("The file keeps growing".into());
        }
        builder.write_all(chunk).map_err(|e| e.to_string())
    })?;
    builder.finish().map_err(zip_error)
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
