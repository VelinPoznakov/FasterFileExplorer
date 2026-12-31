//! How much the Recycle Bin of a drive holds. If more goes in, Windows deletes older items for good, without a word.
use std::path::Path;

/// In bytes. `Some(0)`: nothing goes to a bin there, it would be deleted for good. `None`: unknown. Only reads. WORKER.
#[cfg(windows)]
pub fn bin_limit(path: &Path) -> Option<u64> {
    use crate::util::{from_buf, reg_dword, verbatim};
    use windows::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
    };
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use windows::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_NO_ROOT_DIR, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
    };
    use windows::core::HSTRING;

    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let off = |root| reg_dword(root, POLICY, "NoRecycleFiles").is_some_and(|v| v != 0);
    if off(HKEY_CURRENT_USER) || off(HKEY_LOCAL_MACHINE) {
        return Some(0);
    }
    let mut root = vec![0u16; 1024];
    // SAFETY: the buffer is passed with its length.
    unsafe { GetVolumePathNameW(&verbatim(path), &mut root) }.ok()?;
    let root = HSTRING::from(from_buf(&root).as_os_str());
    // SAFETY: valid string.
    match unsafe { GetDriveTypeW(&root) } {
        DRIVE_REMOTE | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK => return Some(0),
        DRIVE_NO_ROOT_DIR => return None,
        _ => {}
    }
    let mut name = [0u16; 64];
    // SAFETY: valid string that ends with a backslash; the buffer is passed with its length.
    unsafe { GetVolumeNameForVolumeMountPointW(&root, &mut name) }.ok()?;
    let name = from_buf(&name);
    let key = key_of(name.to_str()?)?;
    limit(
        reg_dword(HKEY_CURRENT_USER, &key, "NukeOnDelete"),
        reg_dword(HKEY_CURRENT_USER, &key, "MaxCapacity"),
    )
}

#[cfg(not(windows))]
pub fn bin_limit(_: &Path) -> Option<u64> {
    None
}

/// Size of the drive with this folder, in bytes. WORKER.
#[cfg(windows)]
pub fn drive_size(path: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut total = 0;
    // SAFETY: valid string, and a live local.
    unsafe { GetDiskFreeSpaceExW(&crate::util::verbatim(path), None, Some(&mut total), None) }
        .ok()?;
    Some(total)
}

/// `volume`: `\\?\Volume{guid}\`.
#[cfg(windows)]
fn key_of(volume: &str) -> Option<String> {
    let guid = &volume[volume.find('{')?..=volume.find('}')?];
    Some(format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"
    ))
}

#[cfg(windows)]
fn limit(nuke: Option<u32>, megabytes: Option<u32>) -> Option<u64> {
    match nuke {
        Some(on) if on != 0 => Some(0),
        _ => megabytes.map(|mb| u64::from(mb) << 20),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn values() {
        assert_eq!(limit(Some(1), Some(5000)), Some(0));
        assert_eq!(limit(Some(0), Some(5000)), Some(5000 << 20));
        assert_eq!(limit(None, Some(u32::MAX)), Some(u64::from(u32::MAX) << 20));
        assert_eq!(limit(Some(0), None), None);
        let key = key_of(r"\\?\Volume{12-ab}\").unwrap();
        assert!(key.ends_with(r"\BitBucket\Volume\{12-ab}"), "{key}");
        assert_eq!(key_of(r"C:\"), None);
        assert_eq!(bin_limit(Path::new(r"\\?\Volume{none}\x")), None);
    }

    /// Whatever the settings of this computer are, the same for every folder of the drive.
    #[test]
    fn every_folder_of_a_drive_has_the_same_bin() {
        let t = tempfile::tempdir().unwrap();
        let inside = t.path().join("a folder that does not exist");
        assert_eq!(bin_limit(t.path()), bin_limit(&inside));
        assert!(drive_size(t.path()).unwrap() > 0);
        assert_eq!(drive_size(&inside), None);
    }
}
