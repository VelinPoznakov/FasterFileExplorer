//! The two files for each drive. The large one holds the listings of all folders. It is written once and never changed.
//! The small one says which of them are no longer good, and is replaced from time to time. Both may be damaged like any other
//! file: whatever does not add up counts as not there, and the folder is read from the drive.
//!
//! ```text
//! header | listings, in any order | one row for each, sorted by the number of the folder
//! ```
use crate::list::RawEntry;
use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use parking_lot::Mutex;
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY,
    UnmapViewOfFile,
};

/// To be changed together with the format.
const MAGIC: u64 = u64::from_le_bytes(*b"FFEindx1");
const HEADER: usize = 80;
const ROW: usize = 24;

/// What the listings are true for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Origin {
    /// Serial number of the drive.
    pub volume: u64,
    /// Number of the folder at the top.
    pub root: u64,
    /// Which list of changes the positions belong to.
    pub journal: u64,
    /// When this file was begun. FILETIME. Tells files for the same drive apart.
    pub written: u64,
    /// When every folder was last read. FILETIME.
    pub begun: u64,
    /// Administrators see more folders.
    pub elevated: bool,
}

/// What has happened since the folders were read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Marks {
    /// `Origin::written` of the file that this belongs to.
    pub of: u64,
    /// The first change that is not in here.
    pub next: i64,
    /// Folders whose listings are no longer good.
    pub changed: Vec<u64>,
    /// Files being written, and their folders.
    pub open: Vec<(u64, u64)>,
}

impl Marks {
    pub fn to_bytes(&self) -> Vec<u8> {
        let numbers = [
            MAGIC,
            self.of,
            self.next as u64,
            self.changed.len() as u64,
            self.open.len() as u64,
        ];
        let open = self.open.iter().flat_map(|(file, folder)| [file, folder]);
        let all = numbers.iter().chain(&self.changed).chain(open);
        let mut bytes: Vec<u8> = all.flat_map(|n| n.to_le_bytes()).collect();
        bytes.extend(hash(&bytes).to_le_bytes());
        bytes
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (content, sum) = bytes.split_last_chunk::<4>()?;
        if hash(content).to_le_bytes() != *sum {
            return None;
        }
        let mut numbers = Bytes(content);
        if numbers.u64()? != MAGIC {
            return None;
        }
        let (of, next) = (numbers.u64()?, numbers.u64()? as i64);
        let (changed, open) = (numbers.u64()?, numbers.u64()?);
        Some(Self {
            of,
            next,
            changed: (0..changed).map(|_| numbers.u64()).collect::<Option<_>>()?,
            open: (0..open)
                .map(|_| Some((numbers.u64()?, numbers.u64()?)))
                .collect::<Option<_>>()?,
        })
    }
}

struct Row {
    folder: u64,
    at: u64,
    len: u32,
    hash: u32,
}

fn hash(bytes: &[u8]) -> u32 {
    const FACTOR: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut sum = (bytes.len() as u64).wrapping_mul(FACTOR);
    let (chunks, rest) = bytes.as_chunks::<8>();
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    for chunk in chunks.iter().chain([&last]) {
        sum = (sum ^ u64::from_le_bytes(*chunk))
            .wrapping_mul(FACTOR)
            .rotate_left(29);
    }
    (sum ^ (sum >> 32)) as u32
}

// ---------------------------------------------------------------------------------------------------------------------
// One listing

fn put(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn number(&mut self) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
}

pub(super) fn encode(out: &mut Vec<u8>, item: &RawEntry) {
    let narrow = item.name.iter().all(|&c| c < 0x80);
    put(out, (item.name.len() as u64) << 1 | u64::from(!narrow));
    if narrow {
        out.extend(item.name.iter().map(|&c| c as u8));
    } else {
        out.extend(item.name.iter().flat_map(|c| c.to_le_bytes()));
    }
    put(out, item.attrs.into());
    if item.attrs & ATTR_REPARSE_POINT != 0 {
        put(out, item.reparse_tag.into());
    }
    if item.is_dir() {
        out.extend(item.id.to_le_bytes());
    } else {
        put(out, item.size);
    }
    out.extend(item.modified.to_le_bytes());
    // Mostly close to each other.
    let later = item.created.wrapping_sub(item.modified) as i64;
    put(out, (later << 1 ^ later >> 63) as u64);
}

struct Item {
    name_end: usize,
    attrs: u32,
    size: u64,
    modified: u64,
    created: u64,
    reparse_tag: u32,
    id: u64,
}

/// A listing that was read from the file. Reused for the next one.
#[derive(Default)]
pub(crate) struct Listing {
    names: Vec<u16>,
    items: Vec<Item>,
}

impl Listing {
    /// False if there is something wrong with `bytes`; then it is empty.
    pub(super) fn decode(&mut self, bytes: &[u8]) -> bool {
        self.names.clear();
        self.items.clear();
        let mut bytes = Bytes(bytes);
        while !bytes.0.is_empty() {
            let Some(item) = self.item(&mut bytes) else {
                self.items.clear();
                return false;
            };
            self.items.push(item);
        }
        true
    }

    fn item(&mut self, bytes: &mut Bytes) -> Option<Item> {
        let head = bytes.number()?;
        let len = usize::try_from(head >> 1).ok()?;
        if head & 1 == 0 {
            let name = bytes.take(len)?;
            self.names.extend(name.iter().map(|&b| u16::from(b)));
        } else {
            let name = bytes.take(len.checked_mul(2)?)?;
            let units = name.as_chunks::<2>().0.iter();
            self.names.extend(units.map(|&c| u16::from_le_bytes(c)));
        }
        let attrs = bytes.number()? as u32;
        let reparse_tag = if attrs & ATTR_REPARSE_POINT != 0 {
            bytes.number()? as u32
        } else {
            0
        };
        let (id, size) = if attrs & ATTR_DIRECTORY != 0 {
            (bytes.u64()?, 0)
        } else {
            (0, bytes.number()?)
        };
        let modified = bytes.u64()?;
        let later = bytes.number()?;
        let later = (later >> 1) ^ (later & 1).wrapping_neg();
        Some(Item {
            name_end: self.names.len(),
            attrs,
            size,
            modified,
            created: modified.wrapping_add(later),
            reparse_tag,
            id,
        })
    }

    pub(super) fn items(&self) -> Items<'_> {
        Items {
            names: &self.names,
            items: self.items.iter(),
            name_start: 0,
        }
    }
}

pub(crate) struct Items<'a> {
    names: &'a [u16],
    items: std::slice::Iter<'a, Item>,
    name_start: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = RawEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        let item = self.items.next()?;
        let start = std::mem::replace(&mut self.name_start, item.name_end);
        Some(RawEntry {
            name: self.names.get(start..item.name_end)?,
            attrs: item.attrs,
            size: item.size,
            modified: item.modified,
            created: item.created,
            reparse_tag: item.reparse_tag,
            id: item.id,
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Writing

/// Listings of one thread that are not in the file yet.
#[derive(Default)]
pub(super) struct Page {
    bytes: Vec<u8>,
    rows: Vec<Row>,
}

impl Page {
    pub fn is_full(&self) -> bool {
        self.bytes.len() >= 1 << 20
    }

    /// `write` appends the listing. False if that would become too long, or if it says so itself.
    pub fn add(&mut self, folder: u64, write: impl FnOnce(&mut Vec<u8>) -> bool) -> bool {
        let start = self.bytes.len();
        let complete = write(&mut self.bytes);
        let listing = &self.bytes[start..];
        match u32::try_from(listing.len()) {
            Ok(len) if complete => {
                self.rows.push(Row {
                    folder,
                    at: start as u64,
                    len,
                    hash: hash(listing),
                });
                true
            }
            _ => {
                self.bytes.truncate(start);
                false
            }
        }
    }
}

struct Out {
    file: File,
    end: u64,
    rows: Vec<Row>,
}

pub(super) struct Writer(Mutex<Out>);

impl Writer {
    pub fn new(mut file: File) -> io::Result<Self> {
        // Not a valid header, in case we do not get to the end.
        file.write_all(&[0; HEADER])?;
        Ok(Self(Mutex::new(Out {
            file,
            end: HEADER as u64,
            rows: Vec::new(),
        })))
    }

    pub fn write(&self, page: &mut Page) -> io::Result<()> {
        let mut out = self.0.lock();
        out.file.write_all(&page.bytes)?;
        let base = out.end;
        out.end += page.bytes.len() as u64;
        out.rows.extend(page.rows.drain(..).map(|row| Row {
            at: base + row.at,
            ..row
        }));
        page.bytes.clear();
        Ok(())
    }

    /// Everything is on the disk when this returns.
    pub fn finish(self, origin: Origin) -> io::Result<()> {
        let Out {
            mut file,
            end,
            mut rows,
        } = self.0.into_inner();
        rows.sort_unstable_by_key(|row| row.folder);
        let mut tail = Vec::with_capacity(rows.len() * ROW);
        for row in &rows {
            tail.extend(row.folder.to_le_bytes());
            tail.extend(row.at.to_le_bytes());
            tail.extend(row.len.to_le_bytes());
            tail.extend(row.hash.to_le_bytes());
        }
        file.write_all(&tail)?;
        file.sync_data()?;
        let mut header = Vec::with_capacity(HEADER);
        for value in [
            MAGIC,
            origin.volume,
            origin.root,
            origin.journal,
            origin.written,
            origin.begun,
            origin.elevated.into(),
            end,
            rows.len() as u64,
        ] {
            header.extend(value.to_le_bytes());
        }
        header.extend(hash(&tail).to_le_bytes());
        header.extend(hash(&header).to_le_bytes());
        debug_assert_eq!(header.len(), HEADER);
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.sync_all()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Reading

/// A file in memory, as long as it is needed. Pages are read when they are touched and can be dropped at any time, so this
/// costs hardly any memory of our own.
struct Mapped {
    start: *const u8,
    len: usize,
}

// SAFETY: read-only memory that lives as long as the value.
unsafe impl Send for Mapped {}
// SAFETY: as above.
unsafe impl Sync for Mapped {}

impl Mapped {
    fn new(file: &File) -> io::Result<Self> {
        let len = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
        // SAFETY: the file is open; a successful view covers all of it and stays valid after the handles are closed.
        unsafe {
            let mapping = CreateFileMappingW(
                HANDLE(file.as_raw_handle()),
                None,
                PAGE_READONLY,
                0,
                0,
                None,
            )?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let failed = io::Error::last_os_error();
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return Err(failed);
            }
            Ok(Self {
                start: view.Value.cast::<u8>(),
                len,
            })
        }
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the view has this length. Nobody writes to it: index files are complete before they get their name, and
        // Windows does not let anybody shorten a mapped file.
        unsafe { std::slice::from_raw_parts(self.start, self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: our own view, no longer used by anybody.
        let _ = unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.start.cast_mut().cast(),
            })
        };
    }
}

pub(super) struct Index {
    file: Mapped,
    pub origin: Origin,
    rows: std::ops::Range<usize>,
}

impl Index {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = Mapped::new(&File::open(path)?)?;
        Self::check(file).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    fn check(file: Mapped) -> Option<Self> {
        let bytes = file.bytes();
        let header = bytes.get(..HEADER)?;
        if hash(&header[..HEADER - 4]).to_le_bytes() != header[HEADER - 4..] {
            return None;
        }
        let mut fields = Bytes(header);
        let mut field = || fields.u64();
        if field()? != MAGIC {
            return None;
        }
        let origin = Origin {
            volume: field()?,
            root: field()?,
            journal: field()?,
            written: field()?,
            begun: field()?,
            elevated: field()? != 0,
        };
        let start = usize::try_from(field()?).ok()?;
        let len = usize::try_from(field()?).ok()?.checked_mul(ROW)?;
        let rows = start..start.checked_add(len)?;
        if hash(bytes.get(rows.clone())?).to_le_bytes() != header[HEADER - 8..HEADER - 4] {
            return None;
        }
        Some(Self { origin, rows, file })
    }

    pub fn folders(&self) -> usize {
        self.rows.len() / ROW
    }

    /// What `encode` has written for the items of this folder.
    pub fn listing(&self, folder: u64) -> Option<&[u8]> {
        let bytes = self.file.bytes();
        let rows = bytes[self.rows.clone()].as_chunks::<ROW>().0;
        let row = rows
            .binary_search_by_key(&folder, |row| Bytes(row).u64().unwrap_or_default())
            .ok()?;
        let mut row = Bytes(&rows[row][8..]);
        let at = usize::try_from(row.u64()?).ok()?;
        let len = u32::from_le_bytes(row.take(4)?.try_into().ok()?) as usize;
        let listing = bytes.get(at..at.checked_add(len)?)?;
        (hash(listing).to_le_bytes() == *row.0).then_some(listing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: Origin = Origin {
        volume: 1,
        root: 2,
        journal: 3,
        written: 4,
        begun: 5,
        elevated: false,
    };

    fn sample(names: &[Vec<u16>]) -> Vec<RawEntry<'_>> {
        let file = |i: usize| RawEntry {
            name: &names[i],
            attrs: 0x20,
            size: u64::MAX >> i,
            modified: 1 << (40 + i),
            created: 7,
            reparse_tag: 0,
            id: 0,
        };
        let mut all = vec![file(0), file(1), file(2)];
        all[1].created = u64::MAX;
        all[2] = RawEntry {
            attrs: ATTR_DIRECTORY | ATTR_REPARSE_POINT,
            size: 0,
            reparse_tag: 0xA000_0003,
            id: u64::MAX - 1,
            ..all[2]
        };
        all
    }

    fn names() -> Vec<Vec<u16>> {
        let mut odd: Vec<u16> = "Отчет ß".encode_utf16().collect();
        odd.push(0xD800);
        vec![
            "a.txt".encode_utf16().collect(),
            odd,
            vec![u16::from(b'x'); 255],
        ]
    }

    fn write(path: &Path, folders: &[u64], items: &[RawEntry]) {
        let writer = Writer::new(File::create(path).unwrap()).unwrap();
        for &folder in folders {
            let mut page = Page::default();
            assert!(!page.add(99, |out| {
                out.push(1);
                false
            }));
            assert!(page.add(folder, |out| {
                items.iter().for_each(|i| encode(out, i));
                true
            }));
            writer.write(&mut page).unwrap();
        }
        writer.finish(ORIGIN).unwrap();
    }

    #[test]
    fn everything_comes_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        let names = names();
        let items = sample(&names);
        write(&path, &[70, 5, u64::MAX, 6], &items);
        let index = Index::open(&path).unwrap();
        assert_eq!((index.origin, index.folders()), (ORIGIN, 4));
        let mut listing = Listing::default();
        for folder in [5, 6, 70, u64::MAX] {
            assert!(listing.decode(index.listing(folder).unwrap()));
            assert_eq!(listing.items().collect::<Vec<_>>(), items);
        }
        assert!(index.listing(99).is_none());
        assert!(index.listing(0).is_none());
    }

    /// Whatever has happened to the file: either a folder is as it was, or it is not in there.
    #[test]
    fn damage_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x");
        let names = names();
        let items = sample(&names);
        write(&path, &[5, 6], &items);
        let good = std::fs::read(&path).unwrap();
        let mut listing = Listing::default();
        let mut check = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            let Ok(index) = Index::open(&path) else {
                return 0;
            };
            assert_eq!(index.origin, ORIGIN);
            let intact = [5, 6].into_iter().filter_map(|f| index.listing(f));
            intact
                .inspect(|bytes| {
                    assert!(listing.decode(bytes));
                    assert_eq!(listing.items().collect::<Vec<_>>(), items);
                })
                .count()
        };
        assert_eq!(check(&good), 2);
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x10;
            assert!(check(&bad) < 2, "byte {at}");
        }
        for len in (0..good.len()).step_by(7) {
            assert_eq!(check(&good[..len]), 0, "cut off at {len}");
        }
    }

    #[test]
    fn marks_come_back_or_not_at_all() {
        let marks = Marks {
            of: 1,
            next: -2,
            changed: vec![3, u64::MAX],
            open: vec![(4, 5)],
        };
        let good = marks.to_bytes();
        assert_eq!(Marks::from_bytes(&good), Some(marks));
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert_eq!(Marks::from_bytes(&bad), None);
            assert_eq!(Marks::from_bytes(&good[..at]), None);
        }
    }

    #[test]
    fn nonsense_does_not_decode() {
        let mut listing = Listing::default();
        assert!(listing.decode(&[]));
        assert_eq!(listing.items().count(), 0);
        for bytes in [&[2][..], &[0xFF; 12], &[1, 1, 1], &[0xFE, 0xFF, 0xFF, 0x7F]] {
            assert!(!listing.decode(bytes));
            assert_eq!(listing.items().count(), 0);
        }
    }
}
