//! Single file-system steps, each of which either happens completely or changes nothing. All paths are literal ones
//! (`\\?\`), so every name means itself.
use super::{NOT_FOUND, held};
use crate::places::attributes;
use crate::util::{from_buf, message, verbatim};
use fx_core::entry::{ATTR_DIRECTORY, ATTR_READONLY};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::sync::LazyLock;
use std::sync::atomic::AtomicI32;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DIR_NOT_EMPTY, ERROR_DISK_FULL,
    ERROR_ELEVATION_REQUIRED, ERROR_ENCRYPTION_FAILED, ERROR_FILE_EXISTS, ERROR_FILE_NOT_FOUND,
    ERROR_HANDLE_DISK_FULL, ERROR_HANDLE_EOF, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
    ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_PRIVILEGE_NOT_HELD,
    ERROR_REQUEST_ABORTED, ERROR_SHARING_VIOLATION, FILETIME, GENERIC_READ, HANDLE, HLOCAL,
    LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW, SetSecurityInfo,
};
use windows::Win32::Security::{
    ACE_HEADER, ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetAce,
    GetKernelObjectSecurity, GetSecurityDescriptorControl, INHERITED_ACE, OBJECT_INHERIT_ACE,
    OBJECT_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
    SetKernelObjectSecurity, SetSecurityDescriptorControl, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows::Win32::Storage::FileSystem::{
    BusTypeNvme, BusTypeRAID, COPY_FILE_FAIL_IF_EXISTS, COPYFILE_FLAGS,
    COPYFILE2_EXTENDED_PARAMETERS, CREATE_NEW, CopyFile2, CreateDirectoryW, CreateFileW,
    FILE_ADD_FILE, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileDispositionInfo, FileDispositionInfoEx, FindClose,
    FindFirstFileW, FindFirstStreamW, FindNextFileW, FindNextStreamW, FindStreamInfoStandard,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationByHandleW, GetVolumePathNameW,
    MOVE_FILE_FLAGS, MOVEFILE_REPLACE_EXISTING, MoveFileExW, PCOPYFILE2_PROGRESS_ROUTINE,
    SetFileAttributesW, SetFileInformationByHandle, SetFileTime, WIN32_FIND_DATAW,
    WIN32_FIND_STREAM_DATA,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT,
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_ADAPTER_DESCRIPTOR,
    STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY, StorageAdapterProperty,
    StorageDeviceSeekPenaltyProperty,
};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};
use windows::core::{BOOL, Error, HSTRING, PWSTR};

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
    /// The user has been told already.
    Reported,
    Other(String),
}

const IN_USE: &str = "The item is in use by another program.";

impl From<Error> for Trouble {
    fn from(e: Error) -> Self {
        match WIN32_ERROR::from_error(&e) {
            Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS) => Self::Exists,
            Some(ERROR_ACCESS_DENIED | ERROR_ELEVATION_REQUIRED | ERROR_PRIVILEGE_NOT_HELD) => {
                Self::Denied
            }
            // Never to be answered by copying without encryption.
            Some(ERROR_ENCRYPTION_FAILED) => Self::Other(
                "The file is encrypted, and could not be stored encrypted at the destination."
                    .into(),
            ),
            Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL) => Self::Full,
            Some(ERROR_REQUEST_ABORTED) => Self::Cancelled,
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION) => Self::Other(IN_USE.into()),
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
    pub fn is_in_use(&self) -> bool {
        matches!(self, Self::Other(text) if text == IN_USE)
    }
    pub fn text(&self) -> String {
        match self {
            Self::Exists => super::EXISTS.into(),
            Self::Denied => "Access was denied.".into(),
            Self::Full => "There is not enough space on the destination disk.".into(),
            Self::Cancelled | Self::Reported => "The operation was cancelled.".into(),
            Self::Other(text) => text.clone(),
        }
    }
}

pub type Step = std::result::Result<(), Trouble>;

pub fn open(path: &Path, access: u32, flags: u32) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | flags)
        .open(path)
}

pub fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

/// Copies one file with all its streams, attributes and the modification time. An unfinished target is removed by the
/// system. `over`: the target is there already, as an empty file of ours; otherwise it must not exist. `cancel`: non-zero
/// stops the copy.
pub fn copy_to(
    from: &Path,
    to: &Path,
    over: bool,
    cancel: &AtomicI32,
    routine: PCOPYFILE2_PROGRESS_ROUTINE,
    context: *mut c_void,
) -> Step {
    let parameters = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: if over {
            COPYFILE_FLAGS(0)
        } else {
            COPY_FILE_FAIL_IF_EXISTS
        },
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
    flush_open(path).map(drop)
}

/// Same, and the file stays open, so that it can be done once more later, whatever may be allowed by then.
pub fn flush_open(path: &Path) -> std::result::Result<File, Trouble> {
    Ok(try_flush(path)??)
}

fn try_flush(path: &Path) -> std::result::Result<std::io::Result<File>, Trouble> {
    let attrs = attributes(path).unwrap_or_default();
    let read_only = attrs & ATTR_READONLY != 0;
    if read_only {
        set_attributes(path, attrs & !ATTR_READONLY)?;
    }
    let result = OpenOptions::new().write(true).open(path);
    let result = result.and_then(|f| f.sync_all().map(|()| f));
    if read_only {
        set_attributes(path, attrs)?;
    }
    Ok(result)
}

/// Has the data written, and makes the system drop what it has of the file in memory: whoever reads it next gets what is on
/// the drive. False if the drive or its rights do not allow that. An error if the data could not be written.
pub fn forget(path: &Path) -> std::result::Result<bool, Trouble> {
    const UNKNOWN: [WIN32_ERROR; 3] = [
        ERROR_INVALID_FUNCTION,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_PARAMETER,
    ];
    let is_unknown =
        |e: &std::io::Error| UNKNOWN.iter().any(|u| e.raw_os_error() == Some(u.0 as i32));
    match try_flush(path) {
        Ok(Err(e)) if is_unknown(&e) => return Ok(false),
        Ok(Err(e)) => match e.into() {
            Trouble::Denied => return Ok(false),
            other => return Err(other),
        },
        Err(Trouble::Denied) => return Ok(false),
        other => drop(other?),
    }
    // Opening it past the cache does that, unless another program has it open as well.
    let _ = open(path, GENERIC_READ.0, FILE_FLAG_NO_BUFFERING.0);
    Ok(true)
}

/// Same for a folder and the names in it. Some drives cannot do that, and FAT only claims to have done it.
pub fn flush_folder(path: &Path) -> Step {
    Ok(open(path, FILE_ADD_FILE.0, 0)?.sync_all()?)
}

/// Same for a link, not for what it leads to.
pub fn flush_link(path: &Path) -> Step {
    // The same right for files and folders.
    Ok(open(path, FILE_ADD_FILE.0, FILE_FLAG_OPEN_REPARSE_POINT.0)?.sync_all()?)
}

/// Plays a drive on which a change of nothing but the case has no effect, below this folder.
#[cfg(test)]
pub static CASE_STAYS: parking_lot::Mutex<Option<std::path::PathBuf>> =
    parking_lot::Mutex::new(None);

/// Moves `from` to the free name `to` on the same volume. Never replaces anything.
pub fn rename_new(from: &Path, to: &Path) -> Step {
    #[cfg(test)]
    if CASE_STAYS
        .lock()
        .as_ref()
        .is_some_and(|dir| crate::util::plain(from).starts_with(dir))
        && super::names::key(from) == super::names::key(to)
    {
        return Ok(());
    }
    // SAFETY: valid strings.
    let result =
        unsafe { MoveFileExW(&HSTRING::from(from), &HSTRING::from(to), MOVE_FILE_FLAGS(0)) };
    result.map_err(|e| match e.into() {
        Trouble::Denied if attributes(to).is_some() => Trouble::Exists,
        other => other,
    })
}

/// Puts the file `from` in the place of the existing file `to`, which may be read-only. The older way; see `held`.
pub fn rename_over(from: &Path, to: &Path) -> Step {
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
pub struct Rights {
    acl: *mut ACL,
    descriptor: PSECURITY_DESCRIPTOR,
    /// Takes nothing over from the folder it is in.
    protected: bool,
}

impl Rights {
    pub fn of(path: &Path) -> std::result::Result<Self, Trouble> {
        let path = HSTRING::from(path);
        let what = DACL_SECURITY_INFORMATION;
        // SAFETY: valid string; the pointers are to live places.
        Self::read(|acl, sd| unsafe {
            GetNamedSecurityInfoW(&path, SE_FILE_OBJECT, what, None, None, Some(acl), None, sd)
        })
    }

    /// Needs the right to read them (READ_CONTROL).
    pub fn of_open(file: &File) -> std::result::Result<Self, Trouble> {
        let what = DACL_SECURITY_INFORMATION;
        // SAFETY: valid handle; the pointers are to live places.
        Self::read(|acl, sd| unsafe {
            GetSecurityInfo(
                handle(file),
                SE_FILE_OBJECT,
                what,
                None,
                None,
                Some(acl),
                None,
                Some(sd),
            )
        })
    }

    fn read(
        get: impl FnOnce(*mut *mut ACL, *mut PSECURITY_DESCRIPTOR) -> WIN32_ERROR,
    ) -> std::result::Result<Self, Trouble> {
        let mut this = Self {
            acl: null_mut(),
            descriptor: PSECURITY_DESCRIPTOR::default(),
            protected: false,
        };
        let (mut control, mut revision) = (0u16, 0u32);
        get(&raw mut this.acl, &raw mut this.descriptor).ok()?;
        // SAFETY: `acl` points into the descriptor, which `this` frees when it goes.
        unsafe {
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

    fn inherit(&self) -> OBJECT_SECURITY_INFORMATION {
        if self.protected {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        }
    }

    /// Same as `adopt_rights` for a file that is open with the rights to read and write its permissions (READ_CONTROL,
    /// WRITE_DAC). Twice as fast, but only for files: a folder has to hand them on to its contents.
    pub fn adopt_open(&self, file: &File) -> Step {
        if self.protected {
            return Ok(());
        }
        let what = DACL_SECURITY_INFORMATION | self.inherit();
        let acl = Some(self.acl.cast_const());
        // SAFETY: valid handle and list.
        unsafe { SetSecurityInfo(handle(file), SE_FILE_OBJECT, what, None, None, acl, None) }
            .ok()?;
        Ok(())
    }

    /// Gives `path` these explicit entries. Those it inherits are determined anew by the system, for contents as well.
    fn put_on(&self, path: &Path) -> Step {
        let inherit = self.inherit();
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

/// A list of rights exactly as the drive keeps it. In units that are aligned as the system needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRights(Vec<u64>);

impl StoredRights {
    /// Of an open file (READ_CONTROL).
    pub fn of(file: &File) -> std::result::Result<Self, Trouble> {
        let what = DACL_SECURITY_INFORMATION.0;
        let mut len = 0;
        // SAFETY: valid handle; only asks for the size. The second time the buffer is passed with its size.
        unsafe {
            let _ = GetKernelObjectSecurity(handle(file), what, None, 0, &mut len);
            let mut data = vec![0u64; (len as usize).div_ceil(8)];
            let sd = PSECURITY_DESCRIPTOR(data.as_mut_ptr().cast());
            GetKernelObjectSecurity(handle(file), what, Some(sd), len, &mut len)?;
            Ok(Self(data))
        }
    }

    fn from_text(text: &HSTRING) -> std::result::Result<Self, Trouble> {
        let (mut sd, mut len) = (PSECURITY_DESCRIPTOR::default(), 0);
        // SAFETY: valid string; the descriptor is allocated by the system with the length it states, and freed here.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text,
                SDDL_REVISION_1,
                &mut sd,
                Some(&mut len),
            )?;
            let mut data = vec![0u64; (len as usize).div_ceil(8)];
            std::ptr::copy_nonoverlapping(
                sd.0.cast::<u8>(),
                data.as_mut_ptr().cast(),
                len as usize,
            );
            LocalFree(Some(HLOCAL(sd.0)));
            Ok(Self(data))
        }
    }

    /// The same, but before everything else the owner may do anything.
    pub fn with_owner(&self) -> std::result::Result<Self, Trouble> {
        let mut data = self.0.clone();
        let sd = PSECURITY_DESCRIPTOR(data.as_mut_ptr().cast());
        let mut text = PWSTR::null();
        // SAFETY: a copy of a valid descriptor; the string is allocated by the system and freed here.
        let text = unsafe {
            let what = DACL_SECURITY_INFORMATION;
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                what,
                &mut text,
                None,
            )?;
            let owned = text.to_string();
            LocalFree(Some(HLOCAL(text.0.cast())));
            owned.unwrap_or_default()
        };
        match text.split_once('(') {
            Some((start, rest)) => Self::from_text(&format!("{start}{OWNER}({rest}").into()),
            None => Err(Trouble::Denied),
        }
    }

    /// Of an open file (WRITE_DAC). Nothing is determined anew, so that they are the same afterwards even where the rights of
    /// the folder cannot be read.
    pub fn put_on(&self, file: &File) -> Step {
        let mut data = self.0.clone();
        let sd = PSECURITY_DESCRIPTOR(data.as_mut_ptr().cast());
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: valid handle; the descriptor is a copy of a valid one.
        unsafe {
            GetSecurityDescriptorControl(sd, &mut control, &mut revision)?;
            if control & SE_DACL_AUTO_INHERITED.0 != 0 {
                // Otherwise the system drops this mark.
                let both = SE_DACL_AUTO_INHERIT_REQ | SE_DACL_AUTO_INHERITED;
                SetSecurityDescriptorControl(sd, both, both)?;
            }
            SetKernelObjectSecurity(handle(file), DACL_SECURITY_INFORMATION, sd)?;
        }
        Ok(())
    }
}

/// Full access for the owner.
const OWNER: &str = "(A;;FA;;;OW)";

/// New empty file with these rights instead of those that the folder passes on.
pub fn create_with(
    path: &Path,
    access: u32,
    rights: &StoredRights,
) -> std::result::Result<File, Trouble> {
    let mut rights = rights.clone();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: rights.0.as_mut_ptr().cast(),
        ..Default::default()
    };
    // SAFETY: valid string; the descriptor outlives the call, and the new handle is ours alone.
    unsafe {
        let file = CreateFileW(
            &HSTRING::from(path),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )?;
        Ok(File::from(OwnedHandle::from_raw_handle(file.0)))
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

/// Lets a moved item inherit from its new folder instead of the old one. `before`: its rights at the old place. Asking
/// after the move is too late: where a folder's rights are of the older kind (no "auto-inherited" flag, as in the root of
/// many drives), Windows recognises inherited entries only by comparing them with the folder the item is in.
pub fn adopt_rights(path: &Path, before: &Rights) -> Step {
    if before.protected {
        Ok(())
    } else {
        before.put_on(path)
    }
}

/// Deletes a file, an empty folder, or a link (never what it points to), also if read-only. `file` is open for that;
/// `path` is only used where the file system is too old.
pub fn dispose(path: &Path, file: &File) -> Step {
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
            handle(file),
            FileDispositionInfoEx,
            (&raw const info).cast(),
            size,
        )
    };
    let Err(error) = result else { return Ok(()) };
    match WIN32_ERROR::from_error(&error) {
        Some(ERROR_INVALID_PARAMETER | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => {
            delete_classic(path, file)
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

/// What a link (junction or symbolic link) consists of.
pub fn link_data(link: &Path) -> std::result::Result<Vec<u8>, Trouble> {
    let source = open(link, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT.0)?;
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
    data.truncate(len as usize);
    Ok(data)
}

/// Creates `to` as an exact copy of the link `from` (junction or symbolic link), not of what it points to.
pub fn clone_link(from: &Path, to: &Path, is_dir: bool) -> Step {
    let data = link_data(from)?;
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
        // SAFETY: the data is passed with its length.
        unsafe {
            DeviceIoControl(
                handle(&target),
                FSCTL_SET_REPARSE_POINT,
                Some(data.as_ptr().cast()),
                data.len() as u32,
                None,
                0,
                None,
                None,
            )?;
        }
        // The original may be deleted next.
        Ok(target.sync_all()?)
    };
    write().inspect_err(|_| {
        // Still the empty item created above; neither call removes anything with contents.
        let _ = std::fs::remove_dir(to);
        if std::fs::metadata(to).is_ok_and(|m| m.is_file() && m.len() == 0) {
            let _ = std::fs::remove_file(to);
        }
    })
}

/// Names in a folder that match a pattern.
pub fn find(pattern: &Path) -> windows::core::Result<Vec<OsString>> {
    let mut data = WIN32_FIND_DATAW::default();
    let mut found = Vec::new();
    // SAFETY: valid string; the search handle is closed.
    unsafe {
        let search = FindFirstFileW(&HSTRING::from(pattern), &mut data)?;
        loop {
            found.push(from_buf(&data.cFileName));
            if FindNextFileW(search, &mut data).is_err() {
                break;
            }
        }
        let _ = FindClose(search);
    }
    Ok(found)
}

/// Name of an item as it is stored, with its true case. `path` must not end in a pattern.
pub fn stored_name(path: &Path) -> Option<OsString> {
    let name = path.file_name()?.as_encoded_bytes();
    if name.contains(&b'*') || name.contains(&b'?') {
        return None;
    }
    match find(path).ok()?.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// Named streams with contents that cannot be recreated (":name"). The mark of downloaded files does not count.
pub fn named_streams(path: &Path) -> std::result::Result<Vec<OsString>, Trouble> {
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let mut found = Vec::new();
    // SAFETY: the structure matches the information level; the search handle is closed.
    unsafe {
        let name = HSTRING::from(path);
        let search =
            match FindFirstStreamW(&name, FindStreamInfoStandard, (&raw mut data).cast(), None) {
                Ok(search) => search,
                Err(e) => {
                    return match WIN32_ERROR::from_error(&e) {
                        // None at all, or a file system that knows none.
                        Some(
                            ERROR_HANDLE_EOF
                            | ERROR_INVALID_PARAMETER
                            | ERROR_NOT_SUPPORTED
                            | ERROR_INVALID_FUNCTION,
                        ) => Ok(found),
                        _ => Err(e.into()),
                    };
                }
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
    Ok(found)
}

/// Copies the named streams of a folder. Existing ones are not touched, and make it fail unless they are the same.
pub fn carry_streams(from: &Path, to: &Path) -> Step {
    for name in named_streams(from)? {
        let stream = |path: &Path| {
            let mut stream = path.as_os_str().to_owned();
            stream.push(&name);
            stream
        };
        let mut source = File::open(stream(from))?;
        let there = stream(to);
        match OpenOptions::new().write(true).create_new(true).open(&there) {
            Ok(mut target) => {
                let written =
                    std::io::copy(&mut source, &mut target).and_then(|_| target.sync_all());
                if let Err(e) = written {
                    drop(target);
                    let _ = std::fs::remove_file(&there);
                    return Err(e.into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(stream(from))? != std::fs::read(&there)? {
                    return Err(Trouble::Exists);
                }
            }
            Err(e) => return Err(e.into()),
        }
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
    /// See `is_fast`.
    pub fast: bool,
    /// Nothing else should be written at the same time as a larger file.
    pub one_by_one: bool,
    /// Has new names and all other changes of that kind on the disk in the order in which they were made.
    pub in_order: bool,
}

impl Volume {
    pub fn of(folder: &Path) -> Self {
        const FILE_NAMED_STREAMS: u32 = 0x4_0000;
        let drive = Drive::of(folder);
        let mut this = Self {
            free: u64::MAX,
            streams: true,
            max_file: u64::MAX,
            threads: threads_for(drive.as_ref()),
            fast: drive.as_ref().is_some_and(|d| d.fast),
            one_by_one: drive.as_ref().is_some_and(Drive::is_one_by_one),
            in_order: false,
        };
        let mut free = 0u64;
        // SAFETY: valid string, pointer to a live local.
        if unsafe { GetDiskFreeSpaceExW(&HSTRING::from(folder), Some(&mut free), None, None) }
            .is_ok()
        {
            this.free = free;
        }
        if let Some((name, flags)) = system_of(folder) {
            this.streams = flags & FILE_NAMED_STREAMS != 0;
            // Not a server, which may have anything behind it that calls itself NTFS.
            this.in_order = name == "NTFS"
                && drive.is_some_and(|d| [DRIVE_FIXED, DRIVE_REMOVABLE].contains(&d.kind));
            if name == "FAT32" {
                this.max_file = u64::from(u32::MAX);
            }
        }
        this
    }
}

fn kind_of(root: &HSTRING) -> u32 {
    // SAFETY: valid string.
    unsafe { GetDriveTypeW(root) }
}

/// Name of the file system and what it can do.
fn system_of(folder: &Path) -> Option<(OsString, u32)> {
    let (mut flags, mut name) = (0u32, [0u16; 64]);
    let folder = open(folder, FILE_READ_ATTRIBUTES.0, 0).ok()?;
    // SAFETY: pointers to live locals; the buffer is passed with its length.
    unsafe {
        GetVolumeInformationByHandleW(
            handle(&folder),
            None,
            None,
            None,
            Some(&mut flags),
            Some(&mut name),
        )
    }
    .ok()?;
    Some((from_buf(&name).into(), flags))
}

fn root_of(path: &Path) -> Option<HSTRING> {
    let mut buf = vec![0u16; 1024];
    // SAFETY: the buffer is passed with its length.
    unsafe { GetVolumePathNameW(&verbatim(path), &mut buf) }.ok()?;
    Some(HSTRING::from(from_buf(&buf).as_os_str()))
}

/// On another computer, or on this one by way of the network.
pub fn is_remote(folder: &Path) -> bool {
    root_of(folder).is_none_or(|root| kind_of(&root) == DRIVE_REMOTE)
}

/// Whether files in this folder get their times from the clock of this computer, and in a way that is known. Not on a
/// server, and maybe not with drivers for drives of other kinds.
pub fn uses_our_clock(folder: &Path) -> bool {
    Drive::of(folder).is_some_and(|d| [DRIVE_FIXED, DRIVE_REMOVABLE].contains(&d.kind))
        && system_of(folder).is_some_and(|(name, _)| {
            ["NTFS", "ReFS", "FAT", "FAT32", "exFAT"].contains(&&*name.to_string_lossy())
        })
}

/// Working on many files at once only helps where reading and writing at several places costs nothing. Measured with small
/// files on NVMe and 16 logical processors: twelve threads instead of six delete in three quarters of the time and copy 5 %
/// faster, although the virus scanner takes most of the processor then. More than that gained nothing, or took longer.
/// Other drives, external ones among them, may be slower than they say.
pub fn threads(path: &Path) -> usize {
    threads_for(Drive::of(path).as_ref())
}

fn threads_for(drive: Option<&Drive>) -> usize {
    let Some(drive) = drive.filter(|d| d.kind == DRIVE_FIXED && !d.seeks) else {
        return 2;
    };
    let processors = std::thread::available_parallelism().map_or(8, usize::from);
    if drive.fast {
        (processors * 3 / 4).clamp(2, 12)
    } else {
        (processors / 2).clamp(2, 6)
    }
}

/// USB sticks and memory cards become much slower when they have to change between a large file and others, and mechanical
/// disks have to move their head each time. Small files alone are faster two at a time even there.
pub fn one_by_one(path: &Path) -> bool {
    Drive::of(path).is_some_and(|d| d.is_one_by_one())
}

/// Whether `folder` is on a drive inside of this computer that takes in data about as fast as memory does. Also said of
/// several drives behind one controller, where their kind is not known.
pub fn is_fast(folder: &Path) -> bool {
    Drive::of(folder).is_some_and(|d| d.fast)
}

/// How a drive works best.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Drive {
    root: HSTRING,
    /// As `GetDriveTypeW` has it. The rest is only known of `DRIVE_FIXED`, and false for all others.
    kind: u32,
    /// Mechanical disk. Unknown counts as no.
    seeks: bool,
    /// See `is_fast`.
    fast: bool,
}

/// By the beginning of the path and the number of the volume: another drive can get the same letter.
type Known = HashMap<(OsString, u64), Drive>;

impl Drive {
    /// Finding out takes long: 1.7 ms for the root of a folder, and 1 ms for each answer of the drive. That was done again
    /// and again, 12 to 15 ms for every copy, however small. So for drives in this computer it is remembered.
    fn of(folder: &Path) -> Option<Self> {
        static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Mutex::default);
        let volume = held::facts(folder, true)
            .ok()
            .map(|f| f.id)
            .filter(held::Id::is_known)
            .map(|id| id.volume);
        Self::known_in(&KNOWN, folder, volume, Self::find_out)
    }

    fn known_in(
        known: &Mutex<Known>,
        folder: &Path,
        volume: Option<u64>,
        find_out: impl FnOnce(&Path) -> Option<(Self, bool)>,
    ) -> Option<Self> {
        let start = held::drive(folder).map(|d| d.as_os_str().to_owned());
        let key = start.zip(volume.filter(|v| *v != 0));
        if let Some(key) = &key
            && let Some(drive) = known.lock().get(key)
            // The same volume could be reached by way of the network now.
            && kind_of(&drive.root) == drive.kind
        {
            return Some(drive.clone());
        }
        let (drive, is_certain) = find_out(folder)?;
        if let Some(key) = key
            && is_certain
            && drive.kind == DRIVE_FIXED
        {
            known.lock().insert(key, drive.clone());
        }
        Some(drive)
    }

    fn is_one_by_one(&self) -> bool {
        self.kind == DRIVE_REMOVABLE || self.seeks
    }

    /// Also whether the drive has answered.
    fn find_out(folder: &Path) -> Option<(Self, bool)> {
        let root = root_of(folder)?;
        let kind = kind_of(&root);
        if kind != DRIVE_FIXED {
            let drive = Self {
                root,
                kind,
                seeks: false,
                fast: false,
            };
            return Some((drive, true));
        }
        let seeks =
            ask_drive::<DEVICE_SEEK_PENALTY_DESCRIPTOR>(&root, StorageDeviceSeekPenaltyProperty)
                .map(|answer| answer.IncursSeekPenalty != 0);
        let fast = ask_drive::<STORAGE_ADAPTER_DESCRIPTOR>(&root, StorageAdapterProperty)
            .map(|answer| [BusTypeNvme.0, BusTypeRAID.0].contains(&i32::from(answer.BusType)));
        let drive = Self {
            root,
            kind,
            seeks: seeks == Some(true),
            fast: seeks != Some(true) && fast == Some(true),
        };
        Some((drive, seeks.is_some() && fast.is_some()))
    }
}

/// `property` has to be the one that is answered with a `T`.
fn ask_drive<T: Default>(volume: &HSTRING, property: STORAGE_PROPERTY_ID) -> Option<T> {
    let name = volume.to_string_lossy();
    let name = name.trim_end_matches('\\');
    // The volume itself rather than its root folder: "C:" -> "\\.\C:".
    let device = format!(r"\\.\{}", name.strip_prefix(r"\\?\").unwrap_or(name));
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: property,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = T::default();
    let mut len = 0;
    // Opened without any access right, just for the query.
    let device = OpenOptions::new().access_mode(0).open(device).ok()?;
    // SAFETY: both structures are passed with their sizes.
    unsafe {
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
    }
    .ok()?;
    (len as usize >= size_of::<T>()).then_some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::held::{self, facts};
    use std::fs;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;

    #[test]
    fn failed_steps_change_nothing() {
        let (_t, dir) = crate::ops::tests::temp();
        let (a, b) = (dir.join("a"), dir.join("b"));
        fs::write(&a, "new").unwrap();
        fs::write(&b, "old").unwrap();
        let stop = AtomicI32::new(0);
        assert_eq!(
            copy_to(&a, &b, false, &stop, None, null_mut()),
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
                let (from, to) = (facts(&a, false).unwrap(), facts(&b, false).unwrap());
                let replaced = held::relocate(&a, &from.id, &b, Some(&to));
                assert_eq!(
                    (replaced, held::delete(&b, &to.id)),
                    (in_use.clone(), in_use)
                );
                assert!(rename_over(&a, &b).is_err());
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
            copy_to(&b, &a, false, &stop, None, null_mut()),
            Err(Trouble::Exists)
        );
        assert_eq!(rename_new(&b, &a), Err(Trouble::Exists));
        // Must not lead to Windows' engine, which could go on without encryption.
        let encryption = Error::from(ERROR_ENCRYPTION_FAILED.to_hresult());
        assert!(matches!(Trouble::from(encryption), Trouble::Other(_)));
        fs::write(a.join("x"), "x").unwrap();
        let id = facts(&a, false).unwrap().id;
        assert!(held::delete(&a, &id).is_err() && a.join("x").exists());
        stop.store(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            copy_to(&b, &dir.join("c"), false, &stop, None, null_mut()),
            Err(Trouble::Cancelled)
        );
        assert!(!dir.join("c").exists());
    }

    /// Another drive can get the letter of the one before.
    #[test]
    fn what_is_known_of_a_drive_belongs_to_that_drive() {
        let (_t, dir) = crate::ops::tests::temp();
        let root = root_of(&dir).unwrap();
        let real = kind_of(&root);
        let known = Mutex::default();
        let asked = std::cell::Cell::new(0);
        let look = |volume: Option<u64>, kind: u32, seeks: bool, is_certain: bool| {
            let before = asked.get();
            let drive = Drive::known_in(&known, &dir, volume, |_| {
                asked.set(before + 1);
                let (root, fast) = (root.clone(), !seeks);
                let drive = Drive {
                    root,
                    kind,
                    seeks,
                    fast,
                };
                Some((drive, is_certain))
            });
            (drive.unwrap().seeks, asked.get() > before)
        };
        if real == DRIVE_FIXED {
            assert_eq!(look(Some(1), real, true, true), (true, true));
            assert_eq!(look(Some(1), real, false, true), (true, false));
            // Another one, and then the first one again.
            assert_eq!(look(Some(2), real, false, true), (false, true));
            assert_eq!(look(Some(2), real, true, true), (false, false));
            assert_eq!(look(Some(1), real, false, true), (true, false));
        }
        // Without a number, without an answer, and what can be taken out.
        for (volume, kind, is_certain) in [
            (None, real, true),
            (Some(0), real, true),
            (Some(3), real, false),
            (Some(4), DRIVE_REMOVABLE, true),
            (Some(5), DRIVE_REMOTE, true),
        ] {
            for _ in 0..2 {
                assert!(look(volume, kind, true, is_certain).1);
            }
        }
        // As the system tells it.
        assert_eq!(Drive::of(&dir), Drive::find_out(&dir).map(|d| d.0));
        assert_eq!(Drive::of(&dir), Drive::of(&dir));
        let (name, flags) = system_of(&dir).unwrap();
        let mut theirs = (0u32, [0u16; 64]);
        // SAFETY: valid string, pointers to live locals.
        unsafe {
            GetVolumeInformationW(
                &root,
                None,
                None,
                None,
                Some(&mut theirs.0),
                Some(&mut theirs.1),
            )
        }
        .unwrap();
        assert_eq!((name, flags), (from_buf(&theirs.1).into(), theirs.0));
        assert!(system_of(&dir.join("missing")).is_none());
    }
}
