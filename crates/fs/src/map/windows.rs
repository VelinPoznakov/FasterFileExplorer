use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY,
};

/// Map a file for the rest of the process's life. The pages are shared with every other program using the file and
/// are read from disk only when touched. Meant for files that nobody rewrites in place, such as installed fonts:
/// Windows refuses to truncate a file while it is mapped.
pub fn map_static(path: &Path) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len())
        .ok()
        .filter(|&n| n > 0)?;
    // SAFETY: the file handle is valid for both calls. A successful view covers the whole file, is never unmapped and
    // stays valid after the handles are closed, so a 'static slice of its length is sound.
    unsafe {
        let mapping = CreateFileMappingW(
            HANDLE(file.as_raw_handle()),
            None,
            PAGE_READONLY,
            0,
            0,
            None,
        )
        .ok()?;
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        let _ = CloseHandle(mapping);
        if view.Value.is_null() {
            return None;
        }
        Some(std::slice::from_raw_parts(view.Value.cast::<u8>(), len))
    }
}
