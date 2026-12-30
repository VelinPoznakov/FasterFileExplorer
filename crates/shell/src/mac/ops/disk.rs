//! The system calls behind the file operations. All of them work on a name in an open folder: whatever happens to the path of
//! that folder in the meantime, the item stays the one that was looked at. Nothing here follows a symbolic link.
use std::ffi::{CStr, CString, OsStr, OsString, c_int, c_uint, c_void};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::SystemTime;

pub const NOT_FOUND: &str =
    "This item could not be found. It may have been moved, renamed or deleted.";
pub const EXISTS: &str = "There is already an item with this name in this location.";
pub const CHANGED: &str =
    "This item was changed or replaced by another program in the meantime. It was left alone.";
pub const LOCKED: &str = "This item is locked. Unlock it in the Finder first.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The name is taken.
    Exists,
    /// The user has stopped the operation.
    Cancelled,
    /// Error number of the system.
    Os(i32),
    Text(String),
}

pub type Result<T> = std::result::Result<T, Trouble>;

impl From<&str> for Trouble {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

impl From<io::Error> for Trouble {
    fn from(e: io::Error) -> Self {
        match e.raw_os_error() {
            Some(libc::EEXIST) => Self::Exists,
            Some(code) => Self::Os(code),
            None => Self::Text(e.to_string()),
        }
    }
}

impl Trouble {
    pub fn text(&self) -> String {
        let code = match self {
            Self::Exists => return EXISTS.into(),
            Self::Cancelled => return "The operation was cancelled.".into(),
            Self::Text(text) => return text.clone(),
            Self::Os(code) => *code,
        };
        match code {
            libc::ENOENT => NOT_FOUND,
            // The file system says no, or the rights of the user.
            libc::EACCES => "Access was denied.",
            // macOS says no: a folder that programs need permission for, or a part of the system.
            libc::EPERM => {
                "macOS did not allow this. You can give this app access in System Settings, under Privacy & Security."
            }
            libc::EROFS => "This disk can only be read, not changed.",
            libc::ENOSPC | libc::EDQUOT => "There is not enough space on the destination disk.",
            libc::EFBIG => "The file is too large for the destination file system.",
            libc::ENAMETOOLONG => "The name is too long.",
            libc::EILSEQ => "The name is not valid there.",
            libc::EBUSY => "The item is in use by another program.",
            libc::ENOTEMPTY => "The folder is not empty.",
            // A link or a file is where a folder was, or the other way round.
            libc::ELOOP | libc::ENOTDIR | libc::EISDIR => CHANGED,
            libc::EXDEV => "This item cannot be moved there. Copy it instead.",
            libc::EIO | libc::ENXIO | libc::ENODEV => "The disk could not be read or written.",
            libc::ENOTCONN | libc::ESTALE | libc::EHOSTDOWN | libc::ENETDOWN | libc::ETIMEDOUT => {
                "The network connection was lost."
            }
            libc::ENOTSUP | libc::EOPNOTSUPP => "The destination cannot store it.",
            code => return io::Error::from_raw_os_error(code).to_string(),
        }
        .into()
    }

    /// The volume does not know this function.
    pub fn is_unsupported(&self) -> bool {
        matches!(
            self,
            Self::Os(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOTTY | libc::ENOSYS)
        )
    }
    pub fn is_gone(&self) -> bool {
        *self == Self::Os(libc::ENOENT)
    }
    pub fn is_full(&self) -> bool {
        matches!(self, Self::Os(libc::ENOSPC | libc::EDQUOT))
    }
}

fn last() -> Trouble {
    io::Error::last_os_error().into()
}

/// The result of a call that reports a failure as -1. Repeated if a signal has interrupted it.
fn check(mut call: impl FnMut() -> c_int) -> Result<c_int> {
    loop {
        let result = call();
        if result >= 0 {
            return Ok(result);
        }
        match last() {
            Trouble::Os(libc::EINTR) => {}
            e => return Err(e),
        }
    }
}

fn check_size(mut call: impl FnMut() -> isize) -> Result<usize> {
    loop {
        if let Ok(size) = usize::try_from(call()) {
            return Ok(size);
        }
        match last() {
            Trouble::Os(libc::EINTR) => {}
            e => return Err(e),
        }
    }
}

fn c(name: &OsStr) -> Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| "The name is not valid there.".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time {
    pub seconds: i64,
    pub nanoseconds: i64,
}

impl Time {
    /// `None`: before 1970.
    pub fn of(time: SystemTime) -> Option<Self> {
        let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        Some(Self {
            seconds: i64::try_from(since.as_secs()).ok()?,
            nanoseconds: since.subsec_nanos().into(),
        })
    }
    fn spec(self) -> libc::timespec {
        libc::timespec {
            tv_sec: self.seconds,
            tv_nsec: self.nanoseconds,
        }
    }
    /// FILETIME ticks, as everywhere in the program; 0 = out of range.
    pub fn ticks(self) -> u64 {
        self.seconds
            .checked_add(11_644_473_600)
            .and_then(|s| {
                s.checked_mul(10_000_000)?
                    .checked_add(self.nanoseconds / 100)
            })
            .and_then(|t| u64::try_from(t).ok())
            .unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Link,
    /// Pipes, sockets and devices.
    Special,
}

/// What the system says about an item, not about what a link leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub kind: Kind,
    pub device: i32,
    pub inode: u64,
    pub links: u32,
    pub mode: u16,
    pub flags: u32,
    pub size: u64,
    /// Space really taken, in units of 512 bytes.
    pub blocks: u64,
    pub accessed: Time,
    pub modified: Time,
    /// Last change of anything, also of rights or the name.
    pub touched: Time,
    pub created: Time,
}

/// Contents are in the cloud and downloaded when read. Missing from `libc`, as the next one.
pub const SF_DATALESS: u32 = 0x4000_0000;
/// Protected by the system.
const SF_RESTRICTED: u32 = 0x0008_0000;

impl Facts {
    fn of(s: &libc::stat) -> Self {
        let kind = match s.st_mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFDIR => Kind::Dir,
            libc::S_IFLNK => Kind::Link,
            _ => Kind::Special,
        };
        let time = |seconds, nanoseconds| Time {
            seconds,
            nanoseconds,
        };
        Self {
            kind,
            device: s.st_dev,
            inode: s.st_ino,
            links: s.st_nlink.into(),
            mode: s.st_mode & 0o7777,
            flags: s.st_flags,
            size: u64::try_from(s.st_size).unwrap_or(0),
            blocks: u64::try_from(s.st_blocks).unwrap_or(0),
            accessed: time(s.st_atime, s.st_atime_nsec),
            modified: time(s.st_mtime, s.st_mtime_nsec),
            touched: time(s.st_ctime, s.st_ctime_nsec),
            created: time(s.st_birthtime, s.st_birthtime_nsec),
        }
    }
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }
    pub fn id(&self) -> (i32, u64) {
        (self.device, self.inode)
    }
    /// The same item. `lasting`: see `Volume::lasting_ids`; without these, only its kind can be compared.
    pub fn is_same_item(&self, before: &Self, lasting: bool) -> bool {
        self.kind == before.kind && (!lasting || self.id() == before.id())
    }
    /// The same item with the same contents. Giving it another name makes no difference.
    pub fn has_same_content(&self, before: &Self, lasting: bool) -> bool {
        self.is_same_item(before, lasting)
            && self.size == before.size
            && self.modified == before.modified
    }
    /// Nothing about the item has changed, as far as the system knows.
    pub fn is_unchanged(&self, before: &Self, lasting: bool) -> bool {
        self.has_same_content(before, lasting) && self.touched == before.touched
    }
    /// The user or an administrator has forbidden all changes.
    pub fn is_locked(&self) -> bool {
        self.flags & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND)
            != 0
    }
    /// A better reason for a failure than the number alone.
    pub fn explain(&self, trouble: Trouble) -> Trouble {
        match trouble {
            Trouble::Os(libc::EPERM) if self.is_locked() => LOCKED.into(),
            Trouble::Os(libc::EPERM) if self.flags & SF_RESTRICTED != 0 => {
                "macOS protects this item. It cannot be changed.".into()
            }
            other => other,
        }
    }
}

/// What a volume can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub file_system: String,
    /// Bytes that are free for this user.
    pub free: u64,
    /// Whether it keeps extended attributes itself. Elsewhere the system puts them into a second file, `._name`.
    pub attributes: bool,
    /// Whether the number of a file stays the same. FAT derives it from the place on the disk.
    pub lasting_ids: bool,
    /// Whether `How::New` and `How::Swap` can be relied on. FAT32 reports success for the latter, and replaces the item.
    pub exclusive_renames: bool,
    pub swaps: bool,
    /// Not on another computer.
    pub local: bool,
}

/// How a name is changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Fails if the new name is taken.
    New,
    /// Both items exist and exchange their names.
    Swap,
    /// Whatever has the new name is gone afterwards.
    Over,
}

/// An open folder.
pub struct Dir(OwnedFd);

fn open_at(folder: RawFd, name: &CStr, flags: c_int, mode: c_uint) -> Result<OwnedFd> {
    let flags = flags | libc::O_CLOEXEC;
    // SAFETY: NUL-terminated name.
    let fd = check(|| unsafe { libc::openat(folder, name.as_ptr(), flags, mode) })?;
    // SAFETY: a new descriptor that is ours alone.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A folder that may not be read can still be worked in, provided that one knows the names.
fn open_folder(folder: RawFd, name: &CStr, flags: c_int) -> Result<Dir> {
    let open = |access| open_at(folder, name, access | libc::O_DIRECTORY | flags, 0);
    open(libc::O_RDONLY)
        .or_else(|e| match e {
            Trouble::Os(libc::EACCES | libc::EPERM) => open(libc::O_SEARCH).map_err(|_| e),
            e => Err(e),
        })
        .map(Dir)
}

impl Dir {
    /// Here, links in the path are followed: this is the way that the user has chosen.
    pub fn open(path: &Path) -> Result<Self> {
        open_folder(libc::AT_FDCWD, &c(path.as_os_str())?, 0)
    }
    /// A folder in this one, which must not be a link.
    pub fn child(&self, name: &OsStr) -> Result<Self> {
        open_folder(self.fd(), &c(name)?, libc::O_NOFOLLOW)
    }
    /// The same, if it is still the folder that was seen.
    pub fn known_child(&self, name: &OsStr, seen: &Facts) -> Result<Self> {
        let dir = self.child(name)?;
        if dir.facts()?.id() != seen.id() {
            return Err(CHANGED.into());
        }
        Ok(dir)
    }
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
    pub fn raw(&self) -> &OwnedFd {
        &self.0
    }
    pub fn facts(&self) -> Result<Facts> {
        facts(&self.0)
    }

    pub fn stat(&self, name: &OsStr) -> Result<Facts> {
        let name = c(name)?;
        let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: NUL-terminated name; the structure is only read after the call has filled it.
        check(|| unsafe {
            libc::fstatat(
                self.fd(),
                name.as_ptr(),
                info.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: filled by the call.
        Ok(Facts::of(unsafe { info.assume_init_ref() }))
    }
    /// `None`: there is nothing of this name.
    pub fn look(&self, name: &OsStr) -> Result<Option<Facts>> {
        match self.stat(name) {
            Ok(facts) => Ok(Some(facts)),
            Err(e) if e.is_gone() => Ok(None),
            Err(e) => Err(e),
        }
    }
    /// What cannot be examined counts as taken.
    pub fn is_taken(&self, name: &OsStr) -> bool {
        !matches!(self.look(name), Ok(None))
    }

    /// The names in this folder, in the order of the bytes.
    pub fn names(&self) -> Result<Vec<OsString>> {
        /// Closes the stream and the descriptor in it.
        struct Stream(*mut libc::DIR);
        impl Drop for Stream {
            fn drop(&mut self) {
                // SAFETY: opened by us and not used afterwards.
                unsafe { libc::closedir(self.0) };
            }
        }
        // Another descriptor, because reading moves its position, and because this one may not be allowed to read.
        let fd = open_at(self.fd(), c".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
        // SAFETY: a valid descriptor.
        let stream = unsafe { libc::fdopendir(fd.as_raw_fd()) };
        if stream.is_null() {
            return Err(last());
        }
        let stream = Stream(stream);
        // Belongs to the stream now.
        std::mem::forget(fd);
        let mut names = Vec::new();
        loop {
            // SAFETY: the way to tell the end from a failure; `stream` is open, and `entry` is valid until the next call.
            let entry = unsafe {
                *libc::__error() = 0;
                libc::readdir(stream.0)
            };
            if entry.is_null() {
                match io::Error::last_os_error().raw_os_error() {
                    None | Some(0) => break,
                    Some(code) => return Err(Trouble::Os(code)),
                }
            }
            // SAFETY: the system ends the name with a zero inside of the field.
            let name = unsafe { CStr::from_ptr((&raw const (*entry).d_name).cast()) };
            if !matches!(name.to_bytes(), b"." | b"..") {
                names.push(OsStr::from_bytes(name.to_bytes()).to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    /// An existing file, to be read. Pipes and devices are not waited for.
    pub fn read(&self, name: &OsStr) -> Result<File> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        open_at(self.fd(), &c(name)?, flags, 0).map(File::from)
    }
    /// A new file. For nobody but the user until it is complete, unless `mode` says otherwise.
    pub fn create(&self, name: &OsStr, mode: c_uint) -> Result<File> {
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
        open_at(self.fd(), &c(name)?, flags, mode).map(File::from)
    }
    pub fn make_folder(&self, name: &OsStr, mode: u16) -> Result<()> {
        let name = c(name)?;
        // SAFETY: NUL-terminated name.
        check(|| unsafe { libc::mkdirat(self.fd(), name.as_ptr(), mode) }).map(drop)
    }
    pub fn make_link(&self, name: &OsStr, target: &OsStr) -> Result<()> {
        let (name, target) = (c(name)?, c(target)?);
        // SAFETY: NUL-terminated texts.
        check(|| unsafe { libc::symlinkat(target.as_ptr(), self.fd(), name.as_ptr()) }).map(drop)
    }
    /// Where a link leads.
    pub fn read_link(&self, name: &OsStr) -> Result<OsString> {
        let name = c(name)?;
        let mut target = vec![0u8; libc::PATH_MAX as usize + 1];
        // SAFETY: the buffer is passed with its length.
        let size = check_size(|| unsafe {
            libc::readlinkat(
                self.fd(),
                name.as_ptr(),
                target.as_mut_ptr().cast(),
                target.len(),
            )
        })?;
        target.truncate(size);
        Ok(OsString::from_vec(target))
    }

    /// A new file that shares its contents with `file` until one of them changes. Comes with everything but the ACL.
    pub fn clone_file(&self, file: &File, name: &OsStr) -> Result<()> {
        let name = c(name)?;
        // SAFETY: a valid descriptor and a NUL-terminated name.
        check(|| unsafe { libc::fclonefileat(file.as_raw_fd(), self.fd(), name.as_ptr(), 0) })
            .map(drop)
    }

    pub fn rename(&self, name: &OsStr, to: &Self, new: &OsStr, how: How) -> Result<()> {
        let (name, new) = (c(name)?, c(new)?);
        let flags = match how {
            How::New => libc::RENAME_EXCL,
            How::Swap => libc::RENAME_SWAP,
            How::Over => 0,
        };
        let (from, to) = (self.fd(), to.fd());
        // SAFETY: NUL-terminated names.
        check(|| unsafe {
            if flags == 0 {
                libc::renameat(from, name.as_ptr(), to, new.as_ptr())
            } else {
                libc::renameatx_np(from, name.as_ptr(), to, new.as_ptr(), flags)
            }
        })
        .map(drop)
    }

    /// Deletes one item for good; a folder only if it is empty.
    pub fn unlink(&self, name: &OsStr, is_dir: bool) -> Result<()> {
        let name = c(name)?;
        let flags = if is_dir { libc::AT_REMOVEDIR } else { 0 };
        // SAFETY: NUL-terminated name.
        check(|| unsafe { libc::unlinkat(self.fd(), name.as_ptr(), flags) }).map(drop)
    }

    /// The item itself, also if it is a link or a folder, for reading and changing what is said about it.
    pub fn item(&self, name: &OsStr) -> Result<File> {
        let flags = libc::O_RDONLY | libc::O_SYMLINK | libc::O_NONBLOCK;
        open_at(self.fd(), &c(name)?, flags, 0).map(File::from)
    }

    pub fn volume(&self) -> Result<Volume> {
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: the structure is only read after the call has filled it.
        check(|| unsafe { libc::fstatfs(self.fd(), info.as_mut_ptr()) })?;
        // SAFETY: filled by the call; the name ends with a zero inside of the field.
        let (info, name) = unsafe {
            let info = info.assume_init_ref();
            (info, CStr::from_ptr(info.f_fstypename.as_ptr()))
        };
        let capabilities = capabilities(self.fd());
        let has = |set: usize, bit: u32| {
            capabilities.is_some_and(|c| c.capabilities[set] & c.valid[set] & bit != 0)
        };
        Ok(Volume {
            file_system: name.to_string_lossy().into_owned(),
            free: info.f_bavail.saturating_mul(info.f_bsize.into()),
            attributes: has(1, libc::VOL_CAP_INT_EXTENDED_ATTR),
            lasting_ids: has(0, libc::VOL_CAP_FMT_PERSISTENTOBJECTIDS),
            exclusive_renames: has(1, libc::VOL_CAP_INT_RENAME_EXCL),
            swaps: has(1, libc::VOL_CAP_INT_RENAME_SWAP),
            local: info.f_flags & libc::MNT_LOCAL as u32 != 0,
        })
    }

    /// Makes sure that the names in this folder survive a power failure. `deep`: also everything the drive itself has not
    /// written yet, whichever files it belongs to.
    pub fn sync(&self, deep: bool) -> Result<()> {
        match sync(self.fd(), deep) {
            // Some disks cannot do that for folders. They write names at once.
            Err(e) if e.is_unsupported() => Ok(()),
            result => result,
        }
    }
}

pub fn facts(item: &impl AsRawFd) -> Result<Facts> {
    let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the structure is only read after the call has filled it.
    check(|| unsafe { libc::fstat(item.as_raw_fd(), info.as_mut_ptr()) })?;
    // SAFETY: filled by the call.
    Ok(Facts::of(unsafe { info.assume_init_ref() }))
}

fn sync(fd: RawFd, deep: bool) -> Result<()> {
    if deep {
        // SAFETY: plain call with a valid descriptor.
        match check(|| unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) }) {
            Err(e) if e.is_unsupported() => {}
            result => return result.map(drop),
        }
    }
    // SAFETY: as above.
    check(|| unsafe { libc::fsync(fd) }).map(drop)
}

/// Passes the contents on to the drive. `deep`: and has the drive write down everything it has got so far.
pub fn sync_file(file: &File, deep: bool) -> Result<()> {
    sync(file.as_raw_fd(), deep)
}

#[repr(C)]
struct Capabilities {
    length: u32,
    volume: libc::vol_capabilities_attr_t,
}

fn capabilities(fd: RawFd) -> Option<libc::vol_capabilities_attr_t> {
    let mut wanted = attributes(0);
    wanted.volattr = libc::ATTR_VOL_INFO | libc::ATTR_VOL_CAPABILITIES;
    let mut found = std::mem::MaybeUninit::<Capabilities>::zeroed();
    // SAFETY: both structures are laid out as documented and passed with their sizes; all zeroes are valid contents.
    unsafe {
        let result = libc::fgetattrlist(
            fd,
            (&raw mut wanted).cast(),
            found.as_mut_ptr().cast(),
            size_of::<Capabilities>(),
            0,
        );
        (result == 0).then(|| found.assume_init().volume)
    }
}

fn attributes(common: u32) -> libc::attrlist {
    libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: common,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    }
}

/// Times of creation, last change and last access. What the volume cannot store is left out.
pub fn set_times(item: &impl AsRawFd, facts: &Facts) -> Result<()> {
    let fd = item.as_raw_fd();
    let times = [facts.accessed.spec(), facts.modified.spec()];
    // SAFETY: two times, as the call expects.
    check(|| unsafe { libc::futimens(fd, times.as_ptr()) })?;
    // Afterwards, because an older time of change takes the time of creation along.
    let mut wanted = attributes(libc::ATTR_CMN_CRTIME);
    let mut created = facts.created.spec();
    // SAFETY: the list names one attribute, whose value is passed with its size.
    let result = check(|| unsafe {
        libc::fsetattrlist(
            fd,
            (&raw mut wanted).cast(),
            (&raw mut created).cast(),
            size_of::<libc::timespec>(),
            0,
        )
    });
    match result {
        Err(e) if !e.is_unsupported() => Err(e),
        _ => Ok(()),
    }
}

pub fn set_mode(item: &impl AsRawFd, mode: u16) -> Result<()> {
    // SAFETY: plain call.
    check(|| unsafe { libc::fchmod(item.as_raw_fd(), mode) }).map(drop)
}

pub fn set_flags(item: &impl AsRawFd, flags: u32) -> Result<()> {
    // SAFETY: plain call.
    check(|| unsafe { libc::fchflags(item.as_raw_fd(), flags) }).map(drop)
}

/// The list of who may do what, beyond the usual rights.
pub fn copy_acl(from: &impl AsRawFd, to: &impl AsRawFd) -> Result<()> {
    // SAFETY: two valid descriptors, no state.
    check(|| unsafe {
        libc::fcopyfile(
            from.as_raw_fd(),
            to.as_raw_fd(),
            std::ptr::null_mut(),
            libc::COPYFILE_ACL,
        )
    })
    .map(drop)
}

/// Removes that list, which could forbid even the owner to delete the item.
pub fn clear_acl(item: &impl AsRawFd) {
    // Missing from `libc`.
    const ACL_TYPE_EXTENDED: c_int = 0x100;
    unsafe extern "C" {
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> c_int;
        fn acl_set_fd_np(fd: c_int, acl: *mut c_void, kind: c_int) -> c_int;
    }
    // SAFETY: an empty list that is freed after its only use.
    unsafe {
        let empty = acl_init(0);
        if !empty.is_null() {
            acl_set_fd_np(item.as_raw_fd(), empty, ACL_TYPE_EXTENDED);
            acl_free(empty);
        }
    }
}

/// Names of the extended attributes, among them the resource fork.
pub fn attribute_names(item: &impl AsRawFd) -> Result<Vec<CString>> {
    let fd = item.as_raw_fd();
    loop {
        // SAFETY: a null buffer asks for the size.
        let size = match check_size(|| unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0, 0) })
        {
            Err(e) if e.is_unsupported() => return Ok(Vec::new()),
            size => size?,
        };
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut list = vec![0u8; size];
        // SAFETY: the buffer is passed with its length.
        match check_size(|| unsafe {
            libc::flistxattr(fd, list.as_mut_ptr().cast(), list.len(), 0)
        }) {
            // More have been added in between.
            Err(Trouble::Os(libc::ERANGE)) => {}
            Err(e) => return Err(e),
            Ok(size) => {
                list.truncate(size);
                let names = list.split(|&b| b == 0).filter(|n| !n.is_empty());
                return Ok(names.filter_map(|n| CString::new(n).ok()).collect());
            }
        }
    }
}

/// `None`: there is no such attribute.
pub fn attribute(item: &impl AsRawFd, name: &CStr) -> Result<Option<Vec<u8>>> {
    let fd = item.as_raw_fd();
    let get = |buffer: *mut c_void, size| {
        // SAFETY: the buffer is passed with its length; a null buffer asks for the size.
        check_size(|| unsafe { libc::fgetxattr(fd, name.as_ptr(), buffer, size, 0, 0) })
    };
    loop {
        let size = match get(std::ptr::null_mut(), 0) {
            Err(Trouble::Os(libc::ENOATTR)) => return Ok(None),
            size => size?,
        };
        let mut value = vec![0u8; size];
        match get(value.as_mut_ptr().cast(), size) {
            Err(Trouble::Os(libc::ERANGE)) => {}
            // Cut off or grown: once more.
            Ok(got) if got != size => {}
            result => return result.map(|_| Some(value)),
        }
    }
}

const RESOURCE_FORK: &CStr = c"com.apple.ResourceFork";

pub fn set_attribute(item: &impl AsRawFd, name: &CStr, value: &[u8]) -> Result<()> {
    /// Resource forks can be large, and have to be written in pieces then.
    const PIECE: usize = 1 << 20;
    let fd = item.as_raw_fd();
    let set = |piece: &[u8], position: u32| {
        // SAFETY: the value is passed with its length.
        check(|| unsafe {
            libc::fsetxattr(
                fd,
                name.as_ptr(),
                piece.as_ptr().cast(),
                piece.len(),
                position,
                0,
            )
        })
        .map(drop)
    };
    if name != RESOURCE_FORK || value.len() <= PIECE {
        return set(value, 0);
    }
    for (number, piece) in value.chunks(PIECE).enumerate() {
        let position = u32::try_from(number * PIECE).map_err(|_| Trouble::Os(libc::EFBIG))?;
        set(piece, position)?;
    }
    Ok(())
}

/// A folder may be open for every level of a tree. Programs started from the Finder get only 256 files.
pub fn allow_many_files() {
    const WANTED: libc::rlim_t = 8192;
    // SAFETY: plain calls with a structure that the first one fills.
    unsafe {
        let mut limit = std::mem::zeroed::<libc::rlimit>();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 && limit.rlim_cur < WANTED {
            limit.rlim_cur = WANTED.min(limit.rlim_max);
            libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
        }
    }
}
