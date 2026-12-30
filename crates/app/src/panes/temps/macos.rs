use std::ffi::OsStr;
use std::fs::{self, File, Metadata, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Not in the folder for temporary files: there the system deletes what has not been used for three days, and with it
/// what the user may have saved.
pub fn base() -> PathBuf {
    let settings = crate::settings_file();
    let ours = settings.as_deref().and_then(Path::parent);
    ours.map_or_else(std::env::temp_dir, Path::to_path_buf)
        .join("opened")
}

pub fn protect(file: &Path) -> io::Result<()> {
    let mode = fs::symlink_metadata(file)?.mode() & 0o555;
    fs::set_permissions(file, Permissions::from_mode(mode))
}

/// Its name begins with a dot, which is enough here.
pub fn hide(_: &Path) {}

pub fn show(_: &Path) {}

/// Only other windows of ours pay attention to this.
pub fn lock(list: &Path) -> io::Result<File> {
    let file = File::open(list)?;
    // Waits at most for another window that is just looking.
    file.lock_shared()?;
    Ok(file)
}

pub fn is_locked(list: &Path) -> bool {
    match File::open(list) {
        Ok(file) => !matches!(file.try_lock(), Ok(())),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

/// Not known here, and not needed: who has a file open can go on reading it after it has been deleted.
pub fn in_use(_: &Path) -> bool {
    false
}

pub fn modified(m: &Metadata) -> u64 {
    (m.mtime() as u64)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(m.mtime_nsec() as u64)
}

/// .DS_Store and lock files of programs are nobody's work.
pub fn is_clutter(name: &OsStr, _: &Metadata) -> bool {
    name.as_bytes().starts_with(b".")
}

pub fn is_link(m: &Metadata) -> bool {
    m.is_symlink()
}
