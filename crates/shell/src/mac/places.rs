use super::NOT_YET;
pub use crate::types::{Drive, DriveKind, Place};
use fx_core::Entry;
use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSFileManager, NSNumber, NSString, NSURL, NSURLResourceKey, NSURLVolumeIsEjectableKey,
    NSURLVolumeIsInternalKey, NSURLVolumeIsRemovableKey,
};
use std::ffi::{CStr, OsStr};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

fn home() -> Option<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute())
}

/// The name that the Finder shows, in the language of the user.
pub(super) fn display_name(path: &Path) -> String {
    match path.to_str() {
        Some(text) => autoreleasepool(|_| {
            let name = NSFileManager::defaultManager().displayNameAtPath(&NSString::from_str(text));
            name.to_string()
        }),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Desktop, Downloads, Documents, Pictures, Music, Movies: those that exist.
pub fn known_folders() -> Vec<Place> {
    const NAMES: [&str; 6] = [
        "Desktop",
        "Downloads",
        "Documents",
        "Pictures",
        "Music",
        "Movies",
    ];
    let home = home();
    let paths = home.iter().flat_map(|h| NAMES.map(|n| h.join(n)));
    paths.filter(|p| p.is_dir()).map(place).collect()
}

/// Folders of the system and of programs, which need every file in them. Also those with the same names on the volume of
/// `folder`: a second system, or programs installed there. Some may not exist.
pub fn system_folders(folder: &Path) -> Vec<PathBuf> {
    const FOLDERS: [&str; 12] = [
        "/Applications",
        "/Library",
        "/Network",
        "/System",
        "/bin",
        "/cores",
        "/dev",
        "/nix",
        "/opt",
        "/private",
        "/sbin",
        "/usr",
    ];
    let home = home();
    let user = home
        .iter()
        .flat_map(|h| ["Library", "Applications"].map(|n| h.join(n)));
    let mut all: Vec<PathBuf> = FOLDERS.iter().map(PathBuf::from).chain(user).collect();
    if let Ok(below) = folder.strip_prefix("/Volumes")
        && let Some(name) = below.iter().next()
    {
        let volume = Path::new("/Volumes").join(name);
        all.extend(FOLDERS.iter().map(|f| volume.join(&f[1..])));
    }
    all
}

/// The path without links and short names, or the same one if it cannot be found out. WORKER.
pub fn real_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.into())
}

fn place(path: PathBuf) -> Place {
    Place {
        name: display_name(&path),
        path,
    }
}

/// iCloud Drive, and the folders of other services.
pub fn cloud_folders() -> Vec<Place> {
    let Some(library) = home().map(|h| h.join("Library")) else {
        return Vec::new();
    };
    let icloud = Place {
        name: "iCloud Drive".into(),
        path: library.join("Mobile Documents/com~apple~CloudDocs"),
    };
    let others = std::fs::read_dir(library.join("CloudStorage"));
    let mut others: Vec<Place> = others
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.is_dir())
        .map(place)
        .collect();
    others.sort_by_key(|p| p.name.to_lowercase());
    let icloud = Some(icloud).filter(|p| p.path.is_dir());
    icloud.into_iter().chain(others).collect()
}

/// The Finder does not tell what is in its sidebar.
pub fn explorer_pins() -> Vec<Place> {
    Vec::new()
}

/// Mounted volumes as the system knows them, without asking a server that may be gone.
fn mounts() -> Vec<libc::statfs> {
    let mut list = all_mounts();
    list.retain(|m| m.f_flags & libc::MNT_DONTBROWSE as u32 == 0);
    list
}

/// Also those that the Finder does not show.
pub(super) fn all_mounts() -> Vec<libc::statfs> {
    let get = |list: *mut libc::statfs, room: usize| {
        let bytes = (room * size_of::<libc::statfs>()) as libc::c_int;
        // SAFETY: `list` has room for that many bytes; if it is null, the call only counts.
        let count = unsafe { libc::getfsstat(list, bytes, libc::MNT_NOWAIT) };
        usize::try_from(count).unwrap_or(0)
    };
    // Some more may be mounted between the two calls.
    let room = get(std::ptr::null_mut(), 0) + 8;
    let mut list = Vec::with_capacity(room);
    let count = get(list.as_mut_ptr(), room).min(room);
    // SAFETY: the system has filled that many.
    unsafe { list.set_len(count) };
    list
}

fn text(field: &[libc::c_char]) -> &OsStr {
    // SAFETY: the system ends these names with a zero inside of the field.
    OsStr::from_bytes(unsafe { CStr::from_ptr(field.as_ptr()) }.to_bytes())
}

/// The volume that is mounted exactly there.
pub(super) fn mount(root: &Path) -> Option<libc::statfs> {
    all_mounts()
        .into_iter()
        .find(|m| text(&m.f_mntonname) == root.as_os_str())
}

/// The folder in which it is shown.
pub(super) fn mounted_at(m: &libc::statfs) -> &Path {
    Path::new(text(&m.f_mntonname))
}

/// The device or server that it comes from.
pub(super) fn source(m: &libc::statfs) -> String {
    text(&m.f_mntfromname).to_string_lossy().into_owned()
}

/// Whether the user can take it off. Never a volume of the system, some of which are disk images, nor one on a disk inside
/// of the computer.
pub(super) fn is_ejectable(m: &libc::statfs) -> bool {
    let root = Path::new(text(&m.f_mntonname));
    if root == Path::new("/")
        || root.starts_with("/System")
        || m.f_flags & libc::MNT_ROOTFS as u32 != 0
    {
        return false;
    }
    match kind(&text(&m.f_fstypename).to_string_lossy(), m.f_flags) {
        DriveKind::Network | DriveKind::Optical => return true,
        _ => {}
    }
    autoreleasepool(|_| {
        let Some(url) = NSURL::from_directory_path(root) else {
            return false;
        };
        // SAFETY: constants of the system.
        let [internal, removable, ejectable] = unsafe {
            [
                NSURLVolumeIsInternalKey,
                NSURLVolumeIsRemovableKey,
                NSURLVolumeIsEjectableKey,
            ]
        }
        .map(|key| flag(&url, key));
        comes_off(internal, removable, ejectable)
    })
}

/// `None`: the system does not know.
fn flag(url: &NSURL, key: &NSURLResourceKey) -> Option<bool> {
    let mut value = None;
    // SAFETY: the values of the keys used here are numbers, which is checked.
    unsafe { url.getResourceValue_forKey_error(&mut value, key) }.ok()?;
    Some(value?.downcast::<NSNumber>().ok()?.boolValue())
}

/// Cards and sticks can be in a reader inside of the computer. Hard disks outside are neither removable nor ejectable.
fn comes_off(internal: Option<bool>, removable: Option<bool>, ejectable: Option<bool>) -> bool {
    removable == Some(true) || ejectable == Some(true) || internal == Some(false)
}

/// The volumes that the Finder shows as well.
pub fn drives() -> Vec<Drive> {
    let drive = |m: &libc::statfs| {
        let root = PathBuf::from(text(&m.f_mntonname));
        let file_system = text(&m.f_fstypename).to_string_lossy().into_owned();
        let size = |blocks: u64| blocks * u64::from(m.f_bsize);
        Drive {
            name: display_name(&root),
            root,
            kind: kind(&file_system, m.f_flags),
            file_system,
            total: size(m.f_blocks),
            free: size(m.f_bavail),
            ejectable: is_ejectable(m),
        }
    };
    let mut all: Vec<Drive> = mounts().iter().map(drive).collect();
    all.sort_by(|a, b| a.root.cmp(&b.root));
    all
}

fn kind(file_system: &str, flags: u32) -> DriveKind {
    /// Missing from `libc`.
    const MNT_REMOVABLE: u32 = 0x200;
    match file_system {
        "cd9660" | "udf" | "cddafs" => DriveKind::Optical,
        _ if flags & libc::MNT_LOCAL as u32 == 0 => DriveKind::Network,
        _ if flags & MNT_REMOVABLE != 0 => DriveKind::Removable,
        _ => DriveKind::Fixed,
    }
}

/// Another number whenever a volume comes or goes. Cheap.
pub fn drive_mask() -> u32 {
    let mut hasher = DefaultHasher::new();
    for m in mounts() {
        text(&m.f_mntonname).hash(&mut hasher);
    }
    hasher.finish() as u32
}

pub fn recent_files(_: usize) -> Vec<PathBuf> {
    Vec::new()
}

pub fn network_places() -> Vec<Place> {
    Vec::new()
}

pub fn server_shares(_: &Path) -> Result<Vec<Place>, String> {
    Err(NOT_YET.into())
}

pub fn recycle_bin() -> Result<Vec<Entry>, String> {
    Err("Only the Finder shows what is in the Recycle Bin.".into())
}

pub fn recycle_bin_info() -> (u64, u64) {
    (0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_startup_volume_is_there() {
        let all = drives();
        let main = all.iter().find(|d| d.root == Path::new("/")).unwrap();
        assert_eq!(main.kind, DriveKind::Fixed);
        assert!(!main.ejectable, "never the volume of the system");
        assert!(main.free > 0 && main.free < main.total);
        assert!(!main.name.is_empty() && main.name != "/", "{}", main.name);
        assert!(
            all.iter().all(|d| !d.root.starts_with("/System")),
            "{all:?}"
        );
        assert_eq!(drive_mask(), drive_mask());
    }

    #[test]
    fn what_can_be_taken_off() {
        let (yes, no) = (Some(true), Some(false));
        assert!(!comes_off(yes, no, no), "a built-in disk");
        assert!(!comes_off(None, None, None), "nobody knows");
        assert!(!comes_off(yes, None, None));
        assert!(comes_off(no, no, no), "a hard disk outside");
        assert!(comes_off(yes, yes, yes), "a card in the reader");
        assert!(comes_off(None, None, yes), "a disk image");
        // Whatever the Finder does not show of the system.
        let own = all_mounts();
        let own = own
            .iter()
            .filter(|m| text(&m.f_mntonname).as_bytes().starts_with(b"/System/"));
        for m in own {
            assert!(!is_ejectable(m), "{:?}", text(&m.f_mntonname));
        }
    }

    #[test]
    fn folders_of_the_user() {
        let all = known_folders();
        assert!(all.iter().all(|p| p.path.is_dir() && !p.name.is_empty()));
        assert!(all.iter().any(|p| p.path.ends_with("Documents")));
        assert!(cloud_folders().iter().all(|p| p.path.is_dir()));
    }

    #[test]
    fn folders_of_a_second_system() {
        let all = system_folders(Path::new("/Volumes/Old disk/some/folder"));
        for folder in [
            "/System",
            "/Volumes/Old disk/System",
            "/Volumes/Old disk/Library",
        ] {
            assert!(all.contains(&folder.into()), "{all:?}");
        }
        let all = system_folders(Path::new("/some/folder"));
        assert!(all.iter().all(|f| !f.starts_with("/Volumes")));
    }

    #[test]
    fn kinds() {
        let local = libc::MNT_LOCAL as u32;
        assert_eq!(kind("apfs", local), DriveKind::Fixed);
        assert_eq!(kind("exfat", local | 0x200), DriveKind::Removable);
        assert_eq!(kind("smbfs", 0), DriveKind::Network);
        assert_eq!(kind("cd9660", local), DriveKind::Optical);
    }
}
