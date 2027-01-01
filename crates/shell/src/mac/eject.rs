//! Taking off drives, and disconnecting from servers.
use super::places::{all_mounts, is_ejectable, mount, mounted_at, source};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSURL;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The system has only this number to say it.
const IN_USE: isize = -47;

const OTHERS_OPEN: &str = "This drive is closed, but do not unplug it yet: another part of the same device is still open. Eject that as well.";

/// WORKER: takes as long as the disk needs to write what is left.
pub fn eject(root: &Path) -> Result<(), String> {
    let mounted = mount(root).ok_or("This drive is not connected any more.")?;
    // Asked again, because the list on the screen may be older than the drive.
    if !is_ejectable(&mounted) {
        return Err("This drive is built into the computer. It cannot be ejected.".into());
    }
    let Some(disk) = disk_of(&source(&mounted)) else {
        return eject_all(root);
    };
    let device = device_of(&disk);
    // The system may close everything on a device when one volume is ejected. The user has been asked about this one only.
    if device.as_deref().is_none_or(|d| has_others(d, root)) {
        let path = root.to_str().ok_or("The name is not valid there.")?;
        return Err(match diskutil(&["unmount", path]) {
            Some(_) => OTHERS_OPEN.into(),
            None => "macOS could not close this drive. It may still be in use.".into(),
        });
    }
    eject_all(root)?;
    // With APFS, the system closes the volume and leaves the device alone, even if there is nothing else on it.
    let device = device.as_deref().unwrap_or(&disk);
    // The disk that the system makes up for APFS may go before the one that can be touched.
    let is_gone = || is_gone(&disk) && is_gone(device);
    // A busy computer may need several seconds.
    for _ in 0..7 {
        if is_gone() {
            return Ok(());
        }
        if has_others(device, root) {
            return Err(OTHERS_OPEN.into());
        }
        diskutil(&["eject", device]);
    }
    if is_gone() {
        return Ok(());
    }
    Err("This drive is closed, but macOS has not let go of the device yet. Wait a little before you unplug it.".into())
}

fn eject_all(root: &Path) -> Result<(), String> {
    autoreleasepool(|_| {
        let url = NSURL::from_directory_path(root).ok_or("The name is not valid there.")?;
        NSWorkspace::sharedWorkspace()
            .unmountAndEjectDeviceAtURL_error(&url)
            .map_err(|e| match e.code() {
                IN_USE => "This drive is still in use. Close the files and programs that use it, then try again.".into(),
                // In the language of the user.
                _ => e.localizedDescription().to_string(),
            })
    })
}

/// "disk4" for something mounted from "/dev/disk4s1". `None` for servers.
fn disk_of(source: &str) -> Option<String> {
    if source.starts_with("//") {
        return None;
    }
    source.split('/').find_map(|part| {
        let rest = part.strip_prefix("disk")?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0).then(|| part[.."disk".len() + digits].to_owned())
    })
}

/// The system takes a moment to forget a device.
fn is_gone(disk: &str) -> bool {
    let path: PathBuf = Path::new("/dev").join(disk);
    let start = Instant::now();
    while path.symlink_metadata().is_ok() {
        if start.elapsed() > Duration::from_millis(1500) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

fn diskutil(args: &[&str]) -> Option<Output> {
    let output = Command::new("/usr/sbin/diskutil")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output)
}

/// The disk that can be touched. Volumes of APFS are on one that the system makes up, which lies on a part of it.
fn device_of(disk: &str) -> Option<String> {
    let info = diskutil(&["info", "-plist", disk])?;
    physical(&String::from_utf8_lossy(&info.stdout), disk)
}

fn physical(info: &str, disk: &str) -> Option<String> {
    match info.split_once("<key>APFSPhysicalStores</key>") {
        Some((_, stores)) => {
            let (_, first) = stores.split_once("<string>")?;
            disk_of(first.split_once("</string>")?.0)
        }
        None => Some(disk.to_owned()),
    }
}

/// Whether anything but `root` is open on the device. Not knowing it counts as open.
fn has_others(device: &str, root: &Path) -> bool {
    all_mounts().iter().any(|m| {
        let at = mounted_at(m);
        at != root
            && disk_of(&source(m)).is_some_and(|disk| match device_of(&disk) {
                Some(other) => other == device,
                // Perhaps it was taken off just now.
                None => mount(at).is_some(),
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks() {
        let disk = disk_of;
        assert_eq!(disk("/dev/disk4s1").unwrap(), "disk4");
        assert_eq!(disk("/dev/disk12").unwrap(), "disk12");
        assert_eq!(disk("/dev/disk3s1s1").unwrap(), "disk3");
        assert_eq!(disk("msdos://disk5s2/STICK").unwrap(), "disk5");
        assert_eq!(disk("//anna@server/disk4"), None);
        assert_eq!(disk("devfs"), None);
        assert_eq!(disk("/dev/disk"), None);
    }

    #[test]
    fn devices() {
        let info = "<dict><key>APFSPhysicalStores</key><array><dict><key>APFSPhysicalStore</key>\n<string>disk7s2</string></dict></array><key>x</key><string>disk1</string></dict>";
        assert_eq!(physical(info, "disk8").unwrap(), "disk7");
        let plain = "<dict><key>DeviceIdentifier</key><string>disk4</string></dict>";
        assert_eq!(physical(plain, "disk4").unwrap(), "disk4");
        // Nobody knows.
        assert_eq!(
            physical("<key>APFSPhysicalStores</key><array/>", "disk8"),
            None
        );
    }

    /// Nothing here can reach the system: both are refused before it is asked.
    #[test]
    fn what_cannot_be_ejected() {
        assert!(eject(Path::new("/")).unwrap_err().contains("built into"));
        let dir = tempfile::tempdir().unwrap();
        for root in [dir.path(), &dir.path().join("none"), Path::new("relative")] {
            let error = eject(root).unwrap_err();
            assert!(error.contains("not connected"), "{root:?}: {error}");
        }
    }
}
