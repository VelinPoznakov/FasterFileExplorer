//! An open file keeps all folders above it from being renamed. While the helper reads a file for seconds that would be an
//! "access denied" out of nowhere for the user. With an opportunistic lock the file system tells us that somebody wants to
//! do so, and lets that operation wait until the file is closed.
use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Ioctl::{
    FSCTL_REQUEST_OPLOCK, OPLOCK_LEVEL_CACHE_HANDLE, OPLOCK_LEVEL_CACHE_READ,
    REQUEST_OPLOCK_CURRENT_VERSION, REQUEST_OPLOCK_INPUT_BUFFER, REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
    REQUEST_OPLOCK_OUTPUT_BUFFER,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCWSTR;

struct Block {
    overlapped: OVERLAPPED,
    output: REQUEST_OPLOCK_OUTPUT_BUFFER,
}

/// Whoever is waiting goes on when this is dropped; all other handles to the file must be closed by then.
struct Lock {
    file: File,
    event: HANDLE,
    /// From `Box::into_raw`: the system writes to it until the request is over.
    block: *mut Block,
}

impl Lock {
    /// `None` where this does not exist (FAT, some servers); then things are as they were.
    fn take(path: &Path) -> Option<Self> {
        let file = OpenOptions::new()
            .access_mode(GENERIC_READ.0)
            .share_mode(0x7)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(path)
            .ok()?;
        // SAFETY: no pointers; manual reset, not signalled.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.ok()?;
        let block = Box::into_raw(Box::new(Block {
            overlapped: OVERLAPPED {
                hEvent: event,
                ..Default::default()
            },
            output: Default::default(),
        }));
        let input = REQUEST_OPLOCK_INPUT_BUFFER {
            StructureVersion: REQUEST_OPLOCK_CURRENT_VERSION as u16,
            StructureLength: size_of::<REQUEST_OPLOCK_INPUT_BUFFER>() as u16,
            RequestedOplockLevel: OPLOCK_LEVEL_CACHE_READ | OPLOCK_LEVEL_CACHE_HANDLE,
            Flags: REQUEST_OPLOCK_INPUT_FLAG_REQUEST,
        };
        // SAFETY: the input is copied during the call; the block stays alive until the request is over (see `drop`).
        let result = unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_REQUEST_OPLOCK,
                Some((&raw const input).cast()),
                size_of_val(&input) as u32,
                Some((&raw mut (*block).output).cast()),
                size_of::<REQUEST_OPLOCK_OUTPUT_BUFFER>() as u32,
                None,
                Some(&raw mut (*block).overlapped),
            )
        };
        if result.is_err_and(|e| e.code() == ERROR_IO_PENDING.to_hresult()) {
            return Some(Self { file, event, block });
        }
        // SAFETY: nothing is pending, so both are ours alone.
        unsafe {
            drop(Box::from_raw(block));
            let _ = CloseHandle(event);
        }
        None
    }

    fn is_broken(&self) -> bool {
        // SAFETY: valid handle.
        unsafe { WaitForSingleObject(self.event, 0) == WAIT_OBJECT_0 }
    }
}

/// Keeps the lock while a file is being read.
pub struct Courtesy<'a> {
    path: &'a Path,
    lock: RefCell<Option<Lock>>,
}

impl<'a> Courtesy<'a> {
    pub fn for_file(path: &'a Path) -> Self {
        Self {
            path,
            lock: RefCell::new(Lock::take(path)),
        }
    }

    #[cfg(test)]
    pub fn is_possible(&self) -> bool {
        self.lock.borrow().is_some()
    }

    /// Somebody is waiting for the file to be closed.
    pub fn is_wanted(&self) -> bool {
        let mut lock = self.lock.borrow_mut();
        let Some(current) = lock.as_ref().filter(|l| l.is_broken()) else {
            return false;
        };
        // SAFETY: the request is over, so nobody writes to the block any more.
        if unsafe { (*current.block).output.NewOplockLevel } != 0 {
            return true;
        }
        // Somebody has only written to the file, which breaks the lock too but waits for nobody.
        *lock = None;
        *lock = Lock::take(self.path);
        false
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let file = HANDLE(self.file.as_raw_handle());
        let mut bytes = 0;
        // SAFETY: the request belongs to this file; after the wait the system does not touch the block any more.
        unsafe {
            let overlapped = &raw const (*self.block).overlapped;
            let _ = CancelIoEx(file, Some(overlapped));
            let _ = GetOverlappedResult(file, overlapped, &mut bytes, true);
            drop(Box::from_raw(self.block));
            let _ = CloseHandle(self.event);
        }
    }
}
