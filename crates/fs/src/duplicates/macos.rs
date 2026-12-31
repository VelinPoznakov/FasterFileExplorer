use super::{Facts, Stamp};
use crate::read::SF_DATALESS;
use fx_core::entry::ATTR_RECALL_ON_DATA_ACCESS;
use std::fs::File;
use std::io;
use std::os::macos::fs::MetadataExt;
use std::os::unix::fs::FileExt;

pub(super) fn facts(file: &File) -> io::Result<Facts> {
    let info = file.metadata()?;
    let ticks = |seconds: i64, nanoseconds: i64| {
        seconds
            .checked_add(11_644_473_600)
            .and_then(|s| s.checked_mul(10_000_000)?.checked_add(nanoseconds / 100))
            .and_then(|t| u64::try_from(t).ok())
            .unwrap_or(0)
    };
    Ok(Facts {
        stamp: Stamp {
            size: info.st_size(),
            modified: ticks(info.st_mtime(), info.st_mtime_nsec()),
            changed: ticks(info.st_ctime(), info.st_ctime_nsec()),
            volume: info.st_dev(),
            id: info.st_ino().into(),
        },
        links: u32::try_from(info.st_nlink()).unwrap_or(u32::MAX),
        attrs: if info.st_flags() & SF_DATALESS != 0 {
            ATTR_RECALL_ON_DATA_ACCESS
        } else {
            0
        },
    })
}

pub(super) fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(buffer, offset)
}
