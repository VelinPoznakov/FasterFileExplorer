//! Small RAII and string helpers around the raw Win32 calls.
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::core::PCWSTR;

/// Owned kernel handle.
pub(crate) struct Handle(HANDLE);

// SAFETY: kernel handles are process-wide, any thread may use or close them.
unsafe impl Send for Handle {}
// SAFETY: as above; the kernel synchronises concurrent use.
unsafe impl Sync for Handle {}

impl Handle {
    /// Takes ownership of a valid handle that must be released with `CloseHandle`.
    pub(crate) fn new(raw: HANDLE) -> Self {
        Self(raw)
    }
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: we own the handle and nobody uses it after drop. Nothing useful can be done on failure.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// NUL-terminated UTF-16 of `path` in its verbatim form.
pub(crate) fn wide(path: &Path) -> io::Result<Vec<u16>> {
    terminated(
        crate::list::verbatim(path)
            .as_os_str()
            .encode_wide()
            .collect(),
    )
}

pub(crate) fn terminated(mut units: Vec<u16>) -> io::Result<Vec<u16>> {
    if units.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains a NUL character",
        ));
    }
    units.push(0);
    Ok(units)
}

/// Open an existing item with full sharing, so that nobody is ever blocked by us.
pub(crate) fn open_existing(
    path: &Path,
    access: u32,
    flags: FILE_FLAGS_AND_ATTRIBUTES,
) -> io::Result<Handle> {
    let wide = wide(path)?;
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let raw = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }?;
    Ok(Handle::new(raw))
}

/// Whether `err` stands for one of these Win32 error codes.
pub(crate) fn is_win32(err: &io::Error, codes: &[WIN32_ERROR]) -> bool {
    err.raw_os_error()
        .is_some_and(|c| codes.iter().any(|w| w.0 as i32 == c))
}
