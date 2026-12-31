//! The directory of an archive in a form that is quick to browse, with a small cache.
use super::sevenzip::{self, Blocks, TOO_MUCH_MEMORY};
use super::time;
use crate::list;
use crate::text::{self, CodePage};
use fx_core::Entry;
use fx_core::entry::{
    ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_REPARSE_POINT, ATTR_SYSTEM,
    REPARSE_TAG_SYMLINK,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;
use zip::read::ZipArchiveMetadata;
use zip::{System, ZipArchive};

/// Deeper paths do not occur in practice, but could be used to blow up the memory needed.
pub(super) const MAX_DEPTH: usize = 256;

/// Limits the memory for folders. A directory of a few KB can hold very many paths, each with hundreds of folders of its own;
/// memory that cannot be had would end the program. The limit is reached by about two million folders.
pub(super) struct Budget(u64);

impl Default for Budget {
    fn default() -> Self {
        Self(1 << 30)
    }
}

impl Budget {
    /// Before a folder is added. False = there are too many.
    pub fn take(&mut self, path_len: usize) -> bool {
        // The path is stored twice. The rest is about what the maps and the entry need.
        let cost = 2 * path_len as u64 + 300;
        self.0 = self.0.saturating_sub(cost);
        self.0 > 0
    }
}

pub(super) struct Item {
    /// Decoded name. Everything, including the security checks, goes by this and never by the stored bytes.
    pub name: String,
    /// `name` cleaned up: '/' separated, without empty and `.` components.
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    /// Only says that something is to be deleted when a backup is restored.
    pub is_deletion: bool,
    pub encrypted: bool,
    pub size: u64,
    pub modified: u64,
    /// 0 = unknown
    pub created: u64,
    pub attrs: u32,
    /// Rights as on Unix, if the archive has them. Never more than reading, writing and executing.
    pub mode: Option<u32>,
}

impl Item {
    /// Rights of the extracted item. The user must be able to work with it, whatever the archive says.
    pub fn file_mode(&self) -> u32 {
        self.mode.map_or(0o666, |m| m | 0o600)
    }

    pub fn dir_mode(&self) -> u32 {
        self.mode.map_or(NEW_DIR_MODE, |m| m | 0o700)
    }
}

/// Of folders about which the archive says nothing.
pub(super) const NEW_DIR_MODE: u32 = 0o777;

/// Where the content of the items is.
pub(super) enum Content {
    Zip(Arc<ZipArchiveMetadata>),
    SevenZip(Box<Blocks>),
}

pub(super) struct Index {
    pub content: Content,
    /// Same order and indices as in `content`.
    pub items: Vec<Item>,
    /// `None` = there are too many.
    folders: OnceLock<Option<HashMap<String, Vec<Entry>>>>,
}

/// Central directory record: header, and three parts of at most 64 KB.
const MAX_RECORD: u64 = 46 + 3 * 65_535;

#[derive(PartialEq)]
struct Key {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

const CACHED: usize = 4;
/// Most recently used first.
static CACHE: Mutex<Vec<(Key, Arc<Index>)>> = Mutex::new(Vec::new());

pub(super) fn open(zip: &Path) -> io::Result<Arc<Index>> {
    let path = list::verbatim(zip);
    let mut file = File::open(&path)?;
    let meta = file.metadata()?;
    let key = Key {
        path,
        len: meta.len(),
        modified: meta.modified()?,
    };
    {
        let mut cache = CACHE.lock();
        if let Some(at) = cache.iter().position(|(k, _)| *k == key) {
            cache[..=at].rotate_right(1);
            return Ok(cache[0].1.clone());
        }
    }
    // The content decides, not the name.
    let mut start = Vec::new();
    file.by_ref()
        .take(sevenzip::SIGNATURE.len() as u64)
        .read_to_end(&mut start)?;
    file.rewind()?;
    let index = if start == sevenzip::SIGNATURE {
        let (blocks, items) = sevenzip::read(file)?;
        Index::new(Content::SevenZip(Box::new(blocks)), items)
    } else {
        Index::read(file, key.len, text::oem())?
    };
    let index = Arc::new(index);
    let mut cache = CACHE.lock();
    cache.retain(|(k, _)| k.path != key.path);
    cache.insert(0, (key, index.clone()));
    cache.truncate(CACHED);
    Ok(index)
}

/// A name as stored, like Explorer reads it. Many tools write UTF-8 without setting the flag for it, and other text is
/// practically never valid UTF-8 by chance; so the bytes decide, not the flag. All else is in the code page of `page`.
/// The library has already replaced the name by the "Unicode Path" extra field if there is one with a matching checksum.
pub(super) fn decode_name(raw: &[u8], page: &CodePage) -> String {
    match std::str::from_utf8(raw) {
        Ok(name) => name.to_owned(),
        Err(_) => page.decode(raw),
    }
}

/// What separates folders in the paths of items. On Windows no name can contain a backslash; elsewhere it can.
#[cfg(windows)]
pub(super) const SEPARATORS: &[char] = &['/', '\\'];
#[cfg(target_os = "macos")]
pub(super) const SEPARATORS: &[char] = &['/'];

/// The same for a name as stored: some programs for Windows write backslashes, although they should not.
fn separators_of(system: System) -> &'static [char] {
    match system {
        System::Unix | System::OsDarwin => SEPARATORS,
        _ => &['/', '\\'],
    }
}

pub(super) fn normalize(name: &str, separators: &[char]) -> String {
    let mut path = String::with_capacity(name.len());
    for part in name
        .split(separators)
        .filter(|p| !p.is_empty() && *p != ".")
    {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(part);
    }
    path
}

impl Index {
    fn new(content: Content, items: Vec<Item>) -> Self {
        Self {
            content,
            items,
            folders: OnceLock::new(),
        }
    }

    /// Of a .zip file.
    pub fn read(file: File, len: u64, page: &CodePage) -> io::Result<Self> {
        let archive = ZipArchive::new(BufReader::with_capacity(256 * 1024, file))?;
        let metadata = archive.metadata();
        let start = archive.central_directory_start();
        // The library does not give access to the exact times without a visit to every single item.
        let mut last = start;
        for i in 0..metadata.len() {
            last = last.max(metadata.entry(i)?.central_header_start());
        }
        let end = len.min(last.saturating_add(MAX_RECORD));
        let mut directory = Vec::new();
        let mut file = archive.into_inner().into_inner();
        file.seek(SeekFrom::Start(start))?;
        file.take(end.saturating_sub(start))
            .read_to_end(&mut directory)?;

        let mut items = Vec::with_capacity(metadata.len());
        for i in 0..metadata.len() {
            let entry = metadata.entry(i)?;
            let name = decode_name(entry.name_raw(), page);
            let extra = extra_data(&directory, entry.central_header_start().checked_sub(start));
            let (modified, created) = time::from_extra(extra.unwrap_or_default());
            let separators = separators_of(entry.system());
            let is_dir = name.ends_with(separators);
            let is_symlink = entry.is_symlink();
            let mut attrs = entry.external_attributes()
                & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE);
            if is_dir {
                attrs |= ATTR_DIRECTORY;
            }
            if is_symlink {
                attrs |= ATTR_REPARSE_POINT;
            }
            items.push(Item {
                path: normalize(&name, separators),
                is_dir,
                is_symlink,
                is_deletion: false,
                encrypted: entry.encrypted(),
                size: if is_dir { 0 } else { entry.size() },
                modified: modified
                    .or_else(|| entry.last_modified().map(time::from_dos))
                    .unwrap_or(0),
                created: created.unwrap_or(0),
                attrs,
                mode: unix_mode(entry.system(), entry.external_attributes()),
                name,
            });
        }
        Ok(Self::new(Content::Zip(metadata), items))
    }

    pub fn folder(&self, inner: &str) -> io::Result<Vec<Entry>> {
        let folders = self.folders.get_or_init(|| self.build_folders());
        folders
            .as_ref()
            .ok_or_else(|| io::Error::other(TOO_MUCH_MEMORY))?
            .get(&normalize(inner, SEPARATORS))
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("There is no folder \"{inner}\" in the archive"),
                )
            })
    }

    fn build_folders(&self) -> Option<HashMap<String, Vec<Entry>>> {
        let mut tree = Tree::default();
        tree.folders.insert(String::new(), Vec::new());
        for item in &self.items {
            let mut depth = 0;
            let unsafe_path = item.path.split('/').any(|p| {
                depth += 1;
                p == ".."
            });
            if item.path.is_empty() || item.is_deletion || unsafe_path || depth > MAX_DEPTH {
                continue;
            }
            let (parent, leaf) = split(&item.path);
            let mut entry = Entry::new(
                OsStr::new(leaf),
                item.attrs,
                item.size,
                item.modified,
                item.created,
            );
            if item.is_symlink {
                entry.reparse_tag = REPARSE_TAG_SYMLINK;
            }
            if item.is_dir {
                tree.ensure(&item.path)?;
                if let Some(slot) = tree.slot(&item.path) {
                    *slot = entry;
                }
            } else {
                tree.ensure(parent)?;
                if let Some(siblings) = tree.folders.get_mut(parent) {
                    siblings.push(entry);
                }
            }
        }
        Some(tree.folders)
    }
}

#[derive(Default)]
struct Tree {
    folders: HashMap<String, Vec<Entry>>,
    /// Where the entry of a folder is within its parent.
    position: HashMap<String, usize>,
    budget: Budget,
}

impl Tree {
    /// Add the folder and its missing parents. The root must exist. `None` = there are too many folders.
    fn ensure(&mut self, path: &str) -> Option<()> {
        let mut missing = Vec::new();
        let mut at = path;
        while !self.folders.contains_key(at) {
            missing.push(at);
            at = split(at).0;
        }
        for folder in missing.into_iter().rev() {
            if !self.budget.take(folder.len()) {
                return None;
            }
            let (parent, leaf) = split(folder);
            if let Some(siblings) = self.folders.get_mut(parent) {
                self.position.insert(folder.to_owned(), siblings.len());
                siblings.push(Entry::new(OsStr::new(leaf), ATTR_DIRECTORY, 0, 0, 0));
            }
            self.folders.insert(folder.to_owned(), Vec::new());
        }
        Some(())
    }

    fn slot(&mut self, path: &str) -> Option<&mut Entry> {
        let at = *self.position.get(path)?;
        self.folders.get_mut(split(path).0)?.get_mut(at)
    }
}

fn unix_mode(system: System, attributes: u32) -> Option<u32> {
    let mode = attributes >> 16;
    (system != System::Dos && mode != 0).then_some(mode & 0o777)
}

/// Parent folder ("" = root) and leaf name.
pub(super) fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// The extra data of the central directory record at this offset.
fn extra_data(directory: &[u8], at: Option<u64>) -> Option<&[u8]> {
    const HEADER: usize = 46;
    let record = directory.get(usize::try_from(at?).ok()?..)?;
    let len = |at: usize| {
        Some(usize::from(u16::from_le_bytes([
            *record.get(at)?,
            *record.get(at + 1)?,
        ])))
    };
    let start = HEADER + len(28)?;
    record.get(start..start + len(30)?)
}
