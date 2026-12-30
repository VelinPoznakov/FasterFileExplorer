//! The few Windows calls this crate needs, behind safe functions.
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
    ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED, ERROR_SHARING_VIOLATION, GENERIC_READ,
    GENERIC_WRITE, GetLastError, HANDLE, SetLastError, WAIT_ABANDONED, WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ADD_FILE, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FileAttributeTagInfo, FileRenameInfo, FileRenameInfoEx, GetDriveTypeW,
    GetFileInformationByHandleEx, GetLongPathNameW, GetVolumePathNameW, SetFileInformationByHandle,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcess, OpenEventW,
    OpenProcessToken, ReleaseMutex, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_REMOTE, FILE_RENAME_FLAG_POSIX_SEMANTICS, FILE_RENAME_FLAG_REPLACE_IF_EXISTS,
};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
use windows::core::{HSTRING, PCWSTR};

/// How long files held by a virus scanner or a process that is just ending are waited for.
const PATIENCE: Duration = Duration::from_secs(2);

fn handle(owner: &impl AsRawHandle) -> HANDLE {
    HANDLE(owner.as_raw_handle())
}

/// SAFETY: `raw` must be a valid handle that nobody else closes.
unsafe fn own(raw: HANDLE) -> OwnedHandle {
    // SAFETY: promised by the caller.
    unsafe { OwnedHandle::from_raw_handle(raw.0) }
}

fn local(name: &str) -> HSTRING {
    HSTRING::from(format!("Local\\{name}"))
}

/// A named object that exists as long as somebody holds it. Whoever made it is the first.
#[derive(Debug)]
pub struct Token(OwnedHandle);

impl Token {
    /// The second value tells whether nobody else had it. Without the object (another program owns the name, or it belongs to
    /// a window with more rights) somebody else is assumed.
    pub fn join(name: &str) -> (Option<Self>, bool) {
        // SAFETY: valid name; the error is reset before, because success does not clear it.
        unsafe {
            SetLastError(WIN32_ERROR(0));
            match CreateEventW(None, true, false, &local(name)) {
                Ok(h) => {
                    let first = GetLastError() != ERROR_ALREADY_EXISTS;
                    (Some(Self(own(h))), first)
                }
                Err(_) => (None, false),
            }
        }
    }

    /// Only when nobody else has it.
    pub fn alone(name: &str) -> Option<Self> {
        match Self::join(name) {
            (token, true) => token,
            _ => None,
        }
    }
}

/// Signal the event another process has made and waits for.
pub fn signal(name: &str) {
    // SAFETY: valid name; the handle is closed right after. Without such an event nobody is waiting.
    unsafe {
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, &local(name)) {
            let _ = SetEvent(h);
            drop(own(h));
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Waited {
    Signalled,
    Ended,
    TimedOut,
}

/// Wait until the event is signalled or the process has ended.
pub fn wait_for(event: &Token, process: &impl AsRawHandle, limit: Duration) -> Waited {
    let handles = [handle(&event.0), handle(process)];
    let limit = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
    // SAFETY: both handles are alive. With both signalled, the first one is reported.
    let got = unsafe { WaitForMultipleObjects(&handles, false, limit) };
    match got.0.wrapping_sub(WAIT_OBJECT_0.0) {
        0 => Waited::Signalled,
        1 => Waited::Ended,
        _ => Waited::TimedOut,
    }
}

pub fn is_signalled(event: &Token) -> bool {
    // SAFETY: the handle is alive.
    unsafe { WaitForSingleObject(handle(&event.0), 0) == WAIT_OBJECT_0 }
}

/// Mutual exclusion between processes; released when dropped. Belongs to the thread that took it.
pub struct Turn {
    mutex: OwnedHandle,
    /// Mutexes know their thread.
    _thread: std::marker::PhantomData<*const ()>,
}

impl Turn {
    pub fn take(name: &str, patience: Duration) -> io::Result<Self> {
        // SAFETY: valid name; the handle is owned right away.
        let mutex = unsafe { own(CreateMutexW(None, false, &local(name))?) };
        // SAFETY: the handle is alive.
        let got = unsafe { WaitForSingleObject(handle(&mutex), patience.as_millis() as u32) };
        // Abandoned: its owner was killed; what the mutex protects is replaced atomically and therefore intact.
        if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
            Ok(Self {
                mutex,
                _thread: std::marker::PhantomData,
            })
        } else {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // SAFETY: owned by this thread since `take`.
        let _ = unsafe { ReleaseMutex(handle(&self.mutex)) };
    }
}

/// 128 random bits as hexadecimal digits.
pub fn nonce() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    // SAFETY: the system generator needs no algorithm handle.
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    Ok(hex(&bytes))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// This process has administrator rights. `true` when Windows does not tell.
pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    let mut info = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: the token is closed by its owner; `info` has the size that is passed.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let token = own(token);
        GetTokenInformation(
            handle(&token),
            TokenElevation,
            Some((&raw mut info).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_err()
            || info.TokenIsElevated != 0
    }
}

/// Let the program that was just started come to the front, as if the user had started it.
pub fn allow_foreground(process: u32) {
    // SAFETY: plain call; a refusal only means that the window may open behind others.
    let _ = unsafe { AllowSetForegroundWindow(process) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drive {
    Local,
    Network,
    ReadOnly,
}

pub fn drive_of(path: &Path) -> Drive {
    let text = path.to_string_lossy();
    let bare = text.strip_prefix(r"\\?\").unwrap_or(&text);
    if bare.starts_with(r"\\")
        || bare
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\"))
    {
        return Drive::Network;
    }
    let mut root = [0u16; 1024];
    // SAFETY: the buffer is passed with its length and is NUL-terminated on success.
    let kind = unsafe {
        if GetVolumePathNameW(&HSTRING::from(path), &mut root).is_err() {
            return Drive::Network;
        }
        GetDriveTypeW(PCWSTR(root.as_ptr()))
    };
    match kind {
        DRIVE_REMOTE => Drive::Network,
        DRIVE_CDROM => Drive::ReadOnly,
        _ => Drive::Local,
    }
}

const SHARE_ALL: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;

/// The same path without short names such as "RUNNER~1", so that a program always has the same one, however it was started.
pub fn long_path(path: &Path) -> PathBuf {
    let mut buffer = vec![0u16; 32 * 1024];
    // SAFETY: the buffer is passed with its length.
    let len = unsafe { GetLongPathNameW(&HSTRING::from(path), Some(&mut buffer)) } as usize;
    match buffer.get(..len) {
        Some(long) if len > 0 => OsString::from_wide(long).into(),
        _ => path.to_owned(),
    }
}

/// The name itself is a symbolic link: replacing it would not change the program it points to.
pub fn is_link(path: &Path) -> io::Result<bool> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `info` has the size that is passed.
    unsafe {
        GetFileInformationByHandleEx(
            handle(&file),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )?;
    }
    // The "name surrogate" bit. Other tags, for example of OneDrive, mark ordinary files.
    Ok(info.ReparseTag & 0x2000_0000 != 0)
}

/// Whether the program may be renamed and new files put next to it, asked without changing anything.
pub fn may_replace(exe: &Path) -> bool {
    let Some(folder) = exe.parent() else {
        return false;
    };
    let open = |path: &Path, access: u32, flags: u32| {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(SHARE_ALL)
            .custom_flags(flags)
            .open(path)
            .is_ok()
    };
    open(folder, FILE_ADD_FILE.0, FILE_FLAG_BACKUP_SEMANTICS.0) && open(exe, DELETE.0, 0)
}

/// Open for reading and, optionally, renaming, while nobody can write to, delete or rename the file.
pub fn hold(path: &Path, rename: bool) -> io::Result<File> {
    let access = GENERIC_READ.0 | if rename { DELETE.0 } else { 0 };
    OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ.0)
        .open(path)
}

/// Open a new, empty file for writing and renaming. `readable`: others may read it meanwhile; nobody else can change it.
/// `fresh`: fails when the file exists; otherwise it is emptied.
pub fn create(path: &Path, fresh: bool, readable: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .write(true)
        .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
        .share_mode(if readable { FILE_SHARE_READ.0 } else { 0 });
    if fresh {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    options.open(path)
}

/// Open a file for reading, writing and renaming, or create it. Nobody else can open it meanwhile.
pub fn go_on_with(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
        .share_mode(0)
        .open(path)
}

/// SHA-256 of the whole file and its length.
pub fn digest(file: &mut File) -> io::Result<(String, u64)> {
    let (sha, size) = begin_digest(file)?;
    Ok((hex(&sha.finalize()), size))
}

/// The same for a file that grows. Its position is at the end then.
pub fn begin_digest(file: &mut File) -> io::Result<(Sha256, u64)> {
    file.seek(SeekFrom::Start(0))?;
    let mut sha = Sha256::new();
    let mut size = 0;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok((sha, size));
        }
        sha.update(&buffer[..n]);
        size += n as u64;
    }
}

/// Rename an open file, which must have been opened with the right to delete it.
pub fn rename(file: &File, to: &Path, replace: bool) -> io::Result<()> {
    let name: Vec<u16> = to.as_os_str().encode_wide().collect();
    let size = size_of::<FILE_RENAME_INFO>() + name.len() * 2;
    let mut buffer = vec![0u64; size.div_ceil(8)];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    let set = |class, flags: u32| {
        // SAFETY: `buffer` is aligned for and larger than the structure plus the name, which needs no terminator because its
        // length is given. The flags and the BOOLEAN of the older class share their place.
        unsafe {
            (*info).Anonymous.Flags = flags;
            (*info).FileNameLength = (name.len() * 2) as u32;
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                (&raw mut (*info).FileName).cast::<u16>(),
                name.len(),
            );
            SetFileInformationByHandle(handle(file), class, info.cast(), size as u32)
        }
        .map_err(io::Error::from)
    };
    let flags = if replace {
        FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS
    } else {
        0
    };
    match set(FileRenameInfoEx, flags) {
        // FAT and exFAT know only the older way.
        Err(e)
            if is(
                &e,
                &[
                    ERROR_INVALID_PARAMETER,
                    ERROR_NOT_SUPPORTED,
                    ERROR_INVALID_FUNCTION,
                ],
            ) =>
        {
            set(FileRenameInfo, u32::from(replace))
        }
        other => other,
    }
}

/// The same for a file that may be running.
pub fn rename_path(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(DELETE.0)
        .share_mode(SHARE_ALL)
        .open(from)?;
    rename(&file, to, replace)
}

/// Replace a file as a whole: after a power cut it has either the old or the new content.
pub fn write_whole(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let part = Path::new(&part);
    // Readers find either the old file or this one, which is complete before it gets the name.
    let mut file = patiently(|| create(part, false, true))?;
    file.write_all(content)?;
    file.sync_all()?;
    patiently(|| rename(&file, path, true))?;
    // Also brings the new name to the disk, so that later steps can rely on it.
    file.sync_all()
}

/// A file of ours; it does not matter if it is not there.
pub fn remove(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if is(&e, &[ERROR_ACCESS_DENIED]) => {
            let mut rights = std::fs::metadata(path)?.permissions();
            if !rights.readonly() {
                return Err(e);
            }
            #[expect(clippy::permissions_set_readonly_false, reason = "that is about Unix")]
            rights.set_readonly(false);
            std::fs::set_permissions(path, rights)?;
            std::fs::remove_file(path)
        }
        other => other,
    }
}

fn is(error: &io::Error, codes: &[WIN32_ERROR]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| codes.iter().any(|c| c.0 == code as u32))
}

/// Somebody else has the file open at this moment.
pub fn is_busy(error: &io::Error) -> bool {
    is(error, &[ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION])
}

/// Repeat what fails only because somebody else has the file open at this moment.
pub fn patiently<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        match attempt() {
            Err(e)
                if start.elapsed() < PATIENCE
                    && is(
                        &e,
                        &[
                            ERROR_SHARING_VIOLATION,
                            ERROR_LOCK_VIOLATION,
                            ERROR_ACCESS_DENIED,
                        ],
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(40));
            }
            other => return other,
        }
    }
}
