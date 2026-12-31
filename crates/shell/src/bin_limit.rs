//! How much the Recycle Bin of a drive holds. If more goes in, Windows deletes older items for good, without a word.
use std::path::Path;

/// In bytes. `Some(0)`: nothing goes to a bin there, it would be deleted for good. `None`: unknown. Only reads. WORKER.
#[cfg(windows)]
pub fn bin_limit(path: &Path) -> Option<u64> {
    use crate::util::{from_buf, reg_dword};
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeNameForVolumeMountPointW};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use windows::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_NO_ROOT_DIR, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
    };

    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    let off = |root| reg_dword(root, POLICY, "NoRecycleFiles").is_some_and(|v| v != 0);
    if off(HKEY_CURRENT_USER) || off(HKEY_LOCAL_MACHINE) {
        return Some(0);
    }
    let root = root_of(path)?;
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

/// How much may go to the Recycle Bin of this folder's drive without pushing anything out of it. `None`: any amount. 0: there
/// is no Recycle Bin. WORKER.
#[cfg(windows)]
pub fn room(folder: &Path) -> Option<u64> {
    let holds = bin_limit(folder).unwrap_or_else(|| unknown_limit(drive_size(folder)));
    Some(room_in(holds, bytes_in_bin(folder).unwrap_or(0)))
}

/// The Trash never drops anything by itself.
#[cfg(not(windows))]
pub fn room(_: &Path) -> Option<u64> {
    None
}

/// Never more than half, because others put something in it as well, and never 0 for one that is only full: it still is one.
#[cfg(windows)]
fn room_in(holds: u64, used: u64) -> u64 {
    let free = (holds - holds / 10).saturating_sub(used);
    free.min(holds.div_ceil(2)).max(holds.min(1))
}

/// Windows normally takes more than that.
#[cfg(windows)]
fn unknown_limit(drive: Option<u64>) -> u64 {
    const MOST: u64 = 10 << 30;
    drive.map_or(MOST, |size| (size / 25).min(MOST)).max(1)
}

/// What the user already has in the Recycle Bin of the drive with this folder.
#[cfg(windows)]
fn bytes_in_bin(folder: &Path) -> Option<u64> {
    use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
    let _com = crate::util::Apartment::enter();
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid string; the size of the structure is set.
    unsafe { SHQueryRecycleBinW(&root_of(folder)?, &mut info) }.ok()?;
    u64::try_from(info.i64Size).ok()
}

/// "C:\\", or the folder where the drive is mounted.
#[cfg(windows)]
fn root_of(path: &Path) -> Option<windows::core::HSTRING> {
    use crate::util::{from_buf, verbatim};
    use windows::Win32::Storage::FileSystem::GetVolumePathNameW;
    let mut root = vec![0u16; 1024];
    // SAFETY: the buffer is passed with its length.
    unsafe { GetVolumePathNameW(&verbatim(path), &mut root) }.ok()?;
    Some(windows::core::HSTRING::from(from_buf(&root).as_os_str()))
}

/// Size of the drive with this folder, in bytes. WORKER.
#[cfg(windows)]
fn drive_size(path: &Path) -> Option<u64> {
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

    #[test]
    fn room_that_is_left() {
        const GB: u64 = 1 << 30;
        assert_eq!(room_in(0, 0), 0);
        assert_eq!(room_in(10 * GB, 0), 5 * GB);
        assert_eq!(room_in(10 * GB, 3 * GB), 5 * GB);
        assert_eq!(room_in(10 * GB, 7 * GB), 2 * GB);
        // Full, or more than full: there still is a Recycle Bin.
        assert_eq!(room_in(10 * GB, 9 * GB), 1);
        assert_eq!(room_in(10 * GB, 50 * GB), 1);
        assert_eq!(room_in(1, 0), 1);
        assert_eq!(room_in(unknown_limit(Some(100 * GB)), 0), 2 * GB);
        assert_eq!(room_in(unknown_limit(Some(1000 * GB)), 0), 5 * GB);
        assert_eq!(room_in(unknown_limit(None), 0), 5 * GB);
        assert_eq!(unknown_limit(Some(0)), 1);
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

    #[test]
    #[ignore = "asks the Windows shell"]
    fn what_is_in_the_bin_counts() {
        let t = tempfile::tempdir().unwrap();
        let used = bytes_in_bin(t.path()).unwrap();
        assert!(used <= crate::places::recycle_bin_info().1);
        println!("used {used}, room {:?}", room(t.path()));
        assert!(room(t.path()).is_some());
    }
}
