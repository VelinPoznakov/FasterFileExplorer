//! The file for one folder. It is written once and never changed, only replaced as a whole. Like any other file it may be
//! damaged: then all of it counts as not there.
//!
//! ```text
//! header | blocks with a record for each file, in any order | one block with the numbers of all folders
//! ```
use super::grams::Wanted;
use super::system;
use crate::checksum::hash;
use parking_lot::Mutex;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// To be changed together with the format, with what counts as text, and with how it is folded.
const MAGIC: u64 = u64::from_le_bytes(*b"FFEtext2");
const FIELDS: usize = 11;
const HEADER: usize = FIELDS * 8 + 4;
/// Enough for one block. A record that is larger has a block of its own.
pub(super) const BLOCK: usize = 1 << 20;
pub(super) const RECORD: usize = 44;
/// In place of the length, for a file that is always read. Nothing follows.
const ALWAYS: u32 = u32::MAX;

/// Which state of a file this is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stamp {
    pub size: u64,
    pub modified: u64,
    /// When anything about it was last changed, including its dates. Programs do not set this one.
    pub changed: u64,
    /// Where the last change is in the list of changes, if there is one. Also moves when a program has changed the file by
    /// way of its memory, which none of the dates tell. Means something only together with `Header::journal`.
    pub position: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Header {
    pub volume: u64,
    /// Number of the folder at the top.
    pub root: u64,
    /// The list of changes, and the position up to which its changes are contained in this file.
    pub journal: u64,
    pub next: i64,
    /// When this file was begun. Tells files for the same folder apart.
    pub written: u64,
    /// When every file was last looked at itself, without relying on the list of changes.
    pub verified: u64,
    pub files: u64,
    /// Files that have to be tried again: they were open, or had just been changed.
    pub skipped: u64,
    /// The end of the records. Set by `Writer::finish`.
    pub end: u64,
}

/// Letters and code pages can change with the program and the system, and with them what a search finds.
fn reading() -> u64 {
    let (a, b, c) = char::UNICODE_VERSION;
    u64::from(a) << 48 | u64::from(b) << 40 | u64::from(c) << 32 | u64::from(system::code_page())
}

impl Header {
    fn to_bytes(self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER);
        let fields: [u64; FIELDS] = [
            MAGIC,
            reading(),
            self.volume,
            self.root,
            self.journal,
            self.next as u64,
            self.written,
            self.verified,
            self.files,
            self.skipped,
            self.end,
        ];
        for field in fields {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend(hash(&bytes).to_le_bytes());
        bytes
    }

    fn from_bytes(bytes: &[u8; HEADER]) -> Option<Self> {
        let (fields, sum) = bytes.split_at(FIELDS * 8);
        if hash(fields).to_le_bytes() != sum {
            return None;
        }
        let mut fields = fields.as_chunks::<8>().0.iter();
        let mut field = || fields.next().map(|f| u64::from_le_bytes(*f));
        if field()? != MAGIC || field()? != reading() {
            return None;
        }
        Some(Self {
            volume: field()?,
            root: field()?,
            journal: field()?,
            next: field()? as i64,
            written: field()?,
            verified: field()?,
            files: field()?,
            skipped: field()?,
            end: field()?,
        })
    }
}

/// Records on their way into a block.
#[derive(Default)]
pub(super) struct Page {
    bytes: Vec<u8>,
    files: u64,
}

impl Page {
    fn begin(&mut self, id: u64, stamp: Stamp) {
        let position = stamp.position as u64;
        for field in [id, stamp.size, stamp.modified, stamp.changed, position] {
            self.bytes.extend(field.to_le_bytes());
        }
        self.files += 1;
    }

    /// A file that every search has to read.
    pub fn add_unknown(&mut self, id: u64, stamp: Stamp) {
        self.begin(id, stamp);
        self.bytes.extend(ALWAYS.to_le_bytes());
    }

    /// `bits`: appends what is known about the text.
    pub fn add(&mut self, id: u64, stamp: Stamp, bits: impl FnOnce(&mut Vec<u8>)) {
        self.begin(id, stamp);
        let at = self.bytes.len();
        self.bytes.extend([0; 4]);
        bits(&mut self.bytes);
        let len = (self.bytes.len() - at - 4) as u32;
        self.bytes[at..at + 4].copy_from_slice(&len.to_le_bytes());
    }

    pub fn is_full(&self) -> bool {
        self.bytes.len() >= BLOCK
    }
}

pub(super) struct Record<'a> {
    pub id: u64,
    pub stamp: Stamp,
    /// `None`: every search has to read the file.
    pub bits: Option<&'a [u8]>,
}

/// Calls `each` for all of them. `None` if they are not what they should be.
fn parse(mut bytes: &[u8], each: &mut dyn FnMut(Record<'_>)) -> Option<()> {
    while !bytes.is_empty() {
        let (head, rest) = bytes.split_at_checked(RECORD)?;
        let field = |i: usize| Some(u64::from_le_bytes(head[i * 8..][..8].try_into().ok()?));
        let (bits, rest) = match u32::from_le_bytes(head[40..].try_into().ok()?) {
            ALWAYS => (None, rest),
            len => {
                let (bits, rest) = rest.split_at_checked(len as usize)?;
                (Some(bits), rest)
            }
        };
        each(Record {
            id: field(0)?,
            stamp: Stamp {
                size: field(1)?,
                modified: field(2)?,
                changed: field(3)?,
                position: field(4)? as i64,
            },
            bits,
        });
        bytes = rest;
    }
    Some(())
}

struct Out {
    file: File,
    end: u64,
    files: u64,
}

impl Out {
    fn block(&mut self, bytes: &[u8]) -> io::Result<()> {
        let len = u32::try_from(bytes.len()).map_err(io::Error::other)?;
        self.file.write_all(&len.to_le_bytes())?;
        self.file.write_all(&hash(bytes).to_le_bytes())?;
        self.file.write_all(bytes)?;
        self.end += 8 + u64::from(len);
        Ok(())
    }
}

pub(super) struct Writer(Mutex<Out>);

impl Writer {
    pub fn new(mut file: File) -> io::Result<Self> {
        // Not a valid header, in case we do not get to the end.
        file.write_all(&[0; HEADER])?;
        Ok(Self(Mutex::new(Out {
            file,
            end: HEADER as u64,
            files: 0,
        })))
    }

    pub fn write(&self, page: &mut Page) -> io::Result<()> {
        if !page.bytes.is_empty() {
            let mut out = self.0.lock();
            out.block(&page.bytes)?;
            out.files += page.files;
        }
        page.bytes.clear();
        page.files = 0;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().files == 0
    }

    /// Everything is on the disk when this returns.
    pub fn finish(self, header: Header, folders: &[u64]) -> io::Result<Header> {
        let mut out = self.0.into_inner();
        let header = Header {
            files: out.files,
            end: out.end,
            ..header
        };
        let folders: Vec<u8> = folders.iter().flat_map(|f| f.to_le_bytes()).collect();
        out.block(&folders)?;
        out.file.sync_data()?;
        out.file.seek(SeekFrom::Start(0))?;
        out.file.write_all(&header.to_bytes())?;
        out.file.sync_all()?;
        Ok(header)
    }
}

/// An open file. Stays as it is when another one takes its place.
pub(super) struct Index {
    file: File,
    pub header: Header,
    pub len: u64,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl Index {
    pub fn open(mut file: File) -> io::Result<Self> {
        let mut header = [0; HEADER];
        file.read_exact(&mut header)?;
        let header = Header::from_bytes(&header).ok_or_else(invalid)?;
        let len = file.metadata()?.len();
        if !(HEADER as u64..len).contains(&header.end) {
            return Err(invalid());
        }
        Ok(Self { file, header, len })
    }

    fn block(&mut self, at: &mut u64, bytes: &mut Vec<u8>) -> io::Result<()> {
        let mut head = [0; 8];
        self.file.read_exact(&mut head)?;
        let (len, sum) = head.split_at(4);
        let len = u64::from(u32::from_le_bytes(len.try_into().map_err(|_| invalid())?));
        *at += 8 + len;
        if *at > self.len {
            return Err(invalid());
        }
        bytes.resize(len as usize, 0);
        self.file.read_exact(bytes)?;
        if hash(bytes).to_le_bytes() != sum {
            return Err(invalid());
        }
        Ok(())
    }

    /// Reads the whole file and shows every record to `each`. If this returns an error, nothing that was shown counts.
    /// Returns the numbers of the folders.
    pub fn read(
        &mut self,
        stop: &dyn Fn() -> bool,
        each: &mut dyn FnMut(Record<'_>),
    ) -> io::Result<Vec<u64>> {
        self.file.seek(SeekFrom::Start(HEADER as u64))?;
        let (mut at, mut files, mut bytes) = (HEADER as u64, 0, Vec::new());
        while at < self.header.end {
            if stop() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.block(&mut at, &mut bytes)?;
            let mut each = |record: Record<'_>| {
                files += 1;
                each(record);
            };
            parse(&bytes, &mut each).ok_or_else(invalid)?;
        }
        if at != self.header.end || files != self.header.files {
            return Err(invalid());
        }
        self.block(&mut at, &mut bytes)?;
        let (folders, rest) = bytes.as_chunks::<8>();
        if at != self.len || !rest.is_empty() {
            return Err(invalid());
        }
        Ok(folders.iter().map(|f| u64::from_le_bytes(*f)).collect())
    }

    /// Hands `each` the files whose text cannot have what is wanted.
    pub fn without(
        &mut self,
        wanted: &Wanted,
        stop: &dyn Fn() -> bool,
        each: &mut dyn FnMut(u64, Stamp),
    ) -> io::Result<()> {
        self.read(stop, &mut |record| {
            if record.bits.is_some_and(|b| !wanted.may_be_in(b)) {
                each(record.id, record.stamp);
            }
        })
        .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(path: &Path) -> Header {
        let writer = Writer::new(File::create(path).unwrap()).unwrap();
        for part in 0..3 {
            let mut page = Page::default();
            for i in 0..5u64 {
                let stamp = Stamp {
                    size: i,
                    modified: part,
                    changed: 7,
                    position: -9,
                };
                page.add(part * 10 + i, stamp, |out| {
                    out.extend(vec![0xA5; i as usize * 8])
                });
            }
            page.add_unknown(part * 10 + 9, Stamp::default());
            writer.write(&mut page).unwrap();
        }
        let header = Header {
            volume: 1,
            root: 2,
            journal: 3,
            next: -4,
            written: 5,
            verified: 6,
            skipped: 8,
            ..Header::default()
        };
        writer.finish(header, &[11, 12]).unwrap()
    }

    type Contents = (Header, Vec<(u64, Stamp, Option<usize>)>, Vec<u64>);

    fn read(path: &Path) -> io::Result<Contents> {
        let mut index = Index::open(File::open(path)?)?;
        let mut records = Vec::new();
        let folders = index.read(&|| false, &mut |r| {
            records.push((r.id, r.stamp, r.bits.map(<[u8]>::len)));
        })?;
        Ok((index.header, records, folders))
    }

    #[test]
    fn comes_back_as_it_was() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("f");
        let written = write(&path);
        let (header, records, folders) = read(&path).unwrap();
        assert_eq!((header, header.files, header.next), (written, 18, -4));
        assert_eq!(folders, [11, 12]);
        let stamp = Stamp {
            size: 4,
            modified: 2,
            changed: 7,
            position: -9,
        };
        assert_eq!(
            records[16..],
            [(24, stamp, Some(32)), (29, Stamp::default(), None)]
        );
        let mut index = Index::open(File::open(&path).unwrap()).unwrap();
        assert!(index.read(&|| true, &mut |_| ()).is_err(), "stopped");
    }

    #[test]
    fn damage_is_noticed() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("f");
        write(&path);
        let good = std::fs::read(&path).unwrap();
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x10;
            std::fs::write(&path, &bad).unwrap();
            assert!(read(&path).is_err(), "byte {at}");
        }
        for len in 0..good.len() {
            std::fs::write(&path, &good[..len]).unwrap();
            assert!(read(&path).is_err(), "{len} bytes");
        }
        std::fs::write(&path, [&good[..], b"x"].concat()).unwrap();
        assert!(read(&path).is_err());
        std::fs::write(&path, &good).unwrap();
        assert!(read(&path).is_ok());
    }
}
