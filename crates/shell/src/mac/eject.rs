//! Taking off drives, and disconnecting from servers.
use super::places::{is_ejectable, mount, source};
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSURL;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The system has only this number to say it.
const IN_USE: isize = -47;

/// WORKER: takes as long as the disk needs to write what is left.
pub fn eject(root: &Path) -> Result<(), String> {
    let mounted = mount(root).ok_or("This drive is not connected any more.")?;
    // Asked again, because the list on the screen may be older than the drive.
    if !is_ejectable(&mounted) {
        return Err("This drive is built into the computer. It cannot be ejected.".into());
    }
    let disk = disk_of(&source(&mounted));
    autoreleasepool(|_| {
        let url = NSURL::from_directory_path(root).ok_or("The name is not valid there.")?;
        // The other reasons come in the language of the user.
        NSWorkspace::sharedWorkspace()
            .unmountAndEjectDeviceAtURL_error(&url)
            .map_err(|e| match e.code() {
                IN_USE => "This drive is still in use. Close the files and programs that use it, then try again.".into(),
                _ => e.localizedDescription().to_string(),
            })
    })?;
    if disk.is_some_and(|disk| !is_gone(&disk)) {
        return Err("This drive is closed, but do not unplug it yet: another part of the same device is still in use. Eject that as well.".into());
    }
    Ok(())
}

/// "/dev/disk4" for something mounted from "/dev/disk4s1". `None` for servers.
fn disk_of(source: &str) -> Option<PathBuf> {
    if source.starts_with("//") {
        return None;
    }
    source.split('/').find_map(|part| {
        let rest = part.strip_prefix("disk")?;
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        (digits > 0).then(|| Path::new("/dev").join(&part[.."disk".len() + digits]))
    })
}

/// The system takes a moment to forget a device.
fn is_gone(disk: &Path) -> bool {
    let start = Instant::now();
    while disk.symlink_metadata().is_ok() {
        if start.elapsed() > Duration::from_secs(4) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks() {
        let disk = |source| disk_of(source).map(|p| p.display().to_string());
        assert_eq!(disk("/dev/disk4s1").unwrap(), "/dev/disk4");
        assert_eq!(disk("/dev/disk12").unwrap(), "/dev/disk12");
        assert_eq!(disk("/dev/disk3s1s1").unwrap(), "/dev/disk3");
        assert_eq!(disk("msdos://disk5s2/STICK").unwrap(), "/dev/disk5");
        assert_eq!(disk("//anna@server/disk4"), None);
        assert_eq!(disk("devfs"), None);
        assert_eq!(disk("/dev/disk"), None);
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
