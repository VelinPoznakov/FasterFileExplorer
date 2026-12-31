//! .7z files. Their items are not packed one by one but in blocks, often a single one for everything, and a block can only
//! be read from its beginning.
use super::index::{Item, SEPARATORS, normalize};
use crc32fast::Hasher;
use fx_core::entry::{
    ATTR_ARCHIVE, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_READONLY, ATTR_REPARSE_POINT, ATTR_SYSTEM,
};
use sevenz_rust2::{Archive, ArchiveEntry, BlockDecoder, EncoderMethod, Error, NtTime, Password};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(super) const SIGNATURE: [u8; 6] = *b"7z\xBC\xAF\x27\x1C";

/// For the directory of an archive: enough for more than a million items. A few KB can claim to be gigabytes.
const MAX_DIRECTORY: u64 = 512 << 20;
/// For unpacking one block. This is about the size of the dictionary, which the archive chooses.
const MAX_MEMORY: u64 = (2 << 30) + (64 << 20);
/// For all blocks that are unpacked at the same time, unless a single one needs more.
const SHARED_MEMORY: u64 = 1 << 30;

pub(super) const DAMAGED: &str = "The archive is damaged";
pub(super) const TOO_MUCH_MEMORY: &str = "Unpacking the archive would need too much memory";

pub(super) struct Blocks {
    archive: Archive,
    /// By item. They are checked here and not by the library, for which one wrong item is the end of its block. An archive
    /// need not have them for all items. Such items are extracted as well; then only their size is checked.
    checksums: Vec<Option<u32>>,
}

/// The directory of an archive.
pub(super) fn read(file: File) -> io::Result<(Blocks, Vec<Item>)> {
    let mut source = Source::new(file, &|| true);
    let mut archive = guarded(|| {
        Archive::read_with_memory_limit(&mut source, &Password::empty(), kilobytes(MAX_DIRECTORY))
    })
    .map_err(|e| match e {
        Error::Io(e, _) if e.raw_os_error().is_some() => e,
        e if needs_password(&e) => io::Error::other("The archive is password-protected"),
        e => io::Error::other(message(&e)),
    })?;
    let items = (0..archive.files.len())
        .map(|i| {
            let encrypted = archive.is_file_encrypted(i);
            item(&mut archive.files[i], encrypted)
        })
        .collect();
    let checksums = archive
        .files
        .iter_mut()
        .map(|f| std::mem::take(&mut f.has_crc).then_some(f.crc as u32))
        .collect();
    Ok((Blocks { archive, checksums }, items))
}

fn item(file: &mut ArchiveEntry, encrypted: bool) -> Item {
    /// The upper half of the attributes holds the rights as on Unix.
    const UNIX: u32 = 0x8000;
    const TYPE: u32 = 0o170_000;
    const SYMLINK: u32 = 0o120_000;
    /// The most that Windows stores for a link. Files with other reparse points are packed with their content.
    const MAX_LINK: u64 = 16 * 1024;

    let name = std::mem::take(&mut file.name);
    let stored = match file.has_windows_attributes {
        true => file.windows_attributes,
        false => 0,
    };
    let mode = (stored & UNIX != 0).then_some(stored >> 16);
    let is_dir = file.is_directory;
    let is_symlink = match mode {
        Some(mode) => mode & TYPE == SYMLINK,
        None => stored & ATTR_REPARSE_POINT != 0 && file.has_stream && file.size <= MAX_LINK,
    };
    let mut attrs = stored & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM | ATTR_ARCHIVE);
    if is_dir {
        attrs |= ATTR_DIRECTORY;
    }
    if is_symlink {
        attrs |= ATTR_REPARSE_POINT;
    }
    // Folders are separated by slashes. Some programs for Windows write backslashes nevertheless.
    let separators = match mode {
        Some(_) => SEPARATORS,
        None => &['/', '\\'],
    };
    let ticks = |known: bool, time: NtTime| {
        let ticks = u64::from(time);
        if known && ticks <= i64::MAX as u64 {
            ticks
        } else {
            0
        }
    };
    Item {
        path: normalize(&name, separators),
        name,
        is_dir,
        is_symlink,
        is_deletion: file.is_anti_item,
        encrypted,
        size: file.size,
        modified: ticks(file.has_last_modified_date, file.last_modified_date),
        created: ticks(file.has_creation_date, file.creation_date),
        attrs,
        mode: mode.map(|m| m & 0o777),
    }
}

impl Blocks {
    /// The block with the content of this item. Items without content are in none.
    pub fn block_of(&self, item: usize) -> Option<usize> {
        self.archive.stream_map.file_block_index[item]
    }

    /// The first item in the block. The others follow.
    pub fn first_item(&self, block: usize) -> usize {
        self.archive.stream_map.block_first_file_index[block]
    }

    /// How many of these blocks may be unpacked at the same time.
    pub fn at_once(&self, blocks: impl Iterator<Item = usize>) -> usize {
        let most = blocks.map(|b| self.memory(b)).max().unwrap_or(0);
        (SHARED_MEMORY / most.max(1)).clamp(1, 1024) as usize
    }

    /// What unpacking the block needs, more or less: its dictionaries, but never more than there is to unpack.
    fn memory(&self, block: usize) -> u64 {
        let block = &self.archive.blocks[block];
        let size = block.get_unpack_size();
        let dictionary = |coder: &sevenz_rust2::Coder| {
            let properties = coder.properties();
            let number = || {
                let bytes = properties.get(1..5).and_then(|b| b.try_into().ok());
                bytes.map_or(0, |b| u64::from(u32::from_le_bytes(b)))
            };
            match coder.encoder_method_id() {
                EncoderMethod::ID_LZMA => number().min(size),
                EncoderMethod::ID_LZMA2 => {
                    let bits = u64::from(properties.first().copied().unwrap_or(0).min(40));
                    ((2 | bits & 1) << (bits / 2 + 11)).min(size)
                }
                // Reserved at once.
                EncoderMethod::ID_PPMD => number(),
                _ => 0,
            }
        };
        block.coders.iter().map(dictionary).sum()
    }

    /// Unpack a block and show each item in it to `visit`, until that returns false. Of what `visit` has not read, the rest
    /// is skipped.
    ///
    /// An error with its text means that the items which have not been shown cannot be read.
    pub fn unpack(
        &self,
        block: usize,
        source: &mut Source,
        visit: &mut dyn FnMut(usize, &mut Content) -> bool,
    ) -> Result<(), String> {
        if self.memory(block) > MAX_MEMORY {
            return Err(TOO_MUCH_MEMORY.into());
        }
        let password = Password::empty();
        let mut item = self.first_item(block);
        let decoder = BlockDecoder::new_with_memory_limit(
            1,
            kilobytes(MAX_MEMORY),
            block,
            &self.archive,
            &password,
            source,
        );
        let mut each = |_: &ArchiveEntry, content: &mut dyn Read| {
            let mut content = Content {
                inner: content,
                checksum: self.checksums[item].map(|expected| (Hasher::new(), expected)),
                broken: false,
            };
            let go_on = visit(item, &mut content);
            item += 1;
            Ok(go_on && !content.broken)
        };
        guarded(|| decoder.for_each_entries(&mut each))
            .map(drop)
            .map_err(|e| message(&e))
    }
}

/// The content of one item. At its end the checksum is verified.
pub(super) struct Content<'a> {
    inner: &'a mut dyn Read,
    checksum: Option<(Hasher, u32)>,
    /// Nothing behind this place of the block can be read.
    pub broken: bool,
}

impl Read for Content<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = self.inner.read(buf);
        #[cfg(test)]
        if !matches!(result, Ok(1..)) && matches!(self.checksum, Some((_, tests::PANIC))) {
            panic!("asked for by a test");
        }
        let len = match result {
            Ok(len) => len,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
            Err(e) => {
                self.broken = true;
                return Err(match e.raw_os_error() {
                    Some(_) => e,
                    None => io::Error::other(content_message(e)),
                });
            }
        };
        if let Some((hasher, _)) = &mut self.checksum {
            hasher.update(&buf[..len]);
        }
        if len == 0
            && !buf.is_empty()
            && let Some((hasher, expected)) = self.checksum.take()
            && hasher.finalize() != expected
        {
            return Err(io::Error::other(WRONG_CHECKSUM));
        }
        Ok(len)
    }
}

const WRONG_CHECKSUM: &str = "The item is damaged: its checksum is wrong";

/// The library checks a lot, but it was not made by us, and what it reads may come from anyone.
fn guarded<T>(work: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|_| Err(Error::Other(DAMAGED.into())))
}

fn kilobytes(bytes: u64) -> usize {
    (bytes / 1024) as usize
}

fn needs_password(e: &Error) -> bool {
    match e {
        Error::PasswordRequired | Error::MaybeBadPassword(_) => true,
        Error::UnsupportedCompressionMethod(name) => *name == EncoderMethod::AES256_SHA256.name(),
        _ => false,
    }
}

/// Error text for users.
fn message(e: &Error) -> String {
    match e {
        Error::Io(e, _) if e.raw_os_error().is_some() => e.to_string(),
        Error::Io(e, _) => match e.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
            Some(e) => message(e),
            None if e.kind() == io::ErrorKind::OutOfMemory => TOO_MUCH_MEMORY.into(),
            None => DAMAGED.into(),
        },
        Error::MaxMemLimited { .. } => TOO_MUCH_MEMORY.into(),
        Error::UnsupportedCompressionMethod(_) | Error::Unsupported(_) => {
            "The compression method is not supported".into()
        }
        e if needs_password(e) => "The item is password-protected".into(),
        _ => DAMAGED.into(),
    }
}

fn content_message(e: io::Error) -> String {
    let inner = e.get_ref().and_then(|e| e.downcast_ref::<Error>());
    match (inner, e.kind()) {
        (Some(Error::ChecksumVerificationFailed), _) => WRONG_CHECKSUM.into(),
        (Some(e), _) => message(e),
        (None, io::ErrorKind::OutOfMemory) => TOO_MUCH_MEMORY.into(),
        _ => "The item is damaged".into(),
    }
}

/// The archive file. Blocks for programs consist of four streams that are read in turns, a few bytes at a time; so there is
/// a buffer for each of them.
pub(super) struct Source<'a> {
    file: File,
    at: u64,
    /// Most recently used first.
    buffers: Vec<Buffer>,
    /// Asked before the disk is read.
    go_on: &'a dyn Fn() -> bool,
    /// Why the disk could not be read. What the library makes of it can look like damage.
    pub error: Option<String>,
}

#[derive(Default)]
struct Buffer {
    start: u64,
    data: Vec<u8>,
}

impl<'a> Source<'a> {
    const BUFFERS: usize = 4;
    const LEN: u64 = 128 * 1024;

    pub fn new(file: File, go_on: &'a dyn Fn() -> bool) -> Self {
        Self {
            file,
            at: 0,
            buffers: Vec::new(),
            go_on,
            error: None,
        }
    }

    fn load(&mut self, buffer: &mut Buffer) -> io::Result<()> {
        buffer.data.clear();
        buffer.start = self.at;
        self.file.seek(SeekFrom::Start(self.at))?;
        let mut part = self.file.by_ref().take(Self::LEN);
        part.read_to_end(&mut buffer.data)?;
        Ok(())
    }
}

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let at = self.at;
        let holds = |b: &Buffer| {
            at.checked_sub(b.start)
                .is_some_and(|o| o < b.data.len() as u64)
        };
        match self.buffers.iter().position(holds) {
            Some(found) => self.buffers[..=found].rotate_right(1),
            None => {
                if !(self.go_on)() {
                    return Err(io::Error::other("Cancelled"));
                }
                let mut buffer = match self.buffers.len() {
                    Self::BUFFERS => self.buffers.pop().unwrap_or_default(),
                    _ => Buffer::default(),
                };
                if let Err(e) = self.load(&mut buffer) {
                    self.error = Some(e.to_string());
                    return Err(e);
                }
                self.buffers.insert(0, buffer);
            }
        }
        let buffer = &self.buffers[0];
        let rest = &buffer.data[(at - buffer.start) as usize..];
        let len = rest.len().min(buf.len());
        buf[..len].copy_from_slice(&rest[..len]);
        self.at += len as u64;
        Ok(len)
    }
}

impl Seek for Source<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.file.metadata()?.len().checked_add_signed(by),
        };
        // The system does not know larger places.
        let to = to.filter(|at| i64::try_from(*at).is_ok());
        self.at = to.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Write;

    /// With this checksum, reading an item to its end panics.
    pub const PANIC: u32 = 0x5041_4E49;

    #[test]
    fn source_reads_like_a_file() {
        let content: Vec<u8> = (0..700_000u32)
            .map(|i| (i.wrapping_mul(i) >> 7) as u8)
            .collect();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&content).unwrap();
        let mut source = Source::new(file, &|| true);
        // Five streams in turns: one more than there are buffers.
        let mut places = [0usize, 99_999, 300_000, 500_000, 699_000];
        for round in 0..3000 {
            for place in &mut places {
                source.seek(SeekFrom::Start(*place as u64)).unwrap();
                let mut piece = vec![0; 1 + round % 97];
                let len = source.read(&mut piece).unwrap();
                assert_eq!(piece[..len], content[*place..*place + len]);
                assert!(len > 0 || *place == content.len());
                *place += len;
            }
        }
        assert_eq!(source.seek(SeekFrom::End(-1)).unwrap(), 699_999);
        assert_eq!(source.seek(SeekFrom::Current(-9)).unwrap(), 699_990);
        assert_eq!(source.read(&mut [0; 100]).unwrap(), 10);
        assert_eq!(source.read(&mut [0; 100]).unwrap(), 0);
        assert!(source.seek(SeekFrom::Start(u64::MAX)).is_err());
        assert!(source.seek(SeekFrom::Current(i64::MIN)).is_err());
    }
}
