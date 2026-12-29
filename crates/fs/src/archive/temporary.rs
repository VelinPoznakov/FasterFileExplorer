//! Files under a temporary name until they are complete. What a killed process leaves behind is recognised by its name and
//! removed by the next operation in the same folder.
use crate::list::{child, find, verbatim};
use crate::win::is_win32;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INVALID_PARAMETER, FILETIME, GENERIC_WRITE,
    HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    FILE_DISPOSITION_INFO_EX_FLAGS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_INFO_BY_HANDLE_CLASS,
    FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FileDispositionInfo, FileDispositionInfoEx,
    FileRenameInfo, SetFileInformationByHandle,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// A new file. It is removed when this is dropped, unless it has got its final name. Both go through the handle it was
/// created with, so they always mean this very file and cannot be refused later.
pub(super) struct Temporary {
    path: PathBuf,
    file: File,
    placed: bool,
}

impl Temporary {
    pub fn create(folder: &Path) -> io::Result<Self> {
        let path = child(&verbatim(folder), OsStr::new(&new_name()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE.0 | DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            placed: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// Give the file its final name, on the same volume. Fails with `AlreadyExists` instead of replacing anything.
    pub fn place(&mut self, to: &Path) -> io::Result<()> {
        let to = verbatim(to);
        let name: Vec<u16> = to.as_os_str().encode_wide().collect();
        let size = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + (name.len() + 1) * 2;
        let words = size.max(size_of::<FILE_RENAME_INFO>()).div_ceil(8);
        let mut buffer = vec![0u64; words];
        // SAFETY: the zeroed, aligned buffer has room for the structure with the whole name and its terminator.
        let result = unsafe {
            let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
            (*info).FileNameLength = (name.len() * 2) as u32;
            let target = (&raw mut (*info).FileName).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), target, name.len());
            SetFileInformationByHandle(
                HANDLE(self.file.as_raw_handle()),
                FileRenameInfo,
                info.cast(),
                (words * 8) as u32,
            )
        };
        match result.map_err(io::Error::from) {
            // This is what Windows says when a folder has that name.
            Err(e) if is_win32(&e, &[ERROR_ACCESS_DENIED]) && to.symlink_metadata().is_ok() => {
                Err(io::Error::from_raw_os_error(ERROR_ALREADY_EXISTS.0 as i32))
            }
            Err(e) => Err(e),
            Ok(()) => {
                self.placed = true;
                Ok(())
            }
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.placed {
            dispose(&self.file);
        }
    }
}

/// Delete an open file. There is nothing to be done about a failure.
fn dispose(file: &File) {
    let set = |class: FILE_INFO_BY_HANDLE_CLASS, info: *const core::ffi::c_void, size: usize| {
        // SAFETY: both callers below pass a live structure that belongs to the class, with its size.
        unsafe {
            SetFileInformationByHandle(HANDLE(file.as_raw_handle()), class, info, size as u32)
        }
    };
    let flags = FILE_DISPOSITION_FLAG_DELETE.0
        | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
        | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0;
    let modern = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(flags),
    };
    if set(
        FileDispositionInfoEx,
        (&raw const modern).cast(),
        size_of_val(&modern),
    )
    .is_err()
    {
        // FAT, exFAT, many servers.
        let classic = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        let _ = set(
            FileDispositionInfo,
            (&raw const classic).cast(),
            size_of_val(&classic),
        );
    }
}

// The names are those of the copy engine (`fx_shell::ops::held`), so that each cleans up after the other: computer, process
// number, process start, running number. The two must stay the same. This engine counts from far above, so that the names
// of one process never meet.
const PREFIX: &str = "~copy-";
const SUFFIX: &str = ".tmp";
const FIRST_NUMBER: u64 = 1 << 32;

fn name_of(computer: u32, process: u32, start: u64, number: u64) -> String {
    format!("{PREFIX}{computer:08x}-{process:x}-{start:016x}-{number:x}{SUFFIX}")
}

fn new_name() -> String {
    static NUMBER: AtomicU64 = AtomicU64::new(FIRST_NUMBER);
    name_of(
        *COMPUTER,
        std::process::id(),
        *STARTED,
        NUMBER.fetch_add(1, Ordering::Relaxed),
    )
}

/// When this process was started: together with its number that is unique on this computer. 0 = unknown.
static STARTED: LazyLock<u64> = LazyLock::new(|| {
    // SAFETY: the pseudo handle of the current process is always valid.
    started(unsafe { GetCurrentProcess() }).unwrap_or(0)
});

fn started(process: HANDLE) -> Option<u64> {
    let (mut created, mut other) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [exit, kernel, user] = &mut other;
    // SAFETY: valid handle, and pointers to live locals.
    unsafe { GetProcessTimes(process, &mut created, exit, kernel, user) }.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Tells this computer from others that use the same shared folder: a hash (FNV-1a) of its name.
static COMPUTER: LazyLock<u32> = LazyLock::new(|| {
    let name = std::env::var_os("COMPUTERNAME").unwrap_or_default();
    name.as_encoded_bytes()
        .iter()
        .fold(0x811c_9dc5, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
        })
});

/// Whether this name was given by a process of ours, on this computer, that no longer exists. In doubt no.
fn is_stale(name: &str) -> bool {
    let Some(numbers) = name
        .strip_prefix(PREFIX)
        .and_then(|n| n.strip_suffix(SUFFIX))
        .and_then(|n| {
            n.split('-')
                .map(|part| u64::from_str_radix(part, 16).ok())
                .collect::<Option<Vec<_>>>()
        })
    else {
        return false;
    };
    let [_, process, start, number] = numbers[..] else {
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
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: no pointers involved.
    match unsafe { OpenProcess(access, false, process) } {
        Ok(handle) => {
            let handle = crate::win::Handle::new(handle);
            // Another process that has got the number of ours, or ours after its end while somebody still refers to it.
            started(handle.raw()).is_some_and(|now| now != start)
                // SAFETY: the handle is open and allows waiting.
                || unsafe { WaitForSingleObject(handle.raw(), 0) } == WAIT_OBJECT_0
        }
        // "Invalid parameter" means that there is no such process.
        Err(e) => is_win32(&e.into(), &[ERROR_INVALID_PARAMETER]),
    }
}

/// Remove the unfinished files that killed or crashed processes of ours have left in `folder`.
pub(super) fn clean_up(folder: &Path) {
    let Ok(names) = find(folder, &format!("{PREFIX}*{SUFFIX}")) else {
        return;
    };
    for name in names {
        if !name.to_str().is_some_and(is_stale) {
            continue;
        }
        let opened = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(child(&verbatim(folder), &name));
        if let Ok(file) = opened
            && file.metadata().is_ok_and(|m| m.is_file())
        {
            dispose(&file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn same_scheme_as_the_copy_engine() {
        assert_eq!(
            name_of(0xab, 0x1234, 0x1dc_0000_0000, 0x1_0000_0000),
            "~copy-000000ab-1234-000001dc00000000-100000000.tmp"
        );
    }

    #[test]
    fn only_files_of_dead_processes_are_removed() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let dead = 0xffff_fff0;
        let stale = [
            name_of(*COMPUTER, dead, *STARTED, 1),
            // The number of a living process, but another start.
            name_of(*COMPUTER, std::process::id(), *STARTED - 1, FIRST_NUMBER),
        ];
        let folder = name_of(*COMPUTER, dead, *STARTED, 2);
        let link = name_of(*COMPUTER, dead, *STARTED, 3);
        let mut kept = vec![
            new_name(),
            name_of(!*COMPUTER, dead, *STARTED, 1),
            name_of(*COMPUTER, dead, 0, 1),
            // Not written exactly like ours.
            name_of(*COMPUTER, dead, *STARTED, 4).replace("~copy", "~Copy"),
            name_of(*COMPUTER, dead, *STARTED, 0xab).replace("-ab.", "-AB."),
            name_of(*COMPUTER, dead, *STARTED, 5).replace("-5.", "-05."),
            name_of(*COMPUTER, dead, *STARTED, 6).replace(".tmp", " (2).tmp"),
            format!("x{}", stale[0]),
            format!("{}.txt", stale[0]),
            "~1a2b-0-1dc.zip.tmp".into(),
            "~copy-.tmp".into(),
            "~copy-1-2-3.tmp".into(),
            "~copy-+1-2-3-4.tmp".into(),
            "~copy-my notes.tmp".into(),
        ];
        for name in stale.iter().chain(&kept) {
            fs::write(d.join(name), name).unwrap();
        }
        fs::create_dir(d.join(&folder)).unwrap();
        fs::create_dir(d.join("target")).unwrap();
        fs::write(d.join("target/file"), "x").unwrap();
        crate::testing::junction(&d.join(&link), &d.join("target"));
        clean_up(d);
        kept.extend([folder, link, "target".into()]);
        kept.sort();
        assert_eq!(names(d), kept);
        assert!(d.join("target/file").exists());
        clean_up(&d.join("missing"));
    }

    #[test]
    fn placing_never_replaces() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        fs::write(d.join("file"), "old").unwrap();
        fs::create_dir(d.join("folder")).unwrap();
        let mut temporary = Temporary::create(d).unwrap();
        temporary.file().write_all(b"new").unwrap();
        for taken in ["file", "FILE", "folder"] {
            let e = temporary.place(&d.join(taken)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{taken}");
        }
        temporary.place(&d.join("folder").join("final")).unwrap();
        drop(temporary);
        assert_eq!(fs::read(d.join("file")).unwrap(), b"old");
        assert_eq!(fs::read(d.join("folder/final")).unwrap(), b"new");
        assert_eq!(names(d), ["file", "folder"]);

        let temporary = Temporary::create(d).unwrap();
        assert!(temporary.path().exists());
        drop(temporary);
        assert_eq!(names(d), ["file", "folder"]);
        assert!(Temporary::create(&d.join("missing")).is_err());
    }
}
