//! Single file-system steps, each of which either happens completely or changes nothing. All paths are literal ones
//! (`\\?\`), so every name means itself.
use super::NOT_FOUND;
use crate::places::attributes;
use crate::util::{from_buf, message, verbatim};
use fx_core::entry::{ATTR_DIRECTORY, ATTR_READONLY};
use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::AtomicI32;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DIR_NOT_EMPTY, ERROR_DISK_FULL,
    ERROR_ELEVATION_REQUIRED, ERROR_ENCRYPTION_FAILED, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_HANDLE_DISK_FULL, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION,
    ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD, ERROR_REQUEST_ABORTED,
    ERROR_SHARING_VIOLATION, FILETIME, HANDLE, HLOCAL, LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce,
    GetSecurityDescriptorControl, INHERITED_ACE, OBJECT_INHERIT_ACE,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, COPYFILE2_EXTENDED_PARAMETERS, CopyFile2,
    CreateDirectoryW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, FileDispositionInfo,
    FileDispositionInfoEx, FileIdInfo, FindClose, FindFirstStreamW, FindNextStreamW,
    FindStreamInfoStandard, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetVolumeInformationW, GetVolumePathNameW, MOVE_FILE_FLAGS,
    MOVEFILE_REPLACE_EXISTING, MoveFileExW, PCOPYFILE2_PROGRESS_ROUTINE, SetFileAttributesW,
    SetFileInformationByHandle, SetFileTime, WIN32_FIND_STREAM_DATA,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT,
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
    StorageDeviceSeekPenaltyProperty,
};
use windows::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows::core::{BOOL, Error, HSTRING};

/// Why a step did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The target name is taken.
    Exists,
    /// Administrator rights might help.
    Denied,
    /// No space left.
    Full,
    Cancelled,
    Other(String),
}

impl From<Error> for Trouble {
    fn from(e: Error) -> Self {
        match WIN32_ERROR::from_error(&e) {
            Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS) => Self::Exists,
            Some(
                ERROR_ACCESS_DENIED
                | ERROR_ELEVATION_REQUIRED
                | ERROR_PRIVILEGE_NOT_HELD
                | ERROR_ENCRYPTION_FAILED,
            ) => Self::Denied,
            Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL) => Self::Full,
            Some(ERROR_REQUEST_ABORTED) => Self::Cancelled,
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => {
                Self::Other("The item is in use by another program.".into())
            }
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => Self::Other(NOT_FOUND.into()),
            _ => Self::Other(message(&e)),
        }
    }
}

impl From<std::io::Error> for Trouble {
    fn from(e: std::io::Error) -> Self {
        Error::from(e).into()
    }
}

impl Trouble {
    pub fn text(&self) -> String {
        match self {
            Self::Exists => super::EXISTS.into(),
            Self::Denied => "Access was denied.".into(),
            Self::Full => "There is not enough space on the destination disk.".into(),
            Self::Cancelled => "The operation was cancelled.".into(),
            Self::Other(text) => text.clone(),
        }
    }
}

type Step = std::result::Result<(), Trouble>;

fn open(path: &Path, access: u32, flags: u32) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | flags)
        .open(path)
}

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

/// Copies one file with all its streams, attributes and the modification time. The target must not exist. An unfinished
/// target is removed by the system. `cancel`: non-zero stops the copy.
pub fn copy_new(
    from: &Path,
    to: &Path,
    cancel: &AtomicI32,
    routine: PCOPYFILE2_PROGRESS_ROUTINE,
    context: *mut c_void,
) -> Step {
    let parameters = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
        pfCancel: cancel.as_ptr().cast::<BOOL>(),
        pProgressRoutine: routine,
        pvCallbackContext: context,
    };
    // SAFETY: strings, parameters and context outlive the call; the system only reads the cancel flag.
    let result = unsafe { CopyFile2(&HSTRING::from(from), &HSTRING::from(to), Some(&parameters)) };
    result.map_err(|e| match e.into() {
        // An existing folder of that name is reported as denied access.
        Trouble::Denied if attributes(to).is_some() => Trouble::Exists,
        other => other,
    })
}

/// Has the data written to the disk itself. Needs write access, which the read-only attribute denies.
pub fn flush(path: &Path) -> Step {
    let attrs = attributes(path).unwrap_or_default();
    let read_only = attrs & ATTR_READONLY != 0;
    if read_only {
        set_attributes(path, attrs & !ATTR_READONLY)?;
    }
    let result = OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|f| f.sync_all());
    if read_only {
        set_attributes(path, attrs)?;
    }
    Ok(result?)
}

/// Moves `from` to the free name `to` on the same volume. Never replaces anything.
pub fn rename_new(from: &Path, to: &Path) -> Step {
    // SAFETY: valid strings.
    let result =
        unsafe { MoveFileExW(&HSTRING::from(from), &HSTRING::from(to), MOVE_FILE_FLAGS(0)) };
    result.map_err(|e| match e.into() {
        Trouble::Denied if attributes(to).is_some() => Trouble::Exists,
        other => other,
    })
}

/// Atomically puts the file `from` in the place of the existing file `to`, which may be read-only.
pub fn rename_over(from: &Path, to: &Path) -> Step {
    // The system calls a target in use "access denied", which would lead to a pointless question for more rights.
    drop(open(
        to,
        DELETE.0 | FILE_READ_ATTRIBUTES.0,
        FILE_FLAG_OPEN_REPARSE_POINT.0,
    )?);
    let (from, target) = (HSTRING::from(from), HSTRING::from(to));
    // SAFETY: valid strings.
    let replace = || unsafe { MoveFileExW(&from, &target, MOVEFILE_REPLACE_EXISTING) };
    let Err(error) = replace() else { return Ok(()) };
    let Some(attrs) = attributes(to).filter(|a| a & ATTR_READONLY != 0 && a & ATTR_DIRECTORY == 0)
    else {
        return Err(error.into());
    };
    set_attributes(to, attrs & !ATTR_READONLY)?;
    replace().map_err(|e| {
        let _ = set_attributes(to, attrs);
        e.into()
    })
}

pub fn set_attributes(path: &Path, attrs: u32) -> Step {
    // Zero is not allowed; "normal" stands for no attributes.
    let attrs = if attrs == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        FILE_FLAGS_AND_ATTRIBUTES(attrs)
    };
    // SAFETY: valid string.
    unsafe { SetFileAttributesW(&HSTRING::from(path), attrs) }?;
    Ok(())
}

/// New folder that inherits its permissions from the one it is in.
pub fn make_folder(path: &Path) -> Step {
    // SAFETY: valid string.
    unsafe { CreateDirectoryW(&HSTRING::from(path), None) }?;
    Ok(())
}

pub fn set_modified(path: &Path, ticks: u64) -> Step {
    let time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let file = open(path, FILE_WRITE_ATTRIBUTES.0, 0)?;
    // SAFETY: the handle is open with the necessary right.
    unsafe { SetFileTime(handle(&file), None, None, Some(&time)) }?;
    Ok(())
}

/// Before a copy takes the place of `old`: hands over what belongs to the place rather than the contents, as Explorer
/// does: the creation time and permissions that were set explicitly.
pub fn inherit_identity(new: &Path, old: &Path) -> Step {
    use std::os::windows::fs::MetadataExt;
    let created = std::fs::symlink_metadata(old)?.creation_time();
    let time = FILETIME {
        dwLowDateTime: created as u32,
        dwHighDateTime: (created >> 32) as u32,
    };
    let file = open(new, FILE_WRITE_ATTRIBUTES.0, 0)?;
    // SAFETY: the handle is open with the necessary right.
    unsafe { SetFileTime(handle(&file), Some(&time), None, None) }?;
    drop(file);

    let rights = Rights::of(old)?;
    if rights.protected
        || rights
            .aces()
            .any(|a| u32::from(a[1]) & INHERITED_ACE.0 == 0)
    {
        rights.put_on(new)?;
    }
    Ok(())
}

/// Access control list of an item.
struct Rights {
    acl: *mut ACL,
    descriptor: PSECURITY_DESCRIPTOR,
    /// Takes nothing over from the folder it is in.
    protected: bool,
}

impl Rights {
    fn of(path: &Path) -> std::result::Result<Self, Trouble> {
        let mut this = Self {
            acl: null_mut(),
            descriptor: PSECURITY_DESCRIPTOR::default(),
            protected: false,
        };
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: `acl` points into the descriptor, which `this` frees when it goes.
        unsafe {
            let what = DACL_SECURITY_INFORMATION;
            let (acl, sd) = (Some(&raw mut this.acl), &mut this.descriptor);
            GetNamedSecurityInfoW(
                &HSTRING::from(path),
                SE_FILE_OBJECT,
                what,
                None,
                None,
                acl,
                None,
                sd,
            )
            .ok()?;
            GetSecurityDescriptorControl(this.descriptor, &mut control, &mut revision)?;
        }
        this.protected = control & SE_DACL_PROTECTED.0 != 0;
        Ok(this)
    }

    /// The entries as bytes: type, flags, size, ...
    fn aces(&self) -> impl Iterator<Item = &[u8]> {
        // SAFETY: a list from the system is valid, and lives as long as `self`; each entry states its own size.
        unsafe {
            let count = self.acl.as_ref().map_or(0, |a| u32::from(a.AceCount));
            (0..count).filter_map(|i| {
                let mut ace = null_mut();
                GetAce(self.acl, i, &mut ace).ok()?;
                let size = usize::from((*ace.cast::<ACE_HEADER>()).AceSize);
                Some(std::slice::from_raw_parts(ace.cast::<u8>(), size))
            })
        }
    }

    /// Gives `path` these explicit entries. Those it inherits are determined anew by the system, for contents as well.
    fn put_on(&self, path: &Path) -> Step {
        let inherit = if self.protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        // SAFETY: valid string and list.
        unsafe {
            let (what, acl) = (
                DACL_SECURITY_INFORMATION | inherit,
                Some(self.acl.cast_const()),
            );
            SetNamedSecurityInfoW(
                &HSTRING::from(path),
                SE_FILE_OBJECT,
                what,
                None,
                None,
                acl,
                None,
            )
            .ok()?;
        }
        Ok(())
    }
}

impl Drop for Rights {
    fn drop(&mut self) {
        // SAFETY: allocated by the system for us.
        unsafe { LocalFree(Some(HLOCAL(self.descriptor.0))) };
    }
}

/// What a folder passes on to the items in it, for comparison. `None` if it cannot be read.
pub fn passed_on(folder: &Path) -> Option<Vec<Vec<u8>>> {
    let inheritable = OBJECT_INHERIT_ACE.0 | CONTAINER_INHERIT_ACE.0;
    let rights = Rights::of(folder).ok()?;
    let aces = rights
        .aces()
        .filter(|a| u32::from(a[1]) & inheritable != 0)
        .map(|a| {
            let mut ace = a.to_vec();
            ace[1] &= !(INHERITED_ACE.0 as u8);
            ace
        });
    Some(aces.collect())
}

/// Lets a moved item inherit from its new folder instead of the old one.
pub fn adopt_rights(path: &Path) -> Step {
    let rights = Rights::of(path)?;
    if rights.protected {
        Ok(())
    } else {
        rights.put_on(path)
    }
}

/// Deletes a file, an empty folder, or a link (never what it points to), also if read-only.
pub fn delete(path: &Path) -> Step {
    let file = open(
        path,
        DELETE.0 | FILE_READ_ATTRIBUTES.0,
        FILE_FLAG_OPEN_REPARSE_POINT.0,
    )?;
    let flags = FILE_DISPOSITION_FLAG_DELETE.0
        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0;
    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(flags),
    };
    // SAFETY: structure and size match the information class.
    let result = unsafe {
        let size = size_of_val(&info) as u32;
        SetFileInformationByHandle(
            handle(&file),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size,
        )
    };
    let Err(error) = result else { return Ok(()) };
    match WIN32_ERROR::from_error(&error) {
        Some(ERROR_INVALID_PARAMETER | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => {
            delete_classic(path, &file)
        }
        Some(ERROR_DIR_NOT_EMPTY) => Err(Trouble::Other("The folder is not empty.".into())),
        _ => Err(error.into()),
    }
}

/// For file systems without the newer way (FAT, exFAT, many servers).
fn delete_classic(path: &Path, file: &File) -> Step {
    let attrs = attributes(path).unwrap_or_default();
    if attrs & ATTR_READONLY != 0 {
        set_attributes(path, attrs & !ATTR_READONLY)?;
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: structure and size match the information class.
    let result = unsafe {
        let size = size_of_val(&info) as u32;
        SetFileInformationByHandle(
            handle(file),
            FileDispositionInfo,
            (&raw const info).cast(),
            size,
        )
    };
    result.map_err(|e| {
        if attrs & ATTR_READONLY != 0 {
            let _ = set_attributes(path, attrs);
        }
        e.into()
    })
}

/// Creates `to` as an exact copy of the link `from` (junction or symbolic link), not of what it points to.
pub fn clone_link(from: &Path, to: &Path, is_dir: bool) -> Step {
    let source = open(from, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT.0)?;
    let mut data = vec![0u8; 16 * 1024];
    let mut len = 0;
    // SAFETY: the buffer is passed with its size, which is the largest a reparse point can have.
    unsafe {
        let (out, size) = (Some(data.as_mut_ptr().cast()), data.len() as u32);
        DeviceIoControl(
            handle(&source),
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            out,
            size,
            Some(&mut len),
            None,
        )?;
    }
    if is_dir {
        make_folder(to)?;
    } else {
        OpenOptions::new().write(true).create_new(true).open(to)?;
    }
    let write = || -> Step {
        let target = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(to)?;
        // SAFETY: `len` bytes of the buffer have been filled above.
        unsafe {
            DeviceIoControl(
                handle(&target),
                FSCTL_SET_REPARSE_POINT,
                Some(data.as_ptr().cast()),
                len,
                None,
                0,
                None,
                None,
            )?;
        }
        Ok(())
    };
    write().inspect_err(|_| {
        // Still the empty item created above.
        let _ = delete(to);
    })
}

/// Volume and number of an item. Two paths with the same identity are the same item (or hard links to it).
pub fn identity(path: &Path, follow: bool) -> Option<(u64, [u8; 16])> {
    let flags = if follow {
        0
    } else {
        FILE_FLAG_OPEN_REPARSE_POINT.0
    };
    let file = open(path, FILE_READ_ATTRIBUTES.0, flags).ok()?;
    let mut info = FILE_ID_INFO::default();
    let mut classic = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: structures and size match the calls.
    unsafe {
        let size = size_of_val(&info) as u32;
        if GetFileInformationByHandleEx(handle(&file), FileIdInfo, (&raw mut info).cast(), size)
            .is_ok()
        {
            return Some((info.VolumeSerialNumber, info.FileId.Identifier));
        }
        // FAT and older servers.
        GetFileInformationByHandle(handle(&file), &mut classic).ok()?;
    }
    let index = (u128::from(classic.nFileIndexHigh) << 32) | u128::from(classic.nFileIndexLow);
    Some((u64::from(classic.dwVolumeSerialNumber), index.to_ne_bytes()))
}

/// When in doubt yes: the answer protects a file from being replaced by itself.
pub fn same_item(a: &Path, b: &Path) -> bool {
    match (identity(a, false), identity(b, false)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Named streams with contents that cannot be recreated (":name"). The mark of downloaded files does not count.
fn named_streams(path: &Path) -> Vec<OsString> {
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let mut found = Vec::new();
    // SAFETY: the structure matches the information level; the search handle is closed.
    unsafe {
        let name = HSTRING::from(path);
        let Ok(search) =
            FindFirstStreamW(&name, FindStreamInfoStandard, (&raw mut data).cast(), None)
        else {
            return found;
        };
        loop {
            let name = from_buf(&data.cStreamName);
            let own = name.to_str().map(|n| n.trim_end_matches(":$DATA"));
            if !matches!(own, Some(":" | "" | ":Zone.Identifier")) && data.StreamSize > 0 {
                found.push(own.map_or_else(|| name.clone(), OsString::from));
            }
            if FindNextStreamW(search, (&raw mut data).cast()).is_err() {
                break;
            }
        }
        let _ = FindClose(search);
    }
    found
}

pub fn has_named_streams(path: &Path) -> bool {
    !named_streams(path).is_empty()
}

/// Copies the named streams of a folder. Existing ones are not touched, and make it fail.
pub fn carry_streams(from: &Path, to: &Path) -> Step {
    for name in named_streams(from) {
        let stream = |path: &Path| {
            let mut stream = path.as_os_str().to_owned();
            stream.push(&name);
            stream
        };
        let mut source = File::open(stream(from))?;
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stream(to))?;
        std::io::copy(&mut source, &mut target)?;
        target.sync_all()?;
    }
    Ok(())
}

/// What matters about the volume a folder is on.
#[derive(Clone, Debug)]
pub struct Volume {
    pub free: u64,
    /// Streams besides the main one can be stored.
    pub streams: bool,
    /// Largest possible file.
    pub max_file: u64,
    /// Number of files to work on at the same time.
    pub threads: usize,
}

impl Volume {
    pub fn of(folder: &Path) -> Self {
        const FILE_NAMED_STREAMS: u32 = 0x4_0000;
        let mut this = Self {
            free: u64::MAX,
            streams: true,
            max_file: u64::MAX,
            threads: threads(folder),
        };
        let (mut free, mut flags, mut name) = (0u64, 0u32, [0u16; 64]);
        // SAFETY: pointers to live locals; the buffer is passed with its length.
        unsafe {
            if GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None).is_ok() {
                this.free = free;
            }
            if let Some(root) = root_of(folder)
                && GetVolumeInformationW(&root, None, None, None, Some(&mut flags), Some(&mut name))
                    .is_ok()
            {
                this.streams = flags & FILE_NAMED_STREAMS != 0;
                if from_buf(&name) == "FAT32" {
                    this.max_file = u64::from(u32::MAX);
                }
            }
        }
        this
    }
}

fn root_of(path: &Path) -> Option<HSTRING> {
    let mut buf = vec![0u16; 1024];
    // SAFETY: the buffer is passed with its length.
    unsafe { GetVolumePathNameW(&verbatim(path), &mut buf) }.ok()?;
    Some(HSTRING::from(from_buf(&buf).as_os_str()))
}

/// Working on many files at once only helps where reading and writing at several places costs nothing. More than four
/// gained nothing in measurements (5000 small files, NVMe, 4 to 32 threads): the virus scanner sets the pace then, and
/// other programs need the processor as well.
pub fn threads(path: &Path) -> usize {
    let Some(volume) = root_of(path) else {
        return 2;
    };
    // SAFETY: valid string.
    if unsafe { GetDriveTypeW(&volume) } != DRIVE_FIXED || seek_penalty(&volume) {
        return 2;
    }
    std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 4))
}

/// Mechanical disk. Unknown counts as no.
fn seek_penalty(volume: &HSTRING) -> bool {
    let name = volume.to_string_lossy();
    let name = name.trim_end_matches('\\');
    // The volume itself rather than its root folder: "C:" -> "\\.\C:".
    let device = if let Some(rest) = name.strip_prefix(r"\\?\") {
        rest
    } else {
        name
    };
    let device = format!(r"\\.\{device}");
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut len = 0;
    // Opened without any access right, just for the query.
    let Ok(device) = OpenOptions::new().access_mode(0).open(device) else {
        return false;
    };
    // SAFETY: both structures are passed with their sizes.
    let result = unsafe {
        DeviceIoControl(
            handle(&device),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of_val(&query) as u32,
            Some((&raw mut answer).cast()),
            size_of_val(&answer) as u32,
            Some(&mut len),
            None,
        )
    };
    result.is_ok()
        && len as usize > std::mem::offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty)
        && answer.IncursSeekPenalty != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn failed_steps_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "new").unwrap();
        fs::write(&b, "old").unwrap();
        let stop = AtomicI32::new(0);
        assert_eq!(
            copy_new(&a, &b, &stop, None, null_mut()),
            Err(Trouble::Exists)
        );
        assert_eq!(rename_new(&a, &b), Err(Trouble::Exists));
        for share in [0, 1, 3] {
            for attrs in [0x20, 0x21] {
                set_attributes(&b, attrs).unwrap();
                let lock = OpenOptions::new()
                    .read(true)
                    .share_mode(share)
                    .open(&b)
                    .unwrap();
                let in_use = Err(Trouble::Other(
                    "The item is in use by another program.".into(),
                ));
                assert_eq!((rename_over(&a, &b), delete(&b)), (in_use.clone(), in_use));
                drop(lock);
                assert_eq!(
                    (fs::read(&a).unwrap(), fs::read(&b).unwrap()),
                    (b"new".into(), b"old".into())
                );
                assert_eq!(attributes(&b).unwrap() & 1, attrs & 1);
            }
        }
        rename_over(&a, &b).unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"new");
        fs::create_dir(&a).unwrap();
        assert_eq!(
            copy_new(&b, &a, &stop, None, null_mut()),
            Err(Trouble::Exists)
        );
        assert_eq!(rename_new(&b, &a), Err(Trouble::Exists));
        fs::write(a.join("x"), "x").unwrap();
        assert!(delete(&a).is_err() && a.join("x").exists());
        stop.store(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            copy_new(&b, &dir.path().join("c"), &stop, None, null_mut()),
            Err(Trouble::Cancelled)
        );
        assert!(!dir.path().join("c").exists());
    }
}
