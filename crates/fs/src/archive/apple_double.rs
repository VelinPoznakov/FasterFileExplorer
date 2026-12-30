//! What a file on macOS has besides its content: extended attributes, such as the tags of the Finder, and the resource
//! fork, in which old fonts keep everything. In an archive this is a second item in the format "AppleDouble" (RFC 1740,
//! extended by Apple): `__MACOSX/folder/._name` or `folder/._name`. The programs of the system write and understand both.
use std::ffi::{CStr, CString, c_char, c_int};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;

/// Bigger ones are not taken into memory.
pub(super) const MAX: u64 = 32 * 1024 * 1024;

const FINDER_INFO: &CStr = c"com.apple.FinderInfo";
const RESOURCE_FORK: &CStr = c"com.apple.ResourceFork";
pub(super) const QUARANTINE: &CStr = c"com.apple.quarantine";

/// Not part of the document: what this computer has noted about the item, and what could open doors. Above all an
/// archive must not decide itself whether it is trusted, or who has access.
fn is_private(name: &[u8]) -> bool {
    const NAMES: &[&[u8]] = &[
        b"com.apple.quarantine",
        b"com.apple.provenance",
        b"com.apple.macl",
        b"com.apple.acl.text",
        b"com.apple.decmpfs",
        b"com.apple.rootless",
        b"com.apple.lastuseddate#PS",
        b"com.apple.metadata:kMDItemWhereFroms",
        b"com.apple.metadata:kMDItemDownloadedDate",
    ];
    NAMES.contains(&name) || name.starts_with(b"com.apple.system.")
}

/// Value of an extended attribute, `None` if there is none.
pub(super) fn get(file: &File, name: &CStr) -> io::Result<Option<Vec<u8>>> {
    loop {
        // SAFETY: open file and NUL-terminated name. Without a buffer only the size is returned.
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        let Ok(size) = usize::try_from(size) else {
            let e = io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ENOATTR | libc::ENOTSUP) => Ok(None),
                _ => Err(e),
            };
        };
        if size as u64 > MAX {
            return Err(too_large());
        }
        let mut value = vec![0u8; size];
        // SAFETY: as above, with a buffer of that size.
        let read = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                size,
                0,
                0,
            )
        };
        match usize::try_from(read) {
            Ok(read) => {
                value.truncate(read);
                return Ok(Some(value));
            }
            Err(_) => {
                let e = io::Error::last_os_error();
                // It has grown in between.
                if e.raw_os_error() != Some(libc::ERANGE) {
                    return Err(e);
                }
            }
        }
    }
}

pub(super) fn set(file: &File, name: &CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: open file, NUL-terminated name, and a buffer with its size.
    let result: c_int = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn too_large() -> io::Error {
    io::Error::other("The additional attributes of the item are too large")
}

fn names(file: &File) -> io::Result<Vec<CString>> {
    let list = |buffer: *mut c_char, size: usize| {
        // SAFETY: open file, and either no buffer or one of that size.
        let length = unsafe { libc::flistxattr(file.as_raw_fd(), buffer, size, 0) };
        usize::try_from(length).map_err(|_| io::Error::last_os_error())
    };
    let none = |e: &io::Error| {
        // The last two are what the system says on disks as described at `is_storage`: about the files there, and about
        // others if theirs is not what it should be.
        matches!(
            e.raw_os_error(),
            Some(libc::ENOTSUP | libc::EPERM | libc::ENOATTR)
        )
    };
    let size = match list(std::ptr::null_mut(), 0) {
        Err(e) if none(&e) => 0,
        size => size?,
    };
    if size == 0 {
        return Ok(Vec::new());
    }
    // With room for some that are added right now.
    let mut buffer = vec![0u8; size + 1024];
    let length = list(buffer.as_mut_ptr().cast(), buffer.len())?;
    buffer.truncate(length);
    Ok(buffer
        .split_inclusive(|b| *b == 0)
        .filter_map(|name| Some(CStr::from_bytes_with_nul(name).ok()?.to_owned()))
        .collect())
}

/// Whether the system keeps the attributes of another file in this one, whose name begins with `._`. It does so on disks
/// that have no room for attributes, such as most USB sticks, and does not let such a file have any itself.
pub(super) fn is_storage(file: &File) -> bool {
    // SAFETY: open file; without a buffer only the size is returned.
    let listed = unsafe { libc::flistxattr(file.as_raw_fd(), std::ptr::null_mut(), 0, 0) };
    if listed != -1 || io::Error::last_os_error().raw_os_error() != Some(libc::EPERM) {
        return false;
    }
    let mut data = Vec::new();
    // It can still be something else that only has such a name.
    file.take(MAX).read_to_end(&mut data).is_ok() && Attributes::parse(&data).is_some()
}

const MAGIC: u32 = 0x0005_1607;
const VERSION: u32 = 0x0002_0000;
const ID_FORK: u32 = 2;
const ID_FINDER: u32 = 9;
/// Header with two entries.
const FINDER_AT: usize = 26 + 2 * 12;
const FINDER_LEN: usize = 32;
/// "ATTR", behind the Finder's part and two bytes that align it.
const ATTR_AT: usize = FINDER_AT + FINDER_LEN + 2;
const ATTR_MAGIC: u32 = 0x4154_5452;
const ATTR_HEADER: usize = 36;
/// Of an attribute, without its name.
const ENTRY: usize = 11;

#[derive(Debug, Default, PartialEq)]
struct Attributes {
    finder: Option<[u8; FINDER_LEN]>,
    fork: Vec<u8>,
    named: Vec<(CString, Vec<u8>)>,
}

/// All that is worth keeping, if anything.
pub(super) fn read(file: &File) -> io::Result<Option<Vec<u8>>> {
    let mut found = Attributes::default();
    let mut size = 0;
    for name in names(file)? {
        if is_private(name.to_bytes()) {
            continue;
        }
        // Gone in between.
        let Some(value) = get(file, &name)? else {
            continue;
        };
        size += value.len() as u64;
        if size > MAX / 2 {
            return Err(too_large());
        }
        if *name == *FINDER_INFO {
            let value = value.try_into().ok();
            found.finder = value.filter(|v| *v != [0; FINDER_LEN]);
        } else if *name == *RESOURCE_FORK {
            found.fork = value;
        } else {
            found.named.push((name, value));
        }
    }
    Ok((found != Attributes::default()).then(|| found.pack()))
}

impl Attributes {
    fn pack(&self) -> Vec<u8> {
        let entry_len =
            |name: &CString| (ENTRY + name.as_bytes_with_nul().len()).next_multiple_of(4);
        let entries: usize = self.named.iter().map(|(name, _)| entry_len(name)).sum();
        let data: usize = self.named.iter().map(|(_, value)| value.len()).sum();
        let data_at = ATTR_AT + ATTR_HEADER + entries;
        let end = data_at + data;

        let mut out = Vec::with_capacity(end + self.fork.len());
        // All sizes are far below 4 GB.
        let number = |out: &mut Vec<u8>, n: usize| out.extend((n as u32).to_be_bytes());
        out.extend(MAGIC.to_be_bytes());
        out.extend(VERSION.to_be_bytes());
        out.extend(b"Mac OS X        ");
        out.extend(2u16.to_be_bytes());
        for (id, at, len) in [
            (ID_FINDER, FINDER_AT, end - FINDER_AT),
            (ID_FORK, end, self.fork.len()),
        ] {
            number(&mut out, id as usize);
            number(&mut out, at);
            number(&mut out, len);
        }
        out.extend(self.finder.unwrap_or_default());
        out.extend([0; 2]);
        out.extend(ATTR_MAGIC.to_be_bytes());
        number(&mut out, 0);
        number(&mut out, end);
        number(&mut out, data_at);
        number(&mut out, data);
        out.extend([0; 12]);
        out.extend(0u16.to_be_bytes());
        out.extend((self.named.len() as u16).to_be_bytes());
        let mut at = data_at;
        for (name, value) in &self.named {
            let start = out.len();
            number(&mut out, at);
            number(&mut out, value.len());
            out.extend(0u16.to_be_bytes());
            let name_bytes = name.as_bytes_with_nul();
            out.push(name_bytes.len() as u8);
            out.extend(name_bytes);
            out.resize(start + entry_len(name), 0);
            at += value.len();
        }
        for (_, value) in &self.named {
            out.extend(value);
        }
        out.extend(&self.fork);
        out
    }

    /// `None` if this is something else, or damaged.
    fn parse(data: &[u8]) -> Option<Self> {
        const MOST_ENTRIES: u16 = 16;
        let part = |at: usize, len: usize| data.get(at..at.checked_add(len)?);
        let short = |at| Some(u16::from_be_bytes(part(at, 2)?.try_into().ok()?));
        let long = |at| Some(u32::from_be_bytes(part(at, 4)?.try_into().ok()?));
        let size = |at| Some(long(at)? as usize);
        if long(0)? != MAGIC || long(4)? != VERSION || short(24)? > MOST_ENTRIES {
            return None;
        }
        let mut found = Self::default();
        for i in 0..usize::from(short(24)?) {
            let entry = 26 + i * 12;
            let (at, len) = (size(entry + 4)?, size(entry + 8)?);
            let content = part(at, len)?;
            match long(entry)? {
                ID_FORK => found.fork = content.to_vec(),
                ID_FINDER => {
                    let finder = content.get(..FINDER_LEN)?.try_into().ok()?;
                    found.finder = Some(finder).filter(|f| *f != [0; FINDER_LEN]);
                    let attr = at.checked_add(FINDER_LEN + 2)?;
                    if len < FINDER_LEN + 2 + ATTR_HEADER || long(attr)? != ATTR_MAGIC {
                        continue;
                    }
                    let mut entry = attr + ATTR_HEADER;
                    let mut total = 0;
                    for _ in 0..short(attr + 34)? {
                        let value = part(size(entry)?, size(entry + 4)?)?;
                        // Several may refer to the same bytes, which must not become more than the item itself has.
                        total += value.len();
                        let name_len = usize::from(*data.get(entry + 10)?);
                        let name = part(entry + ENTRY, name_len)?;
                        let name = CStr::from_bytes_with_nul(name).ok()?;
                        if name.is_empty() || total > data.len() {
                            return None;
                        }
                        found.named.push((name.to_owned(), value.to_vec()));
                        entry += (ENTRY + name_len).next_multiple_of(4);
                    }
                }
                // Dates and the like, which the archive has as well.
                _ => {}
            }
        }
        Some(found)
    }
}

/// Give a new file or folder the attributes in `data`. Fails if not all of them can be kept that way.
pub(super) fn apply(data: &[u8], file: &File) -> io::Result<()> {
    let found = Attributes::parse(data).ok_or(io::ErrorKind::InvalidData)?;
    if let Some(finder) = &found.finder {
        set(file, FINDER_INFO, finder)?;
    }
    if !found.fork.is_empty() {
        set(file, RESOURCE_FORK, &found.fork)?;
    }
    for (name, value) in &found.named {
        let special = [FINDER_INFO, RESOURCE_FORK].contains(&&**name);
        if special || is_private(name.to_bytes()) {
            continue;
        }
        match set(file, name, value) {
            // Some of the system's own are for the system alone.
            Err(e)
                if e.raw_os_error() == Some(libc::EPERM)
                    && name.to_bytes().starts_with(b"com.apple.") => {}
            result => result?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Attributes {
        let mut finder = [0; FINDER_LEN];
        finder[..8].copy_from_slice(b"TEXTttxt");
        Attributes {
            finder: Some(finder),
            fork: (0..5000u32).map(|i| i as u8).collect(),
            named: vec![
                (c"user.one".into(), b"1".to_vec()),
                (c"empty".into(), Vec::new()),
                (CString::new("с кирилица").unwrap(), vec![7; 3000]),
            ],
        }
    }

    #[test]
    fn packed_and_parsed() {
        let only_finder = Attributes {
            finder: sample().finder,
            ..Default::default()
        };
        for attributes in [sample(), only_finder, Attributes::default()] {
            assert_eq!(Attributes::parse(&attributes.pack()).unwrap(), attributes);
        }
        assert!(Attributes::parse(b"a file that only has such a name").is_none());
        assert!(Attributes::parse(b"").is_none());
    }

    #[test]
    fn damaged_ones_do_no_harm() {
        let good = sample().pack();
        for len in 0..good.len() {
            assert!(Attributes::parse(&good[..len]).is_none(), "{len}");
        }
        for at in 0..ATTR_AT + 120 {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut bad = good.clone();
                bad[at] = value;
                if let Some(found) = Attributes::parse(&bad) {
                    let size: usize = found.named.iter().map(|(_, v)| v.len()).sum();
                    assert!(size <= bad.len() && found.fork.len() <= bad.len());
                }
            }
        }
    }

    #[test]
    fn what_a_file_has_and_what_an_archive_may_not_decide() {
        let t = tempfile::tempdir().unwrap();
        let file = |name: &str| File::create(t.path().join(name)).unwrap();
        let (one, two, three) = (file("one"), file("two"), file("three"));
        assert_eq!(read(&one).unwrap(), None);
        for (name, value) in &sample().named {
            set(&one, name, value).unwrap();
        }
        set(&one, RESOURCE_FORK, &sample().fork).unwrap();
        set(&one, FINDER_INFO, &sample().finder.unwrap()).unwrap();
        set(&one, QUARANTINE, b"0083;00000000;Test;").unwrap();
        let data = read(&one).unwrap().unwrap();
        apply(&data, &two).unwrap();
        assert_eq!(read(&two).unwrap().unwrap(), data);
        assert_eq!(get(&two, QUARANTINE).unwrap(), None);

        let hostile = Attributes {
            named: vec![
                (QUARANTINE.into(), b"0000;;;".to_vec()),
                (c"com.apple.acl.text".into(), b"!#acl 1\n".to_vec()),
                (c"com.apple.decmpfs".into(), vec![0; 16]),
                (c"harmless".into(), b"yes".to_vec()),
            ],
            ..Default::default()
        };
        apply(&hostile.pack(), &three).unwrap();
        let mut set = names(&three).unwrap();
        // The system itself may have noted who created the file.
        set.retain(|n| *n != *c"com.apple.provenance");
        assert_eq!(set, [c"harmless".to_owned()]);
        assert!(apply(b"something else", &three).is_err());
    }
}
