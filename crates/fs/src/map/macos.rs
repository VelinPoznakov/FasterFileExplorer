use std::fs::File;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::Path;

/// Map a file for the rest of the process's life. The pages are shared with every other program using the file and
/// are read from disk only when touched. Meant for files that nobody rewrites in place, such as installed fonts.
///
/// macOS lets anybody shorten a mapped file, and then we would crash. Therefore only files on volumes that cannot be
/// written to are mapped, above all those of the system itself. Others are read into memory.
pub fn map_static(path: &Path) -> Option<&'static [u8]> {
    let mut file = crate::read::open(path).ok()?;
    if crate::read::is_cloud_only(&file).ok()? {
        return None;
    }
    let len = usize::try_from(file.metadata().ok()?.len())
        .ok()
        .filter(|&n| n > 0)?;
    if !on_read_only_volume(&file) {
        let mut content = Vec::with_capacity(len);
        file.read_to_end(&mut content).ok()?;
        return (!content.is_empty()).then(|| &*content.leak());
    }
    // SAFETY: a new read-only mapping of the whole file. It is never unmapped and stays valid after the file is closed,
    // and nobody can change the file, so a 'static slice of its length is sound.
    unsafe {
        let view = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        );
        (view != libc::MAP_FAILED).then(|| std::slice::from_raw_parts(view.cast(), len))
    }
}

fn on_read_only_volume(file: &File) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: open file; the structure is only read after the call has filled it.
    unsafe {
        libc::fstatfs(file.as_raw_fd(), info.as_mut_ptr()) == 0
            && info.assume_init().f_flags & libc::MNT_RDONLY as u32 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_files_are_mapped() {
        let path = Path::new("/System/Library/CoreServices/SystemVersion.plist");
        assert!(on_read_only_volume(&File::open(path).unwrap()));
        assert_eq!(map_static(path), Some(&std::fs::read(path).unwrap()[..]));
    }
}
