//! Acting on exactly the item that was looked at before. A path can come to mean something else at any moment: a file is
//! saved anew, a folder makes way for a link that leads elsewhere. So everything that destroys something opens the item
//! first, compares it with what is known, and then works through that same handle.
use super::clock::{self, Clock};
use super::disk::{self, Rights, Step, StoredRights, Trouble, handle, open};
use super::names::{NameSet, exact};
use fx_core::entry::{ATTR_DIRECTORY, ATTR_REPARSE_POINT};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use windows::Wdk::Storage::FileSystem::{
    FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL, ERROR_INVALID_PARAMETER,
    ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION,
    FILETIME, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO,
    FILE_CASE_SENSITIVE_INFO, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_ID_EXTD_DIR_INFO,
    FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_STANDARD_INFO,
    FILE_WRITE_ATTRIBUTES, FileAttributeTagInfo, FileBasicInfo, FileCaseSensitiveInfo,
    FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, FileIdInfo, FileRenameInfo,
    FileRenameInfoEx, FileStandardInfo, GETFINALPATHNAMEBYHANDLE_FLAGS, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetFinalPathNameByHandleW, READ_CONTROL,
    SetFileInformationByHandle, WRITE_DAC,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// Set for links that stand for another item: symbolic links, junctions, mounted folders.
const NAME_SURROGATE: u32 = 0x2000_0000;
pub const CHANGED: &str =
    "This item was changed or replaced by another program in the meantime. It was left alone.";

/// Volume and number of an item. The same for all names of a file, and for all paths that lead to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Id {
    pub volume: u64,
    item: [u8; 16],
}

impl Id {
    /// Some servers have no numbers for their files. Such identities say nothing at all.
    pub fn is_known(&self) -> bool {
        self.item != [0; 16] && self.item != [0xFF; 16]
    }
    pub fn number(&self) -> u128 {
        u128::from_le_bytes(self.item)
    }
    /// Certainly the same item.
    pub fn is_same(&self, other: &Self) -> bool {
        self.is_known() && self == other
    }
}

/// What an item was like when it was looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub id: Id,
    pub attrs: u32,
    pub size: u64,
    pub modified: u64,
    /// When anything about it was last changed, whatever date it was given. 0: not known (FAT, exFAT).
    pub changed: u64,
    pub is_link: bool,
}

impl Facts {
    pub fn is_dir(&self) -> bool {
        self.attrs & ATTR_DIRECTORY != 0
    }
    /// The same item, and nothing at all has happened to it.
    pub fn is_untouched(&self, before: &Self) -> bool {
        self.is_still(before) && self.changed == before.changed
    }
    /// The same item with the same contents, as far as size and date can tell.
    fn is_still(&self, before: &Self) -> bool {
        self.id == before.id
            && self.size == before.size
            && self.modified == before.modified
            && self.is_link == before.is_link
            && self.is_dir() == before.is_dir()
    }
}

fn query<T: Default>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> windows::core::Result<T> {
    let mut info = T::default();
    // SAFETY: callers pair each class with its structure; the size is passed along.
    unsafe {
        GetFileInformationByHandleEx(
            handle(file),
            class,
            (&raw mut info).cast(),
            size_of::<T>() as u32,
        )
    }?;
    Ok(info)
}

pub fn id_of(file: &File) -> windows::core::Result<Id> {
    if let Ok(info) = query::<FILE_ID_INFO>(file, FileIdInfo) {
        return Ok(Id {
            volume: info.VolumeSerialNumber,
            item: info.FileId.Identifier,
        });
    }
    // FAT and older servers.
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: pointer to a live local.
    unsafe { GetFileInformationByHandle(handle(file), &mut info) }?;
    let index = (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow);
    Ok(Id {
        volume: u64::from(info.dwVolumeSerialNumber),
        item: index.to_ne_bytes(),
    })
}

pub(super) fn facts_of(file: &File) -> Result<Facts, Trouble> {
    let basic: FILE_BASIC_INFO = query(file, FileBasicInfo)?;
    let standard: FILE_STANDARD_INFO = query(file, FileStandardInfo)?;
    let mut is_link = false;
    if basic.FileAttributes & ATTR_REPARSE_POINT != 0 {
        let tag: FILE_ATTRIBUTE_TAG_INFO = query(file, FileAttributeTagInfo)?;
        is_link = tag.ReparseTag & NAME_SURROGATE != 0;
    }
    let is_dir = basic.FileAttributes & ATTR_DIRECTORY != 0;
    Ok(Facts {
        id: id_of(file)?,
        attrs: basic.FileAttributes,
        size: if is_dir { 0 } else { standard.EndOfFile as u64 },
        modified: basic.LastWriteTime as u64,
        changed: basic.ChangeTime as u64,
        is_link,
    })
}

/// `follow`: of what a link leads to.
pub fn facts(path: &Path, follow: bool) -> Result<Facts, Trouble> {
    let flags = if follow {
        0
    } else {
        FILE_FLAG_OPEN_REPARSE_POINT.0
    };
    facts_of(&open(path, FILE_READ_ATTRIBUTES.0, flags)?)
}

#[cfg(test)]
pub static ALIAS: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Plays two copies of the same drive: everything below this folder has the same identity, but is on different drives.
#[cfg(test)]
pub static CLONES: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Whether two items, given by paths without links in them, are one and the same: `b` is to replace or to outlive `a`.
pub fn is_same_item(a: &Path, a_facts: &Facts, b: &Path, b_facts: &Facts) -> bool {
    let same_id = a_facts.id.is_same(&b_facts.id);
    let same_drive = drive(a) == drive(b);
    // Some servers give the same file another identity under another name; tests play that below a folder.
    #[cfg(test)]
    if ALIAS.lock().as_ref().is_some_and(|dir| a.starts_with(dir)) {
        return false;
    }
    #[cfg(test)]
    let (same_id, same_drive) = match &*CLONES.lock() {
        Some(dir) if a.starts_with(dir) => (true, false),
        _ => (same_id, same_drive),
    };
    // The copy of a drive has the same number, and so do the files on it. Only a look tells them apart then.
    same_id
        && (same_drive
            || match (a.parent(), b.parent()) {
                (Some(a), Some(b)) => is_alias(b, a),
                _ => true,
            })
}

/// Whether two folders, given without links, are the same one.
pub fn is_same_folder(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let (Ok(fa), Ok(fb)) = (facts(a, true), facts(b, true)) else {
        return false;
    };
    fa.id.is_same(&fb.id) && (drive(a) == drive(b) || is_alias(b, a))
}

/// `C:` or `\\server\share`.
pub fn drive(path: &Path) -> Option<Component<'_>> {
    path.components().next()
}

/// The path under which an item is really known: names as they are stored, links in the way resolved, but not the item
/// itself if it is one. Two paths lead to the same entry of the same folder exactly if this is equal.
pub fn own_path(path: &Path) -> Option<PathBuf> {
    let path = crate::util::disk_path(path);
    let file = open(
        &path,
        FILE_READ_ATTRIBUTES.0,
        FILE_FLAG_OPEN_REPARSE_POINT.0,
    )
    .ok()?;
    let mut buf = vec![0u16; 32768];
    // SAFETY: valid handle; the buffer is passed with its length.
    let len = unsafe {
        GetFinalPathNameByHandleW(handle(&file), &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0))
    } as usize;
    if len > 0 {
        return Some(PathBuf::from(OsString::from_wide(buf.get(..len)?)));
    }
    own_path_by_name(&path)
}

/// For drives that cannot tell the path of an open file, such as some RAM disks. They have no links either.
fn own_path_by_name(path: &Path) -> Option<PathBuf> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(_)) => Some(own_path(parent)?.join(disk::stored_name(path)?)),
        _ => Some(path.to_owned()),
    }
}

/// Whether two paths lead to the same entry of the same folder. Files of different names are different, even if they are
/// links to the same contents. `None`: cannot be told.
pub fn same_entry(a: &Path, b: &Path) -> Option<bool> {
    if exact(a) == exact(b) {
        return Some(true);
    }
    Some(own_path(a)? == own_path(b)?)
}

/// Names in this folder that differ only in case are different names.
pub fn is_case_sensitive(folder: &Path) -> bool {
    let Ok(file) = open(&crate::util::disk_path(folder), FILE_READ_ATTRIBUTES.0, 0) else {
        return false;
    };
    query::<FILE_CASE_SENSITIVE_INFO>(&file, FileCaseSensitiveInfo).is_ok_and(|i| i.Flags & 1 != 0)
}

/// Certainly nothing there. Not being allowed to look is something else.
pub fn is_gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

pub const UNREADABLE: &str = "There is already an item with this name in this location, but it cannot be examined. Nothing was done with it.";

/// What has taken a name. `None`: nothing (any more).
pub fn occupant(path: &Path) -> Result<Option<Facts>, Trouble> {
    match open(path, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT.0) {
        Ok(file) => {
            drop(file);
            match settled(path) {
                // Deleted while its time was waited for.
                Err(_) if is_gone(path) => Ok(None),
                other => other.map(Some),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Trouble::Other(UNREADABLE.into())),
    }
}

/// What an item is like, for comparing the date with a later look. A file changed a moment ago could be changed again and
/// still have the same date, on some drives for two seconds. So that moment is waited for, and the file looked at again.
pub fn settled(path: &Path) -> Result<Facts, Trouble> {
    for _ in 0..5 {
        let now = clock::now();
        let facts = facts(path, false)?;
        if facts.is_dir() {
            return Ok(facts);
        }
        match Clock::of(path, facts.id.volume).wait(facts.modified, now) {
            None => return Ok(facts),
            Some(wait) => std::thread::sleep(wait),
        }
    }
    // Saved again and again: no facts that could be relied on.
    Err(Trouble::Other(CHANGED.into()))
}

/// What an original is like before it is copied, for `delete_unchanged`. Nothing is waited for: where a later change might
/// not show, `changed` is 0, and the contents will be compared.
pub fn before_copying(path: &Path) -> Result<Facts, Trouble> {
    let now = clock::now();
    let mut facts = facts(path, false)?;
    if facts.changed != 0 && !Clock::of(path, facts.id.volume).would_show(facts.changed, now) {
        facts.changed = 0;
    }
    Ok(facts)
}

/// What the copy of a file that was like `before` is like right after it has got its place, to recognise it later on.
/// `None`: something may have happened to it already, or might happen without showing.
pub fn after_placing(path: &Path, before: &Facts) -> Option<Facts> {
    /// Drives round the date that the copy has from the original.
    const STEP: u64 = 20_000_000;
    let now = clock::now();
    let facts = facts(path, false).ok()?;
    if facts.is_link {
        return Some(facts);
    }
    // Whoever writes to it from now on gives it another date than this one, unless the original is just as new.
    let is_old = || Clock::of(path, facts.id.volume).wait(facts.modified, now);
    let is_ours = facts.size == before.size && facts.modified.abs_diff(before.modified) <= STEP;
    (is_ours && is_old().is_none()).then_some(facts)
}

/// For names that were taken, but by nothing that could be found. Each time a little later; false = give up.
pub fn try_again(tries: &mut u8) -> bool {
    *tries += 1;
    std::thread::sleep(std::time::Duration::from_millis(10 * u64::from(*tries)));
    *tries <= 5
}

/// One folder under two names, however different their identities look: what is created in one appears in the other.
/// When in doubt yes.
pub fn is_alias(a: &Path, b: &Path) -> bool {
    let name = temporary_name();
    let path = a.join(&name);
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0);
    let Ok(file) = options.open(&path) else {
        return true;
    };
    let gone = is_gone(&b.join(&name));
    let _ = disk::dispose(&path, &file);
    !gone
}

/// A folder that cannot be renamed, moved or deleted while this exists, and neither can those it is in. So paths into it
/// keep their meaning.
pub struct Pinned {
    file: File,
    pub facts: Facts,
    /// We certainly may delete whatever is in it.
    pub may_clear: bool,
}

/// `expected`: identity from an earlier look; any other folder is refused, and so is a link (unless `follow`).
pub fn pin(path: &Path, expected: Option<&Id>, follow: bool) -> Result<Pinned, Trouble> {
    pin_with(path, expected, follow, 0)
}

/// `more`: rights that are needed as well.
fn pin_with(
    path: &Path,
    expected: Option<&Id>,
    follow: bool,
    more: u32,
) -> Result<Pinned, Trouble> {
    let flags = FILE_FLAG_BACKUP_SEMANTICS.0
        | if follow {
            0
        } else {
            FILE_FLAG_OPEN_REPARSE_POINT.0
        };
    let attempt = |access: u32, share: u32| {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(share)
            .custom_flags(flags)
            .open(path)
    };
    // Reading the list is what makes the missing permission to delete (4) count.
    let list = FILE_LIST_DIRECTORY.0 | FILE_READ_ATTRIBUTES.0 | more;
    let file = match attempt(list, 3) {
        // Somebody has already opened it for deleting or renaming. The identity is checked all the same.
        Err(e) if is(&e, ERROR_SHARING_VIOLATION) => attempt(list, 7)?,
        other => other?,
    };
    let facts = facts_of(&file)?;
    if !facts.is_dir() || (facts.is_link && !follow) || expected.is_some_and(|id| *id != facts.id) {
        return Err(Trouble::Other(CHANGED.into()));
    }
    Ok(Pinned {
        file,
        facts,
        may_clear: more & FILE_DELETE_CHILD.0 != 0,
    })
}

/// Same for a folder in which files are created, some of which may have to be deleted again.
pub fn pin_for_new(path: &Path, expected: &Id) -> Result<Pinned, Trouble> {
    pin_with(path, Some(expected), false, FILE_DELETE_CHILD.0)
        .or_else(|_| pin_target(path, expected))
}

/// Same for a folder that only receives something, and may not be readable for us.
pub fn pin_target(path: &Path, expected: &Id) -> Result<Pinned, Trouble> {
    match pin(path, Some(expected), false) {
        Err(Trouble::Denied) => {
            let file = open(path, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT.0)?;
            let facts = facts_of(&file)?;
            if facts.id == *expected {
                Ok(Pinned {
                    file,
                    facts,
                    may_clear: false,
                })
            } else {
                Err(Trouble::Other(CHANGED.into()))
            }
        }
        other => other,
    }
}

fn is(e: &std::io::Error, code: WIN32_ERROR) -> bool {
    e.raw_os_error() == Some(code.0 as i32)
}

/// How long to put up with another program, usually a virus scanner, that has a new file of ours open.
pub const PATIENCE: Duration = Duration::from_secs(5);

pub fn patiently<T>(work: impl Fn() -> Result<T, Trouble>) -> Result<T, Trouble> {
    let start = Instant::now();
    loop {
        match work() {
            Err(e) if e.is_in_use() && start.elapsed() < PATIENCE => {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

/// Whether another program has the file `path` open in a way that keeps us from having it for ourselves.
pub fn is_busy(path: &Path) -> bool {
    let opened = OpenOptions::new().write(true).share_mode(0).open(path);
    opened.is_err_and(|e| is(&e, ERROR_SHARING_VIOLATION))
}

pub struct Entry {
    pub name: OsString,
    pub facts: Facts,
}

impl Pinned {
    /// What is in the folder, asked of the folder itself and not of its path.
    pub fn entries(&self, path: &Path) -> Result<Vec<Entry>, Trouble> {
        match self.list(path, usize::MAX)? {
            Some(entries) => Ok(entries),
            None => entries_one_by_one(path),
        }
    }

    /// `None`: more than `limit` entries, or the file system does not list identities that can be trusted.
    fn list(&self, path: &Path, limit: usize) -> Result<Option<Vec<Entry>>, Trouble> {
        let mut out = Vec::new();
        let mut buf = vec![0u64; 8192];
        let mut class = FileIdExtdDirectoryRestartInfo;
        loop {
            let size = (buf.len() * 8) as u32;
            // SAFETY: the buffer is 8-byte aligned and passed with its size.
            let result = unsafe {
                GetFileInformationByHandleEx(
                    handle(&self.file),
                    class,
                    buf.as_mut_ptr().cast(),
                    size,
                )
            };
            if let Err(e) = result {
                return match WIN32_ERROR::from_error(&e) {
                    Some(ERROR_NO_MORE_FILES | ERROR_FILE_NOT_FOUND) => Ok(Some(out)),
                    Some(
                        ERROR_INVALID_PARAMETER
                        | ERROR_INVALID_FUNCTION
                        | ERROR_NOT_SUPPORTED
                        | ERROR_INVALID_LEVEL,
                    ) if out.is_empty() => Ok(None),
                    _ => Err(e.into()),
                };
            }
            class = FileIdExtdDirectoryInfo;
            let first = out.is_empty();
            let mut at = 0usize;
            loop {
                // SAFETY: the system has filled the buffer with a chain of entries; each states where the next one
                // begins and how long its name is.
                let (next, entry) = unsafe {
                    let info = buf
                        .as_ptr()
                        .cast::<u8>()
                        .add(at)
                        .cast::<FILE_ID_EXTD_DIR_INFO>();
                    let name = std::slice::from_raw_parts(
                        (&raw const (*info).FileName).cast::<u16>(),
                        (*info).FileNameLength as usize / 2,
                    );
                    (
                        (*info).NextEntryOffset as usize,
                        self.entry(&*info, OsString::from_wide(name)),
                    )
                };
                if entry.name != "." && entry.name != ".." {
                    out.push(entry);
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
            // Not every file system gives an item the same number here as when it is opened.
            let differs = |entry: &Entry| {
                facts(&path.join(&entry.name), false).is_ok_and(|f| f.id != entry.facts.id)
            };
            if out.len() > limit || (first && out.first().is_some_and(differs)) {
                return Ok(None);
            }
        }
    }

    fn entry(&self, info: &FILE_ID_EXTD_DIR_INFO, name: OsString) -> Entry {
        let attrs = info.FileAttributes;
        let facts = Facts {
            id: Id {
                volume: self.facts.id.volume,
                item: info.FileId.Identifier,
            },
            attrs,
            size: if attrs & ATTR_DIRECTORY != 0 {
                0
            } else {
                info.EndOfFile as u64
            },
            modified: info.LastWriteTime as u64,
            changed: info.ChangeTime as u64,
            is_link: attrs & ATTR_REPARSE_POINT != 0 && info.ReparsePointTag & NAME_SURROGATE != 0,
        };
        Entry { name, facts }
    }
}

/// From so many items on it is quicker to read the whole folder than to look at each item.
const MANY: usize = 64;
/// Unless the folder has so many entries for each of the items.
const FEW_OF_MANY: usize = 20;

/// What is in a folder, for a first look at many items in it. Sizes, times and attributes come from the folder and can be
/// behind those of the files (while they are written to, or if they have several names), so they are not good enough for a
/// decision of the user's.
pub struct Listing(HashMap<OsString, Facts>);

/// The folders that have been listed.
#[cfg(test)]
pub static LISTINGS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

impl Listing {
    /// `None` if it is not worth it, or not possible.
    pub fn of(folder: &Path, items: usize) -> Option<Self> {
        if items < MANY {
            return None;
        }
        #[cfg(test)]
        LISTINGS.lock().push(folder.to_owned());
        let limit = items.saturating_mul(FEW_OF_MANY);
        let entries = pin(folder, None, true).ok()?.list(folder, limit).ok()??;
        Some(Self(
            entries.into_iter().map(|e| (e.name, e.facts)).collect(),
        ))
    }
    /// By the exact name.
    pub fn get(&self, name: &OsStr) -> Option<&Facts> {
        self.0.get(name)
    }
    /// All names, for telling which ones are certainly not taken. Others may be, or may be free again. Short names (8.3) are
    /// not among them; the file system refuses to give a name twice in any case.
    pub fn names(folder: &Path, items: usize) -> Option<NameSet> {
        let listing = Self::of(folder, items)?;
        let mut names = NameSet::default();
        listing.0.keys().for_each(|n| names.insert(n));
        Some(names)
    }
}

/// For file systems that do not list identities. The folder is pinned, so its path is still good.
fn entries_one_by_one(path: &Path) -> Result<Vec<Entry>, Trouble> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let name = entry?.file_name();
        out.push(Entry {
            facts: facts(&path.join(&name), false)?,
            name,
        });
    }
    Ok(out)
}

/// Deletes a file, an empty folder, or a link (never what it points to), if it is still the item known as `id`.
pub fn delete(path: &Path, id: &Id) -> Step {
    let file = open(
        path,
        DELETE.0 | FILE_READ_ATTRIBUTES.0,
        FILE_FLAG_OPEN_REPARSE_POINT.0,
    )?;
    if id_of(&file)? != *id {
        return Err(Trouble::Other(CHANGED.into()));
    }
    disk::dispose(path, &file)
}

/// Deletes a file made by us, but not once somebody else has written to it. `new`: as it was when it was complete.
pub fn delete_new(path: &Path, new: &Facts) -> Step {
    patiently(|| {
        if facts(path, false)?.is_still(new) {
            delete(path, &new.id)
        } else {
            Err(Trouble::Other(CHANGED.into()))
        }
    })
}

/// Whether somebody has written to a file since it was like `before`, or may do so at any time.
pub fn is_in_work(path: &Path, before: &Facts) -> bool {
    let quiet = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
        .open(path);
    quiet.is_err_and(|e| is(&e, ERROR_SHARING_VIOLATION))
        || facts(path, !before.is_link).map_or(true, |now| !now.is_still(before))
}

/// Deletes the original of a copy, but only as it was when it was copied, and not while anybody is writing to it.
///
/// The date alone does not prove that: programs put it back after a change. The time of the last change does, unless a
/// program goes out of its way to set that as well. But it also moves when a virus scanner or somebody else changes nothing
/// but attributes, rights or names. Then, and where that time is not known, `is_copied` has to compare the contents. Nobody
/// can write to the file meanwhile. So it has to if it is not `sure` that the copy is still what it was.
pub fn delete_unchanged(
    path: &Path,
    before: &Facts,
    sure: bool,
    is_copied: impl FnOnce() -> Result<bool, Trouble>,
) -> Step {
    let file = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(1)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let now = facts_of(&file)?;
    let untouched = sure && before.changed != 0 && now.changed == before.changed;
    if !now.is_still(before) || !(untouched || is_copied()?) {
        return Err(Trouble::Other(CHANGED.into()));
    }
    disk::dispose(path, &file)
}

/// Gives an open item (with the right to delete it) a new place on the same volume.
fn rename(file: &File, to: &Path, replace: bool) -> windows::core::Result<()> {
    const REPLACE: u32 = 0x1;
    const POSIX: u32 = 0x2;
    const IGNORE_READ_ONLY: u32 = 0x40;
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let size = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + (name.len() + 1) * 2;
    let mut buf = vec![
        0u64;
        size.div_ceil(8)
            .max(size_of::<FILE_RENAME_INFO>().div_ceil(8))
    ];
    // SAFETY: the zeroed, aligned buffer is large enough for the structure with the whole name and its terminator.
    unsafe {
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast(),
            name.len(),
        );
        let class = if replace {
            (*info).Anonymous.Flags = REPLACE | POSIX | IGNORE_READ_ONLY;
            FileRenameInfoEx
        } else {
            FileRenameInfo
        };
        SetFileInformationByHandle(handle(file), class, info.cast(), size as u32)
    }
}

/// Another name in the same folder for an open item, if that name is free. With the name alone, the system does not have to
/// look for the folder and open it, and nothing but the name can change. Any trouble is only reported as false.
pub fn rename_here(item: &File, name: &OsStr) -> bool {
    let name: Vec<u16> = name.encode_wide().collect();
    // Would mean another place, or one of several streams.
    if name.is_empty() || name.iter().any(|c| br"\/:".map(u16::from).contains(c)) {
        return false;
    }
    let size = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName) + name.len() * 2;
    let size = size.max(size_of::<FILE_RENAME_INFORMATION>());
    let mut buf = vec![0u64; size.div_ceil(8)];
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: the zeroed, aligned buffer is large enough for the structure with the whole name, and it says so. Zero means
    // that nothing is replaced and that there is no other folder.
    unsafe {
        let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        (*info).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast(),
            name.len(),
        );
        let class = FileRenameInformation;
        NtSetInformationFile(handle(item), &mut status, info.cast(), size as u32, class).is_ok()
    }
}

fn rename_new(file: &File, to: &Path) -> Step {
    once_deleted(to, || {
        rename(file, to, false).map_err(|e| match e.into() {
            // An existing folder of that name is reported as denied access.
            Trouble::Denied if std::fs::symlink_metadata(to).is_ok() => Trouble::Exists,
            other => other,
        })
    })
}

/// While another program is deleting the item `path`, all access is denied, even a look at it. That is over in a moment,
/// and no matter of rights: those would allow the look. So `work` is tried again then.
fn once_deleted<T>(path: &Path, work: impl Fn() -> Result<T, Trouble>) -> Result<T, Trouble> {
    /// Some programs keep such a file open.
    const LONG: Duration = Duration::from_secs(2);
    let start = Instant::now();
    let mut was_gone = false;
    loop {
        let result = work();
        if !matches!(result, Err(Trouble::Denied)) || start.elapsed() > LONG {
            return result;
        }
        match open(path, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT.0) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                std::thread::sleep(Duration::from_millis(10));
            }
            // Just now, perhaps.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !was_gone => was_gone = true,
            _ => return result,
        }
    }
}

/// Opens the file that is to be replaced and makes sure that it is the one the user was asked about, unchanged. Nobody can
/// write to it as long as it is held. `None` = it is gone.
fn hold_target(to: &Path, shown: &Facts) -> Result<Option<File>, Trouble> {
    once_deleted(to, || hold_target_now(to, shown))
}

fn hold_target_now(to: &Path, shown: &Facts) -> Result<Option<File>, Trouble> {
    let opened = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(1 | 4)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(to);
    let file = match opened {
        Err(e) if is(&e, ERROR_FILE_NOT_FOUND) || is(&e, ERROR_PATH_NOT_FOUND) => return Ok(None),
        other => other?,
    };
    let now = facts_of(&file)?;
    // The date alone may have been put back after a change.
    let untouched = shown.changed == 0 || now.changed == shown.changed;
    if now.is_dir() || !now.is_still(shown) || !untouched {
        Err(Trouble::Exists)
    } else {
        Ok(Some(file))
    }
}

/// `there` has to be shown to the user because it is no longer as it was `before`. If nothing but the time of the last
/// change tells so, that may have been a virus scanner, which could go on for ever. So this counts only once per file.
pub fn asked_again(there: &mut Facts, before: Option<&Facts>) {
    if before.is_some_and(|before| there.is_still(before)) {
        there.changed = 0;
    }
}

/// Atomically puts `file` in the place of the file at `to`, provided that this is still the one that was shown.
fn put_over(file: &File, from: &Path, to: &Path, shown: &Facts) -> Step {
    once_deleted(to, || put_over_now(file, from, to, shown))
}

fn put_over_now(file: &File, from: &Path, to: &Path, shown: &Facts) -> Step {
    // Two of our own threads must not both find the target unchanged and then replace it one after the other.
    static PLACING: [Mutex<()>; 16] = [const { Mutex::new(()) }; 16];
    let _alone = PLACING[usize::from(shown.id.item.iter().fold(0, |a, b| a ^ b) % 16)].lock();
    let Some(target) = hold_target(to, shown)? else {
        return rename_new(file, to);
    };
    let own: Option<FILE_BASIC_INFO> = query(file, FileBasicInfo).ok();
    let Err(error) = rename(file, to, true) else {
        // The system hands the creation time of a file on to the next one of that name.
        if let Some(own) = own
            && query::<FILE_BASIC_INFO>(file, FileBasicInfo)
                .is_ok_and(|now| now.CreationTime != own.CreationTime)
        {
            // Zero stands for "leave as it is".
            let info = FILE_BASIC_INFO {
                CreationTime: own.CreationTime,
                ..Default::default()
            };
            // SAFETY: structure and size match the information class. Failing is no reason to give up.
            let _ = unsafe {
                let size = size_of_val(&info) as u32;
                SetFileInformationByHandle(
                    handle(file),
                    FileBasicInfo,
                    (&raw const info).cast(),
                    size,
                )
            };
        }
        return Ok(());
    };
    match WIN32_ERROR::from_error(&error) {
        Some(
            ERROR_INVALID_PARAMETER
            | ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED
            | ERROR_INVALID_LEVEL,
        ) => {
            // FAT, exFAT, many servers. There the target must not be open, which leaves a tiny gap after the check.
            drop(target);
            disk::rename_over(from, to)
        }
        _ => Err(error.into()),
    }
}

/// Is there anything to be said against replacing `to` by `from`? Asked before the work, and again at the end of it.
pub fn may_replace(from: &Path, to: &Path, shown: &Facts) -> Step {
    let Some(target) = hold_target(to, shown)? else {
        return Ok(());
    };
    let (source, target) = (facts(from, false)?, facts_of(&target)?);
    let end_of = |path: &Path, link: &Facts| {
        (link.attrs & ATTR_REPARSE_POINT != 0).then(|| facts(path, true).ok())?
    };
    let (source_end, target_end) = (end_of(from, &source), end_of(to, &target));
    if is_same_item(from, &source, to, &target)
        || leads_to(source_end.as_ref(), &target, target_end.as_ref())
    {
        return Err(same_file());
    }
    Ok(())
}

/// A link must not take the place of the file it leads to: that would destroy the file and leave a link to itself.
/// `source_end`: what the source leads to if it is a link.
fn leads_to(source_end: Option<&Facts>, target: &Facts, target_end: Option<&Facts>) -> bool {
    source_end.is_some_and(|end| {
        end.id.is_same(&target.id) || target_end.is_some_and(|t| end.id.is_same(&t.id))
    })
}

pub fn same_file() -> Trouble {
    Trouble::Other("The source and the destination are the same file.".into())
}

/// Opens an item that is to get another place. Changing its times is a bonus.
fn open_to_place(path: &Path) -> std::io::Result<File> {
    let needed = DELETE.0 | FILE_READ_ATTRIBUTES.0;
    let flags = FILE_FLAG_OPEN_REPARSE_POINT.0;
    match open(path, needed | FILE_WRITE_ATTRIBUTES.0, flags) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => open(path, needed, flags),
        other => other,
    }
}

/// Moves one item within a volume. `shown`: replace this file.
pub fn relocate(from: &Path, id: &Id, to: &Path, shown: Option<&Facts>) -> Step {
    place(&open_to_place(from)?, from, id, to, shown)
}

/// Same for a file that is to inherit the rights of its new folder instead of the old one's.
pub fn relocate_adopting(from: &Path, id: &Id, to: &Path, shown: Option<&Facts>) -> Step {
    let access = DELETE.0 | FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0;
    let access = access | READ_CONTROL.0 | WRITE_DAC.0;
    let Ok(file) = open(from, access, FILE_FLAG_OPEN_REPARSE_POINT.0) else {
        // We may not change its rights, or not even move it.
        return relocate(from, id, to, shown);
    };
    // Read at the old place; see `disk::adopt_rights`.
    let rights = Rights::of_open(&file);
    place(&file, from, id, to, shown)?;
    if let Ok(rights) = rights {
        // The file is where it belongs; like Explorer, do not make a fuss if only this fails.
        let _ = rights.adopt_open(&file);
    }
    Ok(())
}

fn place(file: &File, from: &Path, id: &Id, to: &Path, shown: Option<&Facts>) -> Step {
    if id_of(file)? != *id {
        return Err(Trouble::Other(CHANGED.into()));
    }
    match shown {
        None => rename_new(file, to),
        Some(shown) => {
            if !id.is_known() {
                let text =
                    "This drive cannot tell its files apart reliably, so nothing was replaced.";
                return Err(Trouble::Other(text.into()));
            }
            may_replace(from, to, shown)?;
            put_over(file, from, to, shown)
        }
    }
}

/// A file under a temporary name next to its final place. Whatever goes wrong, it does not stay behind: the permission to
/// delete it comes with the handle, before it gets any permissions of its own.
pub struct Temporary {
    path: PathBuf,
    file: File,
    placed: bool,
}

impl Temporary {
    /// Takes charge of a file just copied to `path`.
    pub fn adopt(path: PathBuf) -> Result<Self, Trouble> {
        let file = patiently(|| Ok(open_to_place(&path)?));
        Self::with(path, file)
    }

    /// Same for a file with lent rights, which end when it gets its place. `id`: what was created there.
    pub fn adopt_lent(path: PathBuf, id: &Id) -> Result<Self, Trouble> {
        let access = DELETE.0 | WRITE_DAC.0 | FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0;
        let file = patiently(|| Ok(open(&path, access, FILE_FLAG_OPEN_REPARSE_POINT.0)?));
        if let Ok(file) = &file
            && id_of(file)? != *id
        {
            return Err(Trouble::Other(CHANGED.into()));
        }
        Self::with(path, file)
    }

    fn with(path: PathBuf, file: Result<File, Trouble>) -> Result<Self, Trouble> {
        match file {
            Ok(file) => Ok(Self {
                path,
                file,
                placed: false,
            }),
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                Err(e)
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Under its final name, if that is free.
    pub fn place_new(mut self, to: &Path) -> Step {
        rename_new(&self.file, to)?;
        self.placed = true;
        Ok(())
    }

    /// Same with `lent` rights. At every moment the file either can be deleted or is complete.
    pub fn place_lent(mut self, to: &Path, lent: &Lent) -> Step {
        rename_new(&self.file, to)?;
        self.placed = true;
        // If only this fails, its owner may do more with the file than others, which is no reason to make a fuss.
        let _ = lent.usual.put_on(&self.file);
        Ok(())
    }

    /// In the place of the file that was shown. `keep_identity`: with its creation time and permissions.
    pub fn place_over(mut self, to: &Path, shown: &Facts, keep_identity: bool) -> Step {
        if keep_identity && !shown.is_link && std::fs::symlink_metadata(to).is_ok() {
            // It may be gone by now, and then there is nothing to be handed over.
            once_deleted(to, || match disk::inherit_identity(&self.path, to) {
                Err(_) if is_gone(to) => Ok(()),
                other => other,
            })?;
        }
        put_over(&self.file, &self.path, to, shown)?;
        self.placed = true;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.placed {
            let _ = disk::dispose(&self.path, &self.file);
        }
    }
}

/// Something held per folder from the first of its items to the last, for threads working through them.
pub struct Holds<T> {
    slots: Vec<Hold<T>>,
}

struct Hold<T> {
    left: AtomicUsize,
    /// `None` inside: could not be held, which has been reported.
    held: Mutex<Option<Option<T>>>,
}

impl<T> Holds<T> {
    /// `items`: the folder of each item.
    pub fn new(folders: usize, items: impl Iterator<Item = usize>) -> Self {
        let mut slots: Vec<_> = (0..folders)
            .map(|_| Hold {
                left: AtomicUsize::new(0),
                held: Mutex::new(None),
            })
            .collect();
        for folder in items {
            *slots[folder].left.get_mut() += 1;
        }
        Self { slots }
    }

    /// Only the first failure is returned as such, however many items there are.
    pub fn hold(
        &self,
        folder: usize,
        get: impl FnOnce() -> Result<T, Trouble>,
    ) -> Result<(), Trouble> {
        let mut held = self.slots[folder].held.lock();
        match &*held {
            Some(Some(_)) => return Ok(()),
            Some(None) => return Err(Trouble::Reported),
            None => {}
        }
        match get() {
            Ok(value) => {
                *held = Some(Some(value));
                Ok(())
            }
            Err(e) => {
                *held = Some(None);
                // Not a matter of rights for the item at hand.
                Err(Trouble::Other(e.text()))
            }
        }
    }

    /// To be called once for each item.
    pub fn release(&self, folder: usize) {
        let slot = &self.slots[folder];
        if slot.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            slot.held.lock().take();
        }
    }
}

/// When this process was started: together with its number that is unique on this computer.
static STARTED: LazyLock<u64> = LazyLock::new(|| {
    // SAFETY: pseudo handle of the current process.
    started(unsafe { GetCurrentProcess() }).unwrap_or(0)
});

fn started(process: windows::Win32::Foundation::HANDLE) -> Option<u64> {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exit, kernel, user] = &mut other;
    // SAFETY: valid handle; pointers to live locals.
    unsafe { GetProcessTimes(process, &mut created, exit, kernel, user) }.ok()?;
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Tells this computer from others that use the same shared folder. Not its name, but a number made of it.
static COMPUTER: LazyLock<u32> = LazyLock::new(|| {
    let name = std::env::var_os("COMPUTERNAME").unwrap_or_default();
    name.as_encoded_bytes()
        .iter()
        .fold(0x811c_9dc5, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
        })
});

const PREFIX: &str = "~copy-";
const SUFFIX: &str = ".tmp";

fn name_of(computer: u32, process: u32, start: u64, number: u64) -> String {
    format!("{PREFIX}{computer:08x}-{process:x}-{start:016x}-{number:x}{SUFFIX}")
}

pub fn temporary_name() -> String {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    name_of(
        *COMPUTER,
        std::process::id(),
        *STARTED,
        NUMBER.fetch_add(1, Ordering::Relaxed),
    )
}

/// Left behind by a process of ours that no longer exists.
fn is_stale(name: &str) -> bool {
    let parts: Option<Vec<&str>> = name
        .strip_prefix(PREFIX)
        .and_then(|n| n.strip_suffix(SUFFIX))
        .map(|n| n.split('-').collect());
    let Some([_, process, start, number]) = parts.as_deref() else {
        return false;
    };
    let hex = |s: &str| u64::from_str_radix(s, 16).ok();
    let (Some(process), Some(start), Some(number)) = (hex(process), hex(start), hex(number)) else {
        return false;
    };
    let Ok(process) = u32::try_from(process) else {
        return false;
    };
    // Exactly as this computer would write it, and with everything needed to judge it.
    if start == 0
        || *STARTED == 0
        || std::env::var_os("COMPUTERNAME").is_none()
        || name != name_of(*COMPUTER, process, start, number)
    {
        return false;
    }
    // SAFETY: plain call; the handle is closed below.
    match unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            process,
        )
    } {
        Ok(handle) => {
            // SAFETY: we own the handle; `OwnedHandle` closes it.
            let _close = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            // Another process with the number of ours, or ours after its end (somebody may still hold on to it).
            // SAFETY: the handle is open and allows waiting.
            started(handle).is_some_and(|now| now != start)
                || unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0
        }
        // "Invalid parameter": there is no such process. Anything else leaves doubts.
        Err(e) => WIN32_ERROR::from_error(&e) == Some(ERROR_INVALID_PARAMETER),
    }
}

/// Removes unfinished copies that a killed or crashed process of ours has left in `folder` (of this computer).
pub fn clean_up(folder: &Path) {
    let Ok(entries) = disk::find(&folder.join(format!("{PREFIX}*{SUFFIX}"))) else {
        return;
    };
    for name in entries {
        if name.to_str().is_some_and(is_stale) {
            let path = folder.join(name);
            if let Ok(facts) = facts(&path, false)
                && !facts.is_dir()
                && !facts.is_link
            {
                let _ = delete(&path, &facts.id);
            }
        }
    }
}

/// Where a folder does not even let the creator of a file delete it, an incomplete one could not be removed if this process
/// came to a sudden end. So its owner gets full rights to it from the first moment until it is complete.
#[derive(Clone, Debug)]
pub struct Lent {
    /// The rights every new file gets in the folder.
    usual: Arc<StoredRights>,
    /// Those, and full rights for the owner.
    more: Arc<StoredRights>,
}

impl Lent {
    fn in_folder(folder: &Path) -> Result<Self, Trouble> {
        // Of this one nothing but the rights is of interest. It is never seen by anybody.
        let path = folder.join(temporary_name());
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(DELETE.0 | READ_CONTROL.0)
            .open(&path)?;
        let usual = StoredRights::of(&file);
        disk::dispose(&path, &file)?;
        let usual = usual?;
        let this = Self {
            more: Arc::new(usual.with_owner()?),
            usual: Arc::new(usual),
        };
        // Not on every server does this have the effect it should. If it has not, the file still goes with its handle.
        let path = folder.join(temporary_name());
        let access = DELETE.0 | READ_CONTROL.0 | WRITE_DAC.0;
        let file = disk::create_with(&path, access, &this.more)?;
        #[cfg(test)]
        super::change_tests::created(&path);
        let allowed = !is_denied(&open(&path, Self::NEEDED, 0));
        // Some servers make something else of the rights they are given.
        let given_back = this.usual.put_on(&file).is_ok()
            && StoredRights::of(&file).is_ok_and(|now| now == *this.usual);
        disk::dispose(&path, &file)?;
        if allowed && given_back {
            Ok(this)
        } else {
            Err(Trouble::Denied)
        }
    }

    /// All that is done with a file that has these rights.
    const NEEDED: u32 = DELETE.0
        | WRITE_DAC.0
        | FILE_GENERIC_READ.0
        | FILE_GENERIC_WRITE.0
        | FILE_WRITE_ATTRIBUTES.0;

    /// Creates the empty file `path`.
    pub fn create(&self, path: &Path) -> Result<File, Trouble> {
        let file = disk::create_with(path, DELETE.0 | FILE_READ_ATTRIBUTES.0, &self.more)?;
        #[cfg(test)]
        super::change_tests::created(path);
        Ok(file)
    }
}

/// What can be done with an unfinished file in a folder.
#[derive(Clone, Debug)]
pub enum Unfinished {
    /// We may rename and delete it.
    Removable,
    /// Only if it is created in this way.
    WithLentRights(Lent),
    /// It could not be got rid of, so there must be none under a temporary name.
    Stuck,
}

/// Tried out, because rights can be more complicated than one would think.
pub fn unfinished_in(folder: &Path) -> Unfinished {
    if can_undo_creation(folder) {
        return Unfinished::Removable;
    }
    match Lent::in_folder(folder) {
        Ok(lent) => Unfinished::WithLentRights(lent),
        Err(_) => Unfinished::Stuck,
    }
}

/// Whether files we create in `folder` can be renamed and deleted by us.
fn can_undo_creation(folder: &Path) -> bool {
    let path = folder.join(temporary_name());
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0);
    let Ok(file) = options.open(&path) else {
        return false;
    };
    // Whoever creates a file may do anything through that first handle. Its permissions only count for the next one.
    let allowed = !is_denied(&open(&path, DELETE.0 | FILE_READ_ATTRIBUTES.0, 0));
    disk::dispose(&path, &file).is_ok() && allowed
}

/// A virus scanner that has the file open for a moment does not count: rights are checked before that.
fn is_denied(opened: &std::io::Result<File>) -> bool {
    opened
        .as_ref()
        .is_err_and(|e| !is(e, ERROR_SHARING_VIOLATION))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::{HARD_LINKS, LINKS, missing, names, temp, write};
    use std::fs;

    /// The way for drives that do not tell the path of an open file gives the same answers.
    #[test]
    fn own_paths_can_be_found_by_name() {
        let (_t, d) = temp();
        write(&d.join("Some Folder/File.txt"), "x");
        let shouted = d.join("SOME FOLDER/FILE.TXT");
        assert_eq!(
            own_path_by_name(&shouted),
            own_path(&d.join("Some Folder/File.txt"))
        );
        assert_eq!(own_path_by_name(&d.join("nothing")), None);
        assert_eq!(disk::stored_name(&shouted), Some("File.txt".into()));
        assert_eq!(disk::stored_name(&d.join("Some*")), None);
    }

    #[test]
    fn entries_have_the_facts_of_the_items() {
        if missing(LINKS) {
            return;
        }
        let (_t, d) = temp();
        for i in 0..300 {
            write(
                &d.join(format!("a file with a longer name {i}")),
                &"x".repeat(i),
            );
        }
        write(&d.join("dir/x"), "x");
        assert!(crate::ops::fidelity::tool(
            "cmd",
            &[
                "/c",
                "mklink",
                "/J",
                d.join("link").to_str().unwrap(),
                d.join("dir").to_str().unwrap()
            ]
        ));
        let pinned = pin(&d, None, false).unwrap();
        let entries = pinned.entries(&d).unwrap();
        assert_eq!(entries.len(), 302);
        for entry in entries.iter().chain(&entries_one_by_one(&d).unwrap()) {
            let real = facts(&d.join(&entry.name), false).unwrap();
            assert_eq!(
                (entry.facts.id, entry.facts.size, entry.facts.is_link),
                (real.id, real.size, real.is_link)
            );
            assert_eq!(entry.facts.is_link, entry.name == "link");
        }
        assert!(pin(&d.join("link"), None, false).is_err());
        assert_eq!(
            pin(&d.join("link"), None, true).unwrap().facts.id,
            facts(&d.join("dir"), false).unwrap().id
        );
        // Neither the folder nor the one above it can be exchanged now.
        let inner = pin(&d.join("dir"), None, false).unwrap();
        assert!(fs::rename(d.join("dir"), d.join("other")).is_err());
        assert!(fs::rename(&d, d.with_extension("other")).is_err());
        write(&d.join("dir/y"), "y");
        fs::rename(d.join("dir/y"), d.join("dir/z")).unwrap();
        drop(inner);
        drop(pinned);
        fs::rename(d.join("dir"), d.join("other")).unwrap();
        fs::remove_dir(d.join("link")).unwrap();
    }

    #[test]
    fn own_paths_tell_entries_apart() {
        if missing(HARD_LINKS | LINKS) {
            return;
        }
        let (_t, d) = temp();
        let a = write(&d.join("Some Folder/a.txt"), "a");
        fs::hard_link(&a, d.join("Some Folder/b.txt")).unwrap();
        crate::ops::safety_tests::junction(&d.join("link"), &d.join("Some Folder"));
        let same = |x: &str, y: &str| same_entry(&d.join(x), &d.join(y));
        assert_eq!(same("Some Folder/a.txt", "SOME folder/A.TXT"), Some(true));
        assert_eq!(same("Some Folder/a.txt", "link/a.txt"), Some(true));
        assert_eq!(same("Some Folder/a.txt", "Some Folder/b.txt"), Some(false));
        assert_eq!(same("Some Folder", "link"), Some(false));
        assert_eq!(same("Some Folder/x", "Some Folder/X"), None);
        assert_eq!(same("nothing", "nothing"), Some(true));
        assert!(!is_case_sensitive(&d) && !is_case_sensitive(&d.join("nothing")));
    }

    /// Creating symbolic links needs a right that is missing on most computers, hence only the decision is tested.
    #[test]
    fn links_must_not_replace_what_they_lead_to() {
        let (_t, d) = temp();
        let of = |name: &str| facts(&write(&d.join(name), name), false).unwrap();
        let (file, other, link) = (of("file"), of("other"), of("link"));
        // Onto the file, onto another link to it, onto anything else, and a file onto a link to it.
        assert!(leads_to(Some(&file), &file, None));
        assert!(leads_to(Some(&file), &link, Some(&file)));
        assert!(
            !leads_to(Some(&file), &other, None) && !leads_to(Some(&file), &link, Some(&other))
        );
        assert!(!leads_to(None, &link, Some(&file)));
    }

    #[test]
    fn only_the_known_item_is_touched() {
        let (_t, d) = temp();
        let (a, b) = (write(&d.join("a"), "a"), write(&d.join("b"), "b"));
        let (fa, fb) = (facts(&a, false).unwrap(), facts(&b, false).unwrap());
        assert!(delete(&a, &fb.id).is_err() && a.exists());
        assert!(relocate(&a, &fb.id, &d.join("c"), None).is_err());
        assert_eq!(relocate(&a, &fa.id, &b, None), Err(Trouble::Exists));
        fs::write(&b, "changed").unwrap();
        assert_eq!(relocate(&a, &fa.id, &b, Some(&fb)), Err(Trouble::Exists));
        assert!(delete_unchanged(&b, &fb, true, || Ok(true)).is_err() && b.exists());
        // Changed, whatever the date says, if the drive can tell. Not within the same step of the clock.
        let old = facts(&b, false).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        disk::set_attributes(&b, 0x21).unwrap();
        if old.changed != 0 {
            let asked = relocate(&a, &fa.id, &b, Some(&old));
            assert_eq!(asked, Err(Trouble::Exists));
        }
        let mut fb = facts(&b, false).unwrap();
        asked_again(&mut fb, Some(&old));
        assert_eq!(fb.changed, 0);
        // While somebody writes to it, it is left alone.
        let writer = OpenOptions::new().append(true).open(&a).unwrap();
        assert!(delete_unchanged(&a, &fa, true, || Ok(true)).is_err());
        drop(writer);
        relocate(&a, &fa.id, &b, Some(&fb)).unwrap();
        assert_eq!(
            (names(&d), fs::read(&b).unwrap()),
            (vec!["b".to_owned()], b"a".to_vec())
        );
        assert!(
            relocate(&b, &fa.id, &b, Some(&fa)).is_err(),
            "replaced itself"
        );
        // Its name, rights or attributes have changed: the contents decide.
        assert!(delete_unchanged(&b, &fa, true, || Ok(false)).is_err() && b.exists());
        delete_unchanged(&b, &fa, true, || Ok(true)).unwrap();
        // Nothing has happened to this one, so nobody needs to read it, if the drive can tell.
        let c = write(&d.join("c"), "c");
        let fc = facts(&c, false).unwrap();
        delete_unchanged(&c, &fc, true, || Ok(fc.changed == 0)).unwrap();
        assert!(names(&d).is_empty());
    }

    #[test]
    fn temporary_files() {
        let (_t, d) = temp();
        let name = temporary_name();
        assert!(!is_stale(&name), "{name}");
        // The same process number, but another start.
        let gone = name_of(*COMPUTER, std::process::id(), *STARTED - 1, 1);
        assert!(is_stale(&gone) && is_stale(&name_of(*COMPUTER, 0xffff_fff0, *STARTED, 1)));
        let elsewhere = name_of(!*COMPUTER, 0xffff_fff0, *STARTED, 1);
        let odd = gone.replace(".tmp", ".TMP");
        for other in [
            &*elsewhere,
            &odd,
            "~copy-1.tmp",
            "~copy-1-2-3-4.tmp",
            "~copy-.tmp",
            "~copy----.tmp",
            "x.tmp",
        ] {
            assert!(!is_stale(other), "{other}");
        }
        for n in [&*name, &gone, "~copy-1-2-3.tmp", "~copy-mine.tmp", "x"] {
            write(&d.join(n), n);
        }
        clean_up(&d);
        let mut left = [&*name, "~copy-1-2-3.tmp", "~copy-mine.tmp", "x"].map(str::to_owned);
        left.sort();
        assert_eq!(names(&d), left);
        drop(Temporary::adopt(d.join(&name)).unwrap());
        assert!(!d.join(&name).exists());
        assert!(can_undo_creation(&d));
        assert_eq!(names(&d).len(), 3);
    }
}
