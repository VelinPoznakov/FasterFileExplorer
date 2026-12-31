//! The list of changes that NTFS keeps for each drive (USN journal). Without administrator rights it can be read without
//! the names, which is enough: every record says in which folder something has changed.
use crate::win::{self, Handle};
use fx_core::entry::ATTR_DIRECTORY;
use std::io;
use std::path::Path;
use windows::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1,
    USN_JOURNAL_DATA_V0, USN_REASON_CLOSE,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub item: u64,
    pub folder: u64,
    pub is_folder: bool,
    /// Nobody has the item open for writing any more. Until then more can happen to it without another record.
    pub closed: bool,
}

pub(crate) struct Journal {
    handle: Handle,
    pub id: u64,
    /// The oldest change that is still there.
    pub first: i64,
    /// Where the next one will be.
    pub next: i64,
}

const BUFFER_WORDS: usize = 256 * 1024 / 8;

impl Journal {
    /// Of the drive with this folder. Do not keep it for long: an open folder keeps others from renaming those above it.
    pub fn open(folder: &Path) -> io::Result<Self> {
        let handle = win::open_existing(folder, 0, FILE_FLAG_BACKUP_SEMANTICS)?;
        let mut data = USN_JOURNAL_DATA_V0::default();
        let mut len = 0;
        // SAFETY: the output buffer is a structure of the size passed.
        unsafe {
            DeviceIoControl(
                handle.raw(),
                FSCTL_QUERY_USN_JOURNAL,
                None,
                0,
                Some((&raw mut data).cast()),
                size_of_val(&data) as u32,
                Some(&mut len),
                None,
            )
        }?;
        if (len as usize) < size_of_val(&data) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            handle,
            id: data.UsnJournalID,
            first: data.FirstUsn,
            next: data.NextUsn,
        })
    }

    /// Whether everything that has happened since is still in this list.
    pub fn reaches(&self, id: u64, since: i64) -> bool {
        self.id == id && (self.first..=self.next).contains(&since)
    }

    /// All changes from `from` on, at least those made before `open`. Returns where to go on next time.
    pub fn read(&self, from: i64, each: &mut dyn FnMut(Change)) -> io::Result<i64> {
        let mut at = from;
        let mut buffer = vec![0u64; BUFFER_WORDS];
        while at < self.next {
            let request = READ_USN_JOURNAL_DATA_V1 {
                StartUsn: at,
                ReasonMask: u32::MAX,
                UsnJournalID: self.id,
                MinMajorVersion: 2,
                MaxMajorVersion: 2,
                ..Default::default()
            };
            let mut len = 0;
            // SAFETY: both buffers are alive and have the sizes passed.
            unsafe {
                DeviceIoControl(
                    self.handle.raw(),
                    FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                    Some((&raw const request).cast()),
                    size_of_val(&request) as u32,
                    Some(buffer.as_mut_ptr().cast()),
                    (BUFFER_WORDS * 8) as u32,
                    Some(&mut len),
                    None,
                )
            }?;
            let words = &buffer[..(len as usize).div_ceil(8).min(BUFFER_WORDS)];
            let next = parse(words, each).ok_or(io::ErrorKind::InvalidData)?;
            // Something is still missing.
            if next <= at {
                return Err(io::ErrorKind::InvalidData.into());
            }
            at = next;
        }
        Ok(at)
    }
}

/// The position after the last record, then the records (USN_RECORD_V2). `None` if one of them is not what it should be:
/// a change must never be passed over.
fn parse(words: &[u64], each: &mut dyn FnMut(Change)) -> Option<i64> {
    let (&next, mut rest) = words.split_first()?;
    while let Some(&head) = rest.first() {
        let len = head as u32 as usize;
        let major = (head >> 32) as u16;
        if major != 2 || len < 60 || !len.is_multiple_of(8) || len / 8 > rest.len() {
            return None;
        }
        let reason = rest[5] as u32;
        each(Change {
            item: rest[1],
            folder: rest[2],
            is_folder: (rest[6] >> 32) as u32 & ATTR_DIRECTORY != 0,
            closed: reason & USN_REASON_CLOSE != 0,
        });
        rest = &rest[len / 8..];
    }
    Some(next as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::fs;

    #[test]
    fn changes_name_the_folder_they_are_in() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(a.join("old"), "x").unwrap();
        let id = |p: &Path| {
            let handle = win::open_existing(p, 0, FILE_FLAG_BACKUP_SEMANTICS).unwrap();
            super::super::identity(&handle).unwrap().id
        };
        let mut at = Journal::open(t.path()).unwrap().next;
        let mut changed = || {
            let mut found = HashSet::new();
            let journal = Journal::open(t.path()).unwrap();
            at = journal
                .read(at, &mut |c| {
                    found.insert(c.folder);
                })
                .unwrap();
            (found.contains(&id(&a)), found.contains(&id(&b)))
        };
        assert_eq!(changed(), (false, false));
        fs::write(a.join("new"), "x").unwrap();
        assert_eq!(changed(), (true, false));
        fs::rename(a.join("new"), b.join("new")).unwrap();
        assert_eq!(changed(), (true, true));
        fs::remove_file(b.join("new")).unwrap();
        assert_eq!(changed(), (false, true));
        fs::write(a.join("old"), "longer").unwrap();
        assert_eq!(changed(), (true, false));
    }

    #[test]
    fn a_file_counts_as_open_until_it_is_closed() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let at = Journal::open(t.path()).unwrap().next;
        let path = t.path().join("log");
        let mut file = fs::File::create(&path).unwrap();
        file.write_all(b"x").unwrap();
        let id = super::super::identity(
            &win::open_existing(&path, 0, FILE_FLAG_BACKUP_SEMANTICS).unwrap(),
        )
        .unwrap()
        .id;
        let last = || {
            let mut last = None;
            let mut see = |c: Change| {
                if c.item == id {
                    last = Some(c.closed);
                }
            };
            Journal::open(t.path()).unwrap().read(at, &mut see).unwrap();
            last
        };
        assert_eq!(last(), Some(false));
        drop(file);
        assert_eq!(last(), Some(true));
    }

    #[test]
    fn a_strange_record_is_an_error() {
        let record = |len: u64, major: u64| [77, len | major << 32, 1, 2, 3, 4, 5, 6, 7];
        let mut seen = 0;
        assert_eq!(parse(&record(64, 2), &mut |_| seen += 1), Some(77));
        assert_eq!(seen, 1);
        for (len, major) in [(64, 3), (72, 2), (63, 2), (8, 2), (0, 2)] {
            assert_eq!(parse(&record(len, major), &mut |_| {}), None);
        }
        assert_eq!(parse(&[5], &mut |_| {}), Some(5));
        assert_eq!(parse(&[], &mut |_| {}), None);
    }
}
