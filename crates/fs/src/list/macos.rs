//! Listing with getattrlistbulk: hundreds of entries with all that is needed about them in one system call.
use super::{RawEntry, child};
use crate::read::SF_DATALESS;
use fx_core::Entry;
use fx_core::entry::{
    ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_PACKAGE, ATTR_READONLY, ATTR_RECALL_ON_DATA_ACCESS,
    ATTR_REPARSE_POINT, REPARSE_TAG_MOUNT_POINT, REPARSE_TAG_SYMLINK,
};
use std::ffi::{CString, OsStr, OsString};
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};

/// Metadata of one item itself (links are not followed), with the exact on-disk name casing.
/// The root and paths ending in `..` have no name of their own: their `name` is the path as given.
pub fn stat(path: &Path) -> io::Result<Entry> {
    let name = path.file_name();
    // Without a slash at the end, which would lead through a link.
    let itself = match (path.parent(), name) {
        (Some(parent), Some(name)) => child(parent, name),
        _ => path.to_path_buf(),
    };
    let itself = CString::new(itself.into_os_string().into_vec())?;
    let mut wanted = attributes(libc::ATTR_FILE_LINKCOUNT);
    // Enough for the longest name of any file system.
    let mut buffer = [0u64; 256];
    // SAFETY: NUL-terminated path, valid attribute list, and a writable buffer with its size.
    let result = unsafe {
        libc::getattrlist(
            itself.as_ptr(),
            (&raw mut wanted).cast(),
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let record = Record::parse(bytes_of(&buffer))
        .ok_or_else(|| io::Error::other("The file system gave an unreadable answer"))?;
    let mut entry = record.entry;
    match name {
        // The system knows only one of the names of a hard-linked file, and a volume by its label.
        Some(name) if record.links > 1 || record.is_mount || entry.name.is_empty() => {
            entry.name = name.as_bytes();
        }
        Some(_) => {}
        None => entry.name = path.as_os_str().as_bytes(),
    }
    if record.is_symlink && leads_to_folder(libc::AT_FDCWD, &itself) {
        entry.attrs |= ATTR_DIRECTORY;
    }
    Ok(entry.to_entry())
}

/// Absolute form of a path, without `.`, `..` and repeated separators. Links are resolved only where a `..` follows,
/// because it leads to the parent of what the link stands for. (The name comes from Windows, where such paths have a
/// special form.)
pub fn verbatim(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !path.components().any(|c| c == Component::ParentDir) {
        return path;
    }
    let mut out = PathBuf::new();
    for part in path.components() {
        if part != Component::ParentDir {
            out.push(part);
            continue;
        }
        if out.is_symlink()
            && let Ok(target) = out.canonicalize()
        {
            out = target;
        }
        out.pop();
    }
    out
}

/// Names are bytes, practically always UTF-8.
pub(super) type Unit = u8;

impl RawEntry<'_> {
    pub fn os_name(&self) -> OsString {
        OsStr::from_bytes(self.name).to_owned()
    }

    pub fn to_entry(self) -> Entry {
        // That another volume begins here matters to traversals only; it is an ordinary folder for the user.
        let is_mount = self.reparse_tag == REPARSE_TAG_MOUNT_POINT;
        let (attrs, tag) = if is_mount {
            (self.attrs & !ATTR_REPARSE_POINT, 0)
        } else {
            (self.attrs, self.reparse_tag)
        };
        let mut entry = Entry::new(
            OsStr::from_bytes(self.name),
            attrs,
            self.size,
            self.modified,
            self.created,
        );
        entry.reparse_tag = tag;
        entry
    }
}

/// Not declared by `libc`.
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
/// Something is going to be mounted here as soon as anybody looks.
const DIR_MNTSTATUS_TRIGGER: u32 = 0x2;

fn attributes(file: u32) -> libc::attrlist {
    libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_CRTIME
            | libc::ATTR_CMN_MODTIME
            | libc::ATTR_CMN_FLAGS,
        volattr: 0,
        dirattr: libc::ATTR_DIR_MOUNTSTATUS,
        fileattr: libc::ATTR_FILE_DATALENGTH | file,
        forkattr: 0,
    }
}

/// Reads one field after the other; they are aligned to 4 bytes only.
struct Fields<'a> {
    data: &'a [u8],
    at: usize,
}

impl Fields<'_> {
    fn u32(&mut self) -> Option<u32> {
        let field = self.data.get(self.at..self.at + 4)?;
        self.at += 4;
        Some(u32::from_ne_bytes(field.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        let field = self.data.get(self.at..self.at + 8)?;
        self.at += 8;
        Some(i64::from_ne_bytes(field.try_into().ok()?))
    }
    fn time(&mut self) -> Option<u64> {
        Some(ticks(self.i64()?, self.i64()?))
    }
}

/// FILETIME ticks; 0 = out of range.
fn ticks(seconds: i64, nanoseconds: i64) -> u64 {
    seconds
        .checked_add(11_644_473_600)
        .and_then(|s| s.checked_mul(10_000_000)?.checked_add(nanoseconds / 100))
        .and_then(|t| u64::try_from(t).ok())
        .unwrap_or(0)
}

/// The answer about one item.
struct Record<'a> {
    length: usize,
    entry: RawEntry<'a>,
    is_symlink: bool,
    is_mount: bool,
    links: u32,
}

impl<'a> Record<'a> {
    /// `data` starts with the record, which starts with its own length.
    fn parse(data: &'a [u8]) -> Option<Self> {
        // As in <sys/vnode.h>.
        const VDIR: u32 = 2;
        const VLNK: u32 = 5;
        let length = Fields { data, at: 0 }.u32()? as usize;
        let mut fields = Fields {
            data: data.get(..length)?,
            at: 4,
        };
        // Which of the attributes follow, in the order of their bits, except that the error comes first.
        let [common, _, dir, file, _] = [
            fields.u32()?,
            fields.u32()?,
            fields.u32()?,
            fields.u32()?,
            fields.u32()?,
        ];
        if common & ATTR_CMN_ERROR != 0 {
            fields.u32()?;
        }
        let mut name = &[][..];
        if common & libc::ATTR_CMN_NAME != 0 {
            let start = fields.at;
            let offset = isize::try_from(fields.u32()?.cast_signed()).ok()?;
            let start = start.checked_add_signed(offset)?;
            let end = start.checked_add(fields.u32()? as usize)?;
            name = fields.data.get(start..end)?.strip_suffix(&[0])?;
        }
        let mut entry = RawEntry {
            name,
            attrs: 0,
            size: 0,
            modified: 0,
            created: 0,
            reparse_tag: 0,
        };
        let mut kind = 0;
        if common & libc::ATTR_CMN_OBJTYPE != 0 {
            kind = fields.u32()?;
        }
        if common & libc::ATTR_CMN_CRTIME != 0 {
            entry.created = fields.time()?;
        }
        if common & libc::ATTR_CMN_MODTIME != 0 {
            entry.modified = fields.time()?;
        }
        let mut flags = 0;
        if common & libc::ATTR_CMN_FLAGS != 0 {
            flags = fields.u32()?;
        }
        let mut mount = 0;
        if dir & libc::ATTR_DIR_MOUNTSTATUS != 0 {
            mount = fields.u32()?;
        }
        let mut links = 0;
        if file & libc::ATTR_FILE_LINKCOUNT != 0 {
            links = fields.u32()?;
        }
        // The length of a link is that of the path in it, which is of no interest.
        if file & libc::ATTR_FILE_DATALENGTH != 0 && kind != VLNK {
            entry.size = u64::try_from(fields.i64()?).unwrap_or(0);
        }
        let is_mount = mount & (libc::DIR_MNTSTATUS_MNTPOINT | DIR_MNTSTATUS_TRIGGER) != 0;
        for (applies, attr) in [
            (kind == VDIR, ATTR_DIRECTORY),
            (kind == VDIR && is_package(name), ATTR_PACKAGE),
            (kind == VLNK || is_mount, ATTR_REPARSE_POINT),
            (
                name.starts_with(b".") || flags & libc::UF_HIDDEN != 0,
                ATTR_HIDDEN,
            ),
            (
                flags & (libc::UF_IMMUTABLE | libc::SF_IMMUTABLE) != 0,
                ATTR_READONLY,
            ),
            (flags & SF_DATALESS != 0, ATTR_RECALL_ON_DATA_ACCESS),
        ] {
            if applies {
                entry.attrs |= attr;
            }
        }
        if kind == VLNK {
            entry.reparse_tag = REPARSE_TAG_SYMLINK;
        } else if is_mount {
            entry.reparse_tag = REPARSE_TAG_MOUNT_POINT;
        }
        Some(Self {
            length,
            entry,
            is_symlink: kind == VLNK,
            is_mount,
            links,
        })
    }
}

/// Folders that Finder shows as one file. It asks Launch Services, which also knows the types that installed programs
/// have declared; these are the usual ones.
fn is_package(name: &[u8]) -> bool {
    const EXTENSIONS: &[&str] = &[
        "action",
        "app",
        "appex",
        "aplibrary",
        "band",
        "bundle",
        "component",
        "download",
        "dsym",
        "fcpbundle",
        "idea",
        "imovielibrary",
        "kext",
        "key",
        "logicx",
        "mdimporter",
        "mpkg",
        "musiclibrary",
        "numbers",
        "pages",
        "photoslibrary",
        "pkg",
        "playground",
        "plugin",
        "prefpane",
        "qlgenerator",
        "rtfd",
        "saver",
        "scptd",
        "sparsebundle",
        "tvlibrary",
        "vst",
        "vst3",
        "wdgt",
        "webarchive",
        "workflow",
        "xcarchive",
        "xcdatamodeld",
        "xcodeproj",
        "xcworkspace",
        "xpc",
    ];
    match name.iter().rposition(|&b| b == b'.') {
        None | Some(0) => false,
        Some(dot) => EXTENSIONS
            .iter()
            .any(|e| e.as_bytes().eq_ignore_ascii_case(&name[dot + 1..])),
    }
}

/// Whether this link leads to a folder, so that it can be opened like one.
fn leads_to_folder(dir: libc::c_int, link: &std::ffi::CStr) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: NUL-terminated path; the structure is only read after the call has filled it.
    unsafe {
        libc::fstatat(dir, link.as_ptr(), info.as_mut_ptr(), 0) == 0
            && info.assume_init().st_mode & libc::S_IFMT == libc::S_IFDIR
    }
}

const BUFFER_BYTES: usize = 64 * 1024;
/// There is a user waiting for the first screenful.
const FIRST_QUERY_BYTES: usize = 16 * 1024;

/// Reusable query buffer.
pub(crate) struct DirBuffer(Vec<u64>);

impl DirBuffer {
    pub fn new() -> Self {
        Self(vec![0; BUFFER_BYTES / 8])
    }
}

fn bytes_of(words: &[u64]) -> &[u8] {
    // SAFETY: a `u64` slice is always readable as initialised bytes.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), size_of_val(words)) }
}

/// The records delivered by one system call. Stops early at a record that does not fit into the buffer.
pub(crate) struct Chunk<'a> {
    rest: &'a [u8],
    count: usize,
    dir: libc::c_int,
}

impl Chunk<'_> {
    pub fn is_bulk(&self) -> bool {
        true
    }
}

impl<'a> Iterator for Chunk<'a> {
    type Item = RawEntry<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        while self.count > 0 {
            self.count -= 1;
            let record = Record::parse(self.rest)?;
            self.rest = &self.rest[record.length..];
            let mut entry = record.entry;
            // Nothing is known about an item that the file system failed to read.
            if entry.name.is_empty() {
                continue;
            }
            if record.is_symlink
                && let Ok(name) = CString::new(entry.name)
                && leads_to_folder(self.dir, &name)
            {
                entry.attrs |= ATTR_DIRECTORY;
            }
            return Some(entry);
        }
        None
    }
}

/// Enumerate `path`, calling `on_chunk` after every system call. Returns Ok early once `stop` says so.
/// The names in a folder that is only in the cloud are fetched, but nothing else (see also `without_downloads`).
pub(crate) fn enumerate(
    path: &Path,
    buffer: &mut DirBuffer,
    stop: &dyn Fn() -> bool,
    on_chunk: &mut dyn FnMut(Chunk<'_>),
) -> io::Result<()> {
    if stop() {
        return Ok(());
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)?;
    let mut wanted = attributes(0);
    wanted.commonattr |= ATTR_CMN_ERROR;
    let mut size = FIRST_QUERY_BYTES;
    while !stop() {
        // SAFETY: open folder, valid attribute list, and a buffer of at least the size passed.
        let count = unsafe {
            libc::getattrlistbulk(
                dir.as_raw_fd(),
                (&raw mut wanted).cast(),
                buffer.0.as_mut_ptr().cast(),
                size,
                0,
            )
        };
        match usize::try_from(count) {
            Ok(0) => return Ok(()),
            Ok(count) => on_chunk(Chunk {
                rest: bytes_of(&buffer.0),
                count,
                dir: dir.as_raw_fd(),
            }),
            Err(_) => {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
                continue;
            }
        }
        size = BUFFER_BYTES;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::{list_dir, read_all};
    use fx_core::CancelToken;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn find<'a>(all: &'a [Entry], name: &str) -> &'a Entry {
        all.iter()
            .find(|e| &*e.name == name)
            .unwrap_or_else(|| panic!("{name} is missing in {all:?}"))
    }

    #[test]
    fn hidden_and_locked_items() {
        let t = tempfile::tempdir().unwrap();
        for name in ["plain", ".dot", "flagged", "locked"] {
            fs::write(t.path().join(name), b"").unwrap();
        }
        crate::testing::hide(&t.path().join("flagged"));
        let flag = |flag| {
            let status = std::process::Command::new("chflags")
                .arg(flag)
                .arg(t.path().join("locked"))
                .status();
            assert!(status.unwrap().success());
        };
        flag("uchg");
        let all = read_all(t.path()).unwrap();
        for (name, attrs) in [
            ("plain", 0),
            (".dot", ATTR_HIDDEN),
            ("flagged", ATTR_HIDDEN),
            ("locked", ATTR_READONLY),
        ] {
            assert_eq!(find(&all, name).attrs, attrs, "{name}");
            assert_eq!(stat(&t.path().join(name)).unwrap().attrs, attrs, "{name}");
        }
        flag("nouchg");
    }

    #[test]
    fn links_to_everything() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("file"), b"12345").unwrap();
        fs::create_dir(t.path().join("dir")).unwrap();
        for (target, link) in [("file", "to file"), ("dir", "to dir"), ("none", "to none")] {
            symlink(target, t.path().join(link)).unwrap();
        }
        let all = read_all(t.path()).unwrap();
        assert_eq!(all.len(), 5);
        for (name, is_dir) in [("to file", false), ("to dir", true), ("to none", false)] {
            for e in [find(&all, name), &stat(&t.path().join(name)).unwrap()] {
                assert!(e.is_link() && e.is_dir() == is_dir, "{e:?}");
                assert_eq!((&*e.name, e.size), (name, 0));
            }
        }
        // A slash at the end does not lead through the link.
        assert!(stat(&t.path().join("to dir/")).unwrap().is_link());
    }

    #[test]
    fn names_keep_their_exact_form() {
        // The same to the file system, so each needs a folder of its own.
        for (name, other) in [("\u{E9}", "e\u{301}"), ("и\u{306}", "\u{439}")] {
            let t = tempfile::tempdir().unwrap();
            fs::write(t.path().join(name), b"1").unwrap();
            assert_eq!(&*read_all(t.path()).unwrap()[0].name, name);
            assert_eq!(&*stat(&t.path().join(name)).unwrap().name, name);
            assert_eq!(&*stat(&t.path().join(other)).unwrap().name, name);
        }
    }

    #[test]
    fn hard_links_keep_the_name_asked_for() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("one"), b"1").unwrap();
        fs::hard_link(t.path().join("one"), t.path().join("two")).unwrap();
        for name in ["one", "two", "one"] {
            assert_eq!(&*stat(&t.path().join(name)).unwrap().name, name);
        }
        let all = read_all(t.path()).unwrap();
        assert!(find(&all, "one").size == 1 && find(&all, "two").size == 1);
    }

    #[test]
    fn packages() {
        let t = tempfile::tempdir().unwrap();
        for name in ["Some.app", "Some.APP", "folder.txt", ".app"] {
            let _ = fs::create_dir(t.path().join(name));
        }
        fs::write(t.path().join("file.app"), b"").unwrap();
        let all = read_all(t.path()).unwrap();
        assert!(find(&all, "Some.app").is_package() && find(&all, "Some.app").is_dir());
        for name in ["folder.txt", ".app", "file.app"] {
            assert!(!find(&all, name).is_package(), "{name}");
        }
    }

    /// Otherwise a search in "/" would find everything twice, below /System/Volumes/Data too.
    #[test]
    fn other_volumes_are_not_entered_by_traversals() {
        let mut dev = None;
        enumerate(Path::new("/"), &mut DirBuffer::new(), &|| false, &mut |c| {
            for raw in c {
                match raw.name {
                    b"dev" => dev = Some((raw.is_link(), raw.to_entry())),
                    b"System" => assert!(!raw.is_link()),
                    _ => {}
                }
            }
        })
        .unwrap();
        let (is_link, entry) = dev.unwrap();
        assert!(is_link);
        assert!(entry.is_dir() && !entry.is_link(), "{entry:?}");
        let dev = stat(Path::new("/dev")).unwrap();
        assert!(&*dev.name == "dev" && dev.is_dir() && !dev.is_link());
        assert_eq!(&*stat(Path::new("/")).unwrap().name, "/");
    }

    #[test]
    fn first_batch_is_small() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..2000 {
            fs::write(t.path().join(format!("{i}")), b"").unwrap();
        }
        let mut batches = Vec::new();
        list_dir(t.path(), &CancelToken::new(), &mut |b| {
            batches.push(b.len())
        })
        .unwrap();
        assert!(batches[0] <= 256, "{batches:?}");
        assert_eq!(batches.iter().sum::<usize>(), 2000);
    }

    #[test]
    fn absolute_forms() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("real/sub")).unwrap();
        symlink("real/sub", base.join("link")).unwrap();
        for (path, absolute) in [
            ("a/./b//c", "a/b/c"),
            ("a/../b", "b"),
            ("link", "link"),
            ("link/x", "link/x"),
            // Where the system goes, too.
            ("link/../x", "real/x"),
        ] {
            assert_eq!(verbatim(&base.join(path)), base.join(absolute), "{path}");
        }
        assert_eq!(verbatim(Path::new("/../..")), Path::new("/"));
        assert!(verbatim(Path::new("relative")).is_absolute());
    }

    /// As <sys/attr.h> describes them.
    fn record(name: &[u8], attributes: [u32; 3], fields: &[u32]) -> Vec<u8> {
        let [common, dir, file] = attributes;
        // The name is the last part; its place is counted from the field that says so.
        let offset = 8 + fields.len() as u32 * 4;
        let mut words = vec![common, 0, dir, file, 0, offset, name.len() as u32 + 1];
        words.extend(fields);
        let mut data: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
        data.extend(name);
        data.push(0);
        data.resize(data.len().next_multiple_of(4), 0);
        let length = data.len() as u32 + 4;
        data.splice(0..0, length.to_ne_bytes());
        data
    }

    #[test]
    fn records_are_read_and_damaged_ones_refused() {
        let common = libc::ATTR_CMN_NAME | libc::ATTR_CMN_OBJTYPE | libc::ATTR_CMN_FLAGS;
        let file = record(
            b"file",
            [common, 0, libc::ATTR_FILE_DATALENGTH],
            &[1, SF_DATALESS, 7, 1],
        );
        let parsed = Record::parse(&file).unwrap();
        assert_eq!(parsed.length, file.len());
        assert_eq!(parsed.entry.name, b"file");
        assert_eq!(parsed.entry.attrs, ATTR_RECALL_ON_DATA_ACCESS);
        assert_eq!(parsed.entry.size, (1 << 32) + 7);
        assert!(parsed.entry.to_entry().is_cloud_only());
        for len in 0..file.len() {
            assert!(Record::parse(&file[..len]).is_none(), "{len}");
        }
        for word in 0..file.len() / 4 {
            for value in [0, 1, 3, u32::MAX, i32::MAX as u32, i32::MIN as u32] {
                let mut damaged = file.clone();
                damaged[word * 4..][..4].copy_from_slice(&value.to_ne_bytes());
                // Whatever comes out, it must not read beyond the end or panic.
                let _ = Record::parse(&damaged);
            }
        }

        let trigger = record(
            b"net",
            [common, libc::ATTR_DIR_MOUNTSTATUS, 0],
            &[2, 0, DIR_MNTSTATUS_TRIGGER],
        );
        let trigger = Record::parse(&trigger).unwrap();
        assert!(trigger.is_mount && trigger.entry.is_link() && trigger.entry.is_dir());
    }

    #[test]
    fn times() {
        assert_eq!(ticks(0, 199), 116_444_736_000_000_001);
        assert_eq!(ticks(-11_644_473_601, 0), 0);
        assert_eq!(ticks(i64::MAX, 0), 0);
    }
}
