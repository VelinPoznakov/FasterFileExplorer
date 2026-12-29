use crate::win::{self, Handle, is_win32};
use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use fx_core::{CancelToken, Entry};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_CALL_NOT_IMPLEMENTED, ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_LEVEL, ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES,
    ERROR_NOT_SUPPORTED, FILETIME, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO,
    FIND_FIRST_EX_FLAGS, FIND_FIRST_EX_LARGE_FETCH, FileAttributeTagInfo, FileBasicInfo,
    FileFullDirectoryInfo, FileStandardInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetFileInformationByHandleEx, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

/// Entries in the first batch: about a screenful, so the UI can paint right away.
const FIRST_BATCH: usize = 256;
const MAX_BATCH: usize = 4096;
/// Later batches are sent at least this often while entries keep coming.
const BATCH_INTERVAL: Duration = Duration::from_millis(16);

/// Enumerate a folder with large-buffer directory queries (one syscall per few hundred entries, no per-file stat).
/// First batch is delivered as early as possible (<= 256 entries), later ones may be larger. Skips `.`/`..`.
/// Works with long paths (> 260), UNC paths, drive roots, folder symlinks/junctions and names that are invalid UTF-16.
/// Returns Ok early when cancelled.
pub fn list_dir(
    path: &Path,
    cancel: &CancelToken,
    on_batch: &mut dyn FnMut(Vec<Entry>),
) -> io::Result<()> {
    let mut pending: Vec<Entry> = Vec::with_capacity(FIRST_BATCH);
    let mut limit = FIRST_BATCH;
    let mut last_sent = Instant::now();
    let mut send = |pending: &mut Vec<Entry>, limit: &mut usize, last_sent: &mut Instant| {
        *limit = MAX_BATCH;
        on_batch(std::mem::replace(pending, Vec::with_capacity(1024)));
        *last_sent = Instant::now();
    };
    let result = enumerate(
        path,
        &mut DirBuffer::new(),
        &|| cancel.is_cancelled(),
        &mut |chunk| {
            let bulk = matches!(chunk, Chunk::Records(_));
            for raw in chunk {
                pending.push(raw.to_entry());
                if pending.len() >= limit {
                    send(&mut pending, &mut limit, &mut last_sent);
                }
            }
            if !pending.is_empty()
                && (bulk && limit == FIRST_BATCH || last_sent.elapsed() >= BATCH_INTERVAL)
            {
                send(&mut pending, &mut limit, &mut last_sent);
            }
        },
    );
    if !pending.is_empty() && !cancel.is_cancelled() {
        on_batch(pending);
    }
    result
}

/// Convenience: whole listing at once.
pub fn read_all(path: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    list_dir(path, &CancelToken::new(), &mut |b| out.extend(b))?;
    Ok(out)
}

/// Metadata of one item itself (links are not followed), with the exact on-disk name casing.
/// Drive and share roots have no name of their own: their `name` is the path as given.
pub fn stat(path: &Path) -> io::Result<Entry> {
    let Some(name) = path.file_name() else {
        return stat_root(path);
    };
    // These act as wildcards in a find pattern and can never be part of a real name.
    if name
        .as_encoded_bytes()
        .iter()
        .any(|b| b"*?<>\"".contains(b))
    {
        return Err(io::Error::from_raw_os_error(ERROR_INVALID_NAME.0 as i32));
    }
    let mut pattern: Vec<u16> = verbatim(path).as_os_str().encode_wide().collect();
    while pattern.last() == Some(&BACKSLASH) {
        pattern.pop();
    }
    let (find, data) = match FindHandle::first(pattern, FIND_FIRST_EX_FLAGS(0)) {
        Ok(found) => found,
        // The folder may not be listed, but the item itself may be readable. After any other error (above all "not
        // found") the item must not be looked up a second time: it could have appeared meanwhile.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let found = stat_root(path).map_err(|_| e)?;
            let mut entry =
                Entry::new(name, found.attrs, found.size, found.modified, found.created);
            entry.reparse_tag = found.reparse_tag;
            if !entry.is_dir() && !entry.is_cloud_only() {
                refresh_from_handle(path, &mut entry);
            }
            return Ok(entry);
        }
        Err(e) => return Err(e),
    };
    drop(find);
    let mut entry = RawEntry::from_find_data(&data).to_entry();
    if !entry.is_dir() && !entry.is_cloud_only() {
        refresh_from_handle(path, &mut entry);
    }
    Ok(entry)
}

/// NTFS updates the directory's copy of size and times lazily while a file is open for writing; the file itself knows
/// better. Best effort: locked files keep the values from the directory.
fn refresh_from_handle(path: &Path, entry: &mut Entry) {
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let Ok(handle) = win::open_existing(path, FILE_READ_ATTRIBUTES.0, flags) else {
        return;
    };
    let mut basic = FILE_BASIC_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    if query(&handle, FileBasicInfo, &mut basic).is_ok()
        && query(&handle, FileStandardInfo, &mut standard).is_ok()
    {
        entry.size = ticks(standard.EndOfFile);
        entry.modified = ticks(basic.LastWriteTime);
        entry.created = ticks(basic.CreationTime);
    }
}

fn stat_root(path: &Path) -> io::Result<Entry> {
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let handle = win::open_existing(path, FILE_READ_ATTRIBUTES.0, flags)?;
    let mut basic = FILE_BASIC_INFO::default();
    query(&handle, FileBasicInfo, &mut basic)?;
    let mut entry = Entry::new(
        path.as_os_str(),
        basic.FileAttributes,
        0,
        ticks(basic.LastWriteTime),
        ticks(basic.CreationTime),
    );
    if entry.attrs & ATTR_REPARSE_POINT != 0 {
        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        query(&handle, FileAttributeTagInfo, &mut tag)?;
        entry.reparse_tag = tag.ReparseTag;
    }
    Ok(entry)
}

/// Fixed-size information classes only.
fn query<T: Copy>(
    handle: &Handle,
    class: windows::Win32::Storage::FileSystem::FILE_INFO_BY_HANDLE_CLASS,
    out: &mut T,
) -> io::Result<()> {
    // SAFETY: `out` is writable for exactly the size passed; callers pair the class with its plain-old-data struct.
    unsafe {
        GetFileInformationByHandleEx(
            handle.raw(),
            class,
            (out as *mut T).cast(),
            size_of::<T>() as u32,
        )
    }?;
    Ok(())
}

const BACKSLASH: u16 = b'\\' as u16;
const VERBATIM: [u16; 4] = [BACKSLASH, BACKSLASH, b'?' as u16, BACKSLASH];

/// `\\?\` form for Win32 calls, so long paths work without a manifest or registry setting.
/// `/`, repeated separators, `.` and `..` are resolved, because Windows does not do that for verbatim paths. Relative
/// paths are resolved against the current directory, a bare `C:` means the root of the drive. Verbatim and device
/// (`\\.\`) paths are returned unchanged.
pub fn verbatim(path: &Path) -> PathBuf {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    match verbatim_absolute(&units) {
        Some(v) => PathBuf::from(OsString::from_wide(&v)),
        None => match std::path::absolute(path) {
            Ok(abs) => {
                let units: Vec<u16> = abs.as_os_str().encode_wide().collect();
                verbatim_absolute(&units).map_or(abs, |v| PathBuf::from(OsString::from_wide(&v)))
            }
            Err(_) => path.to_path_buf(),
        },
    }
}

/// `None` when the path is not absolute.
fn verbatim_absolute(units: &[u16]) -> Option<Vec<u16>> {
    if units.starts_with(&VERBATIM)
        || units.starts_with(&[BACKSLASH, b'?' as u16, b'?' as u16, BACKSLASH])
    {
        return Some(units.to_vec());
    }
    let sep = |c: u16| c == BACKSLASH || c == b'/' as u16;
    let (mut out, fixed, rest) = match units {
        [a, b, dot, c, ..]
            if sep(*a) && sep(*b) && sep(*c) && (*dot == b'.' as u16 || *dot == b'?' as u16) =>
        {
            return Some(
                units
                    .iter()
                    .map(|&c| if sep(c) { BACKSLASH } else { c })
                    .collect(),
            );
        }
        [a, b, c, rest @ ..] if sep(*a) && sep(*b) && !sep(*c) => {
            let mut out = VERBATIM.to_vec();
            out.extend("UNC".encode_utf16());
            // `..` must not climb above \\server\share.
            (out, 2, &units[units.len() - rest.len() - 1..])
        }
        [letter, colon, rest @ ..]
            if *colon == b':' as u16
                && u8::try_from(*letter).is_ok_and(|l| l.is_ascii_alphabetic())
                && rest.first().is_none_or(|&c| sep(c)) =>
        {
            let mut out = VERBATIM.to_vec();
            out.extend([*letter, *colon]);
            (out, 0, rest)
        }
        _ => return None,
    };
    let mut parts: Vec<&[u16]> = Vec::new();
    for part in rest.split(|&c| sep(c)) {
        match part {
            [] => {}
            [d] if *d == b'.' as u16 => {}
            [d, e] if *d == b'.' as u16 && *e == b'.' as u16 => {
                if parts.len() > fixed {
                    parts.pop();
                }
            }
            _ => parts.push(part),
        }
    }
    for part in &parts {
        out.push(BACKSLASH);
        out.extend_from_slice(part);
    }
    if parts.is_empty() {
        out.push(BACKSLASH);
    }
    Some(out)
}

fn ticks(filetime: i64) -> u64 {
    u64::try_from(filetime).unwrap_or(0)
}

/// One directory record, borrowed from the query buffer: lets traversals skip the allocations of an `Entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawEntry<'a> {
    pub name: &'a [u16],
    pub attrs: u32,
    pub size: u64,
    pub modified: u64,
    pub created: u64,
    pub reparse_tag: u32,
}

impl<'a> RawEntry<'a> {
    fn from_find_data(data: &'a WIN32_FIND_DATAW) -> Self {
        let len = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let time = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        let is_dir = data.dwFileAttributes & ATTR_DIRECTORY != 0;
        Self {
            name: &data.cFileName[..len],
            attrs: data.dwFileAttributes,
            size: if is_dir {
                0
            } else {
                u64::from(data.nFileSizeHigh) << 32 | u64::from(data.nFileSizeLow)
            },
            modified: time(data.ftLastWriteTime),
            created: time(data.ftCreationTime),
            reparse_tag: if data.dwFileAttributes & ATTR_REPARSE_POINT != 0 {
                data.dwReserved0
            } else {
                0
            },
        }
    }

    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }

    /// Stands for another item (symlink, junction, container link): never entered by recursive traversals. Cloud
    /// placeholders are not links.
    pub fn is_link(&self) -> bool {
        const NAME_SURROGATE: u32 = 0x2000_0000;
        self.attrs & ATTR_REPARSE_POINT != 0 && self.reparse_tag & NAME_SURROGATE != 0
    }

    fn is_dot(&self) -> bool {
        const DOT: u16 = b'.' as u16;
        matches!(self.name, [DOT] | [DOT, DOT])
    }

    pub fn os_name(&self) -> OsString {
        OsString::from_wide(self.name)
    }

    pub fn to_entry(self) -> Entry {
        let mut entry = if self.name.iter().all(|&c| c < 0x80) {
            let ascii: Vec<u8> = self.name.iter().map(|&c| c as u8).collect();
            let name = String::from_utf8(ascii)
                .unwrap_or_default()
                .into_boxed_str();
            Entry {
                name,
                raw_name: None,
                parent: None,
                size: self.size,
                modified: self.modified,
                created: self.created,
                attrs: self.attrs,
                reparse_tag: 0,
                recycle: None,
            }
        } else {
            Entry::new(
                &self.os_name(),
                self.attrs,
                self.size,
                self.modified,
                self.created,
            )
        };
        entry.reparse_tag = self.reparse_tag;
        entry
    }
}

/// Must stay at 64 KB: some network redirectors reject larger directory queries.
const BUFFER_BYTES: usize = 64 * 1024;
/// The first query of a big folder takes several times longer with the full size (measured on NTFS: 14 ms instead of
/// 4 ms for 50 000 files), and there is a user waiting for the first screenful.
const FIRST_QUERY_BYTES: usize = 16 * 1024;

/// Reusable query buffer; `u64` elements give the 8-byte alignment the records need.
pub(crate) struct DirBuffer(Vec<u64>);

impl DirBuffer {
    pub fn new() -> Self {
        Self(vec![0; BUFFER_BYTES / 8])
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: a `u64` slice is always readable as initialised bytes.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast(), self.0.len() * 8) }
    }
}

/// Iterator over the FILE_FULL_DIR_INFO records of a query buffer. Stops at the end of the chain, or at the first record
/// that does not fit into the buffer.
#[derive(Clone)]
pub(crate) struct Records<'a> {
    rest: Option<&'a [u8]>,
}

impl<'a> Records<'a> {
    fn new(buffer: &'a [u8]) -> Self {
        Self { rest: Some(buffer) }
    }

    fn parse(record: &'a [u8]) -> Option<(RawEntry<'a>, usize)> {
        // Offsets of FILE_FULL_DIR_INFO.
        let u32_at = |at: usize| Some(u32::from_ne_bytes(record.get(at..at + 4)?.try_into().ok()?));
        let time_at = |at: usize| {
            Some(ticks(i64::from_ne_bytes(
                record.get(at..at + 8)?.try_into().ok()?,
            )))
        };
        let attrs = u32_at(56)?;
        let name = record.get(68..68usize.checked_add(u32_at(60)? as usize)?)?;
        // SAFETY: any bit pattern is a valid u16; `align_to` takes care of alignment.
        let (before, name, after) = unsafe { name.align_to::<u16>() };
        if !before.is_empty() || !after.is_empty() {
            return None;
        }
        let entry = RawEntry {
            name,
            attrs,
            size: if attrs & ATTR_DIRECTORY != 0 {
                0
            } else {
                time_at(40)?
            },
            modified: time_at(24)?,
            created: time_at(8)?,
            // For reparse points the EaSize field holds the reparse tag ([MS-FSCC] 2.4.14).
            reparse_tag: if attrs & ATTR_REPARSE_POINT != 0 {
                u32_at(64)?
            } else {
                0
            },
        };
        Some((entry, u32_at(0)? as usize))
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = RawEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let record = self.rest.take()?;
            let (entry, next) = Self::parse(record)?;
            if next != 0 {
                self.rest = record.get(next..);
            }
            if !entry.is_dot() {
                return Some(entry);
            }
        }
    }
}

/// The records delivered by one system call.
pub(crate) enum Chunk<'a> {
    Records(Records<'a>),
    One(Option<RawEntry<'a>>),
}

impl<'a> Iterator for Chunk<'a> {
    type Item = RawEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Records(r) => r.next(),
            Self::One(e) => e.take().filter(|e| !e.is_dot()),
        }
    }
}

/// Enumerate `path`, calling `on_chunk` after every system call. Returns Ok early once `stop` says so.
pub(crate) fn enumerate(
    path: &Path,
    buffer: &mut DirBuffer,
    stop: &dyn Fn() -> bool,
    on_chunk: &mut dyn FnMut(Chunk<'_>),
) -> io::Result<()> {
    if stop() {
        return Ok(());
    }
    let dir = win::open_existing(path, FILE_LIST_DIRECTORY.0, FILE_FLAG_BACKUP_SEMANTICS)?;
    let mut first = true;
    while !stop() {
        let size = if first {
            FIRST_QUERY_BYTES
        } else {
            BUFFER_BYTES
        };
        // SAFETY: the buffer is 8-byte aligned and at least of the size passed; the handle is open for listing.
        let result = unsafe {
            GetFileInformationByHandleEx(
                dir.raw(),
                FileFullDirectoryInfo,
                buffer.0.as_mut_ptr().cast(),
                size as u32,
            )
        };
        match result.map_err(io::Error::from) {
            Ok(()) => on_chunk(Chunk::Records(Records::new(buffer.bytes()))),
            Err(e) if is_win32(&e, &[ERROR_NO_MORE_FILES]) => return Ok(()),
            // An empty root folder has not even the `.` entry.
            Err(e) if first && is_win32(&e, &[ERROR_FILE_NOT_FOUND]) => return Ok(()),
            Err(e) if first => {
                ensure_dir(&dir)?;
                return if is_win32(&e, &UNSUPPORTED) {
                    enumerate_find(path, stop, on_chunk)
                } else {
                    Err(e)
                };
            }
            Err(e) => return Err(e),
        }
        first = false;
    }
    Ok(())
}

/// "The directory name is invalid" if the handle is surely something else than a folder.
pub(crate) fn ensure_dir(handle: &Handle) -> io::Result<()> {
    let mut basic = FILE_BASIC_INFO::default();
    if query(handle, FileBasicInfo, &mut basic).is_ok()
        && basic.FileAttributes & ATTR_DIRECTORY == 0
    {
        return Err(io::Error::from_raw_os_error(ERROR_DIRECTORY.0 as i32));
    }
    Ok(())
}

/// How file systems say that they do not know an information class.
const UNSUPPORTED: [windows::Win32::Foundation::WIN32_ERROR; 5] = [
    ERROR_INVALID_PARAMETER,
    ERROR_NOT_SUPPORTED,
    ERROR_INVALID_FUNCTION,
    ERROR_CALL_NOT_IMPLEMENTED,
    ERROR_INVALID_LEVEL,
];

/// Slower enumeration which every file system supports.
fn enumerate_find(
    path: &Path,
    stop: &dyn Fn() -> bool,
    on_chunk: &mut dyn FnMut(Chunk<'_>),
) -> io::Result<()> {
    enumerate_matching(path, "*", stop, on_chunk)
}

/// Names of the items that match a pattern with wildcards. Windows also compares it with the short (8.3) names.
pub(crate) fn find(folder: &Path, pattern: &str) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    enumerate_matching(folder, pattern, &|| false, &mut |chunk| {
        names.extend(chunk.map(|raw| raw.os_name()));
    })?;
    Ok(names)
}

fn enumerate_matching(
    folder: &Path,
    pattern: &str,
    stop: &dyn Fn() -> bool,
    on_chunk: &mut dyn FnMut(Chunk<'_>),
) -> io::Result<()> {
    let pattern = child(&verbatim(folder), OsStr::new(pattern));
    let pattern: Vec<u16> = pattern.as_os_str().encode_wide().collect();
    let (find, mut data) = match FindHandle::first(pattern, FIND_FIRST_EX_LARGE_FETCH) {
        Ok(found) => found,
        Err(e) if is_win32(&e, &[ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES]) => return Ok(()),
        Err(e) => return Err(e),
    };
    while !stop() {
        on_chunk(Chunk::One(Some(RawEntry::from_find_data(&data))));
        // SAFETY: the find handle is open and `data` is a valid out pointer.
        match unsafe { FindNextFileW(find.0, &mut data) }.map_err(io::Error::from) {
            Ok(()) => {}
            Err(e) if is_win32(&e, &[ERROR_NO_MORE_FILES]) => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

struct FindHandle(HANDLE);

impl FindHandle {
    fn first(
        pattern: Vec<u16>,
        flags: FIND_FIRST_EX_FLAGS,
    ) -> io::Result<(Self, WIN32_FIND_DATAW)> {
        let pattern = win::terminated(pattern)?;
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `pattern` is NUL-terminated, `data` is the structure that FindExInfoBasic fills.
        let raw = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                (&raw mut data).cast(),
                FindExSearchNameMatch,
                None,
                flags,
            )
        }?;
        Ok((Self(raw), data))
    }
}

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY: we own this find handle.
        let _ = unsafe { FindClose(self.0) };
    }
}

/// `dir` joined with an on-disk name, which may contain anything (`Path::join` would interpret it).
pub(crate) fn child(dir: &Path, name: &OsStr) -> PathBuf {
    let mut path = OsString::with_capacity(dir.as_os_str().len() + 1 + name.len());
    path.push(dir);
    if !matches!(
        dir.as_os_str().as_encoded_bytes().last(),
        None | Some(b'\\' | b'/')
    ) {
        path.push("\\");
    }
    path.push(name);
    PathBuf::from(path)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod race_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// The watcher asks for items at the very moment they come and go.
    #[test]
    fn stat_never_returns_a_path_as_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("blink.txt");
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let _ = std::fs::write(&file, b"x");
                    let _ = std::fs::remove_file(&file);
                }
            });
            let end = Instant::now() + Duration::from_millis(700);
            let mut wrong = None;
            while wrong.is_none() && Instant::now() < end {
                wrong = stat(&file).ok().filter(|e| &*e.name != "blink.txt");
            }
            stop.store(true, Ordering::Relaxed);
            assert!(wrong.is_none(), "{wrong:?}");
        });
    }
}
