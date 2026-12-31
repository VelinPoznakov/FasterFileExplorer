pub use crate::types::{Drive, DriveKind, Place};
use crate::util::{
    Apartment, CoStr, from_buf, item_name, item_path, message, plain, reg_string, reg_subkeys,
    shell_item, spawn_sta, verbatim,
};
use crossbeam_channel::{after, never, select, unbounded};
use fx_core::format::now_filetime;
use fx_core::{Entry, RecycleInfo};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree, NO_ERROR, WIN32_ERROR};
use windows::Win32::NetworkManagement::NetManagement::{MAX_PREFERRED_LENGTH, NetApiBufferFree};
use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::Storage::EnhancedStorage::PKEY_Home_IsPinned;
use windows::Win32::Storage::FileSystem::{
    FILE_FLAGS_AND_ATTRIBUTES, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
    GetVolumeInformationW, NetShareEnum, SHARE_INFO_1, STYPE_DISKTREE, STYPE_MASK, STYPE_SPECIAL,
};
use windows::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOOPENFILEERRORBOX, SetThreadErrorMode,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_NO_ROOT_DIR, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_LocalAppData, FOLDERID_LocalAppDataLow, FOLDERID_Music, FOLDERID_NetworkFolder,
    FOLDERID_Pictures, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
    FOLDERID_Recent, FOLDERID_RoamingAppData, FOLDERID_Videos, FOLDERID_Windows, IEnumShellItems,
    IShellItem, IShellItem2, KF_FLAG_DEFAULT, SHFILEINFOW, SHGFI_DISPLAYNAME, SHGetFileInfoW,
    SHGetKnownFolderItem, SHGetKnownFolderPath, SHQUERYRBINFO, SHQueryRecycleBinW,
};
use windows::core::{Error, GUID, HSTRING, Interface, PCWSTR, PWSTR};

fn known_path(id: &GUID) -> Option<PathBuf> {
    let _com = Apartment::enter();
    // SAFETY: plain call; CoStr frees the returned string.
    unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) }
        .ok()
        .map(|p| PathBuf::from(CoStr(p).os()))
}

fn leaf_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Desktop, Downloads, Documents, Pictures, Music, Videos: real (possibly redirected) paths that exist.
pub fn known_folders() -> Vec<Place> {
    let _com = Apartment::enter();
    [
        FOLDERID_Desktop,
        FOLDERID_Downloads,
        FOLDERID_Documents,
        FOLDERID_Pictures,
        FOLDERID_Music,
        FOLDERID_Videos,
    ]
    .iter()
    .filter_map(|id| {
        let path = known_path(id).filter(|p| p.is_dir())?;
        // SAFETY: plain COM call.
        let item = unsafe { SHGetKnownFolderItem::<IShellItem>(id, KF_FLAG_DEFAULT, None) }.ok();
        let name = item
            .as_ref()
            .and_then(item_name)
            .unwrap_or_else(|| leaf_name(&path));
        Some(Place { name, path })
    })
    .collect()
}

/// Folders of Windows and of programs, which need every file in them, and those in which programs keep their data. Also
/// folders with the names of the former on the drive of `folder`: a second Windows, or programs installed there. Some may
/// not exist.
pub fn system_folders(folder: &Path) -> Vec<PathBuf> {
    let _com = Apartment::enter();
    let mut all: Vec<PathBuf> = [
        FOLDERID_Windows,
        FOLDERID_ProgramFiles,
        FOLDERID_ProgramFilesX86,
        FOLDERID_ProgramData,
    ]
    .iter()
    .filter_map(known_path)
    .collect();
    if let Some(drive) = folder.ancestors().last() {
        let names = all.iter().filter_map(|p| p.file_name());
        let there: Vec<PathBuf> = names.map(|name| drive.join(name)).collect();
        all.extend(there);
        all.extend(["WindowsApps", "Windows.old"].map(|name| drive.join(name)));
    }
    let data = [
        FOLDERID_LocalAppData,
        FOLDERID_RoamingAppData,
        FOLDERID_LocalAppDataLow,
    ];
    all.extend(data.iter().filter_map(known_path));
    all
}

/// The path without links and short names, or the same one if it cannot be found out. WORKER.
pub fn real_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .map_or_else(|_| path.into(), |real| crate::util::plain(&real))
}

/// Case-insensitive key for removing duplicates.
fn path_key(path: &Path) -> String {
    path.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

/// OneDrive and other registered cloud roots.
pub fn cloud_folders() -> Vec<Place> {
    let _com = Apartment::enter();
    let mut found: Vec<(Option<String>, PathBuf)> = Vec::new();
    let text = |s: OsString| s.to_string_lossy().into_owned();

    // Navigation-pane registrations (the documented way for sync clients to appear in Explorer).
    let name_space = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
    for clsid in reg_subkeys(HKEY_CURRENT_USER, name_space) {
        let class = format!(r"Software\Classes\CLSID\{clsid}");
        let bag = format!(r"{class}\Instance\InitPropertyBag");
        let target = reg_string(HKEY_CURRENT_USER, &bag, "TargetFolderPath")
            .map(PathBuf::from)
            .or_else(|| {
                let id = text(reg_string(HKEY_CURRENT_USER, &bag, "TargetKnownFolder")?);
                known_path(&GUID::try_from(id.trim_matches(['{', '}'])).ok()?)
            });
        if let Some(path) = target {
            found.push((reg_string(HKEY_CURRENT_USER, &class, "").map(text), path));
        }
    }
    let accounts = r"Software\Microsoft\OneDrive\Accounts";
    for account in reg_subkeys(HKEY_CURRENT_USER, accounts) {
        if let Some(path) = reg_string(
            HKEY_CURRENT_USER,
            &format!(r"{accounts}\{account}"),
            "UserFolder",
        ) {
            found.push((None, path.into()));
        }
    }
    // Providers built on the Cloud Files API.
    if let Some(sid) = user_sid() {
        let manager = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
        for id in reg_subkeys(HKEY_LOCAL_MACHINE, manager) {
            if let Some(path) = reg_string(
                HKEY_LOCAL_MACHINE,
                &format!(r"{manager}\{id}\UserSyncRoots"),
                &sid,
            ) {
                found.push((None, path.into()));
            }
        }
    }

    let mut seen = HashSet::new();
    found
        .into_iter()
        .filter(|(_, path)| path.is_absolute() && seen.insert(path_key(path)) && path.is_dir())
        .map(|(name, path)| Place {
            name: name.unwrap_or_else(|| leaf_name(&path)),
            path,
        })
        .collect()
}

/// Calls `f` for each child of a shell folder until it returns false.
fn for_each_child(
    folder: &IShellItem,
    mut f: impl FnMut(IShellItem) -> bool,
) -> windows::core::Result<()> {
    // SAFETY: plain COM calls; `Next` gets a one-element slice and leaves None at the end.
    unsafe {
        let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut next = [None];
            let _ = items.Next(&mut next, None);
            let Some(item) = next[0].take() else {
                return Ok(());
            };
            if !f(item) {
                return Ok(());
            }
        }
    }
}

/// Folders pinned to Explorer's Quick access (used once to seed our own pins).
pub fn explorer_pins() -> Vec<Place> {
    let _com = Apartment::enter();
    let mut out = Vec::new();
    if let Ok(folder) = shell_item("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}") {
        let _ = for_each_child(&folder, |item| {
            // SAFETY: plain COM call. Items without the property are frequent folders or recent files, not pins.
            let pinned = item
                .cast::<IShellItem2>()
                .and_then(|i| unsafe { i.GetBool(&PKEY_Home_IsPinned) })
                .is_ok_and(|b| b.as_bool());
            if pinned && let Some(path) = item_path(&item).filter(|p| p.is_absolute()) {
                let name = item_name(&item).unwrap_or_else(|| leaf_name(&path));
                out.push(Place { name, path });
            }
            true
        });
    }
    out.retain(|p| exists(&p.path, true));
    out
}

fn drive_kind(root: &HSTRING) -> Option<DriveKind> {
    // SAFETY: valid string. This only asks the mount manager and never touches the medium or network.
    match unsafe { GetDriveTypeW(root) } {
        DRIVE_FIXED => Some(DriveKind::Fixed),
        DRIVE_REMOVABLE => Some(DriveKind::Removable),
        DRIVE_REMOTE => Some(DriveKind::Network),
        DRIVE_CDROM => Some(DriveKind::Optical),
        DRIVE_RAMDISK => Some(DriveKind::RamDisk),
        DRIVE_NO_ROOT_DIR => None,
        _ => Some(DriveKind::Unknown),
    }
}

/// Suppresses "there is no disk in the drive" boxes on this (worker) thread.
fn no_error_boxes() {
    // SAFETY: only affects the calling thread.
    let _ = unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS | SEM_NOOPENFILEERRORBOX, None) };
}

/// Name without touching the drive.
fn offline_name(letter: char, kind: DriveKind) -> String {
    if kind == DriveKind::Network {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: the buffer length in characters is passed.
        let r = unsafe {
            let local = HSTRING::from(format!("{letter}:"));
            WNetGetConnectionW(&local, Some(PWSTR(buf.as_mut_ptr())), &mut len)
        };
        let remote = from_buf(&buf).to_string_lossy().into_owned();
        if r == NO_ERROR
            && let Some((server, share)) = remote.trim_start_matches('\\').split_once('\\')
        {
            return format!(r"{share} (\\{server}) ({letter}:)");
        }
    }
    format!("{letter}:")
}

/// The slow part: talks to the medium or server.
fn query_drive(mut drive: Drive) -> Drive {
    no_error_boxes();
    let _com = Apartment::enter();
    let root = HSTRING::from(drive.root.as_path());
    let mut fs = [0u16; 64];
    let mut info = SHFILEINFOW::default();
    // SAFETY: all buffers are live locals passed with their sizes.
    unsafe {
        if GetVolumeInformationW(&root, None, None, None, None, Some(&mut fs)).is_ok() {
            drive.file_system = from_buf(&fs).to_string_lossy().into_owned();
            let _ = GetDiskFreeSpaceExW(&root, Some(&mut drive.free), Some(&mut drive.total), None);
        }
        let size = size_of::<SHFILEINFOW>() as u32;
        let none = FILE_FLAGS_AND_ATTRIBUTES(0);
        if SHGetFileInfoW(&root, none, Some(&mut info), size, SHGFI_DISPLAYNAME) != 0 {
            let name = from_buf(&info.szDisplayName).to_string_lossy().into_owned();
            if !name.is_empty() {
                drive.name = name;
            }
        }
    }
    drive
}

/// May block on dead network drives: call from a worker. Returns after 3 s at the latest; drives that have not answered
/// by then are listed with their name and no sizes.
pub fn drives() -> Vec<Drive> {
    /// Letters with a probe still running, so that polling never piles up threads on a dead drive.
    static BUSY: Mutex<u32> = Mutex::new(0);

    let mask = drive_mask();
    let mut out: Vec<Drive> = Vec::new();
    let (tx, rx) = unbounded();
    let mut waiting = 0;
    for bit in (0..26).filter(|b| mask & (1 << b) != 0) {
        let letter = char::from(b'A' + bit as u8);
        let root = format!("{letter}:\\");
        let Some(kind) = drive_kind(&HSTRING::from(&root)) else {
            continue;
        };
        let name = offline_name(letter, kind);
        let drive = Drive {
            root: root.into(),
            name,
            kind,
            file_system: String::new(),
            total: 0,
            free: 0,
            ejectable: matches!(kind, DriveKind::Removable | DriveKind::Optical),
        };
        out.push(drive.clone());
        let flag = 1u32 << bit;
        {
            let mut busy = BUSY.lock();
            if *busy & flag != 0 {
                continue;
            }
            *busy |= flag;
        }
        let tx = tx.clone();
        let started = std::thread::Builder::new()
            .name("fx-drive".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| query_drive(drive));
                *BUSY.lock() &= !flag;
                let _ = tx.send(result.ok());
            });
        match started {
            Ok(_) => waiting += 1,
            Err(_) => *BUSY.lock() &= !flag,
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    for _ in 0..waiting {
        let Ok(answer) = rx.recv_deadline(deadline) else {
            break;
        };
        if let Some(d) = answer
            && let Some(slot) = out.iter_mut().find(|o| o.root == d.root)
        {
            *slot = d;
        }
    }
    out
}

/// Cheap drive letters bitmask to detect plugged/unplugged drives.
pub fn drive_mask() -> u32 {
    // SAFETY: no arguments, no side effects.
    unsafe { GetLogicalDrives() }
}

/// "server" part of the path's root when reaching it may need the network.
fn remote_root(path: &Path) -> Option<OsString> {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    match prefix.kind() {
        Prefix::UNC(server, _) | Prefix::VerbatimUNC(server, _) => {
            Some(server.to_ascii_lowercase())
        }
        Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
            let root = format!("{}:\\", char::from(d));
            (drive_kind(&HSTRING::from(&root)) == Some(DriveKind::Network)).then(|| root.into())
        }
        _ => None,
    }
}

/// Existence check that gives an unreachable server at most a second, once, and is not repeated while it hangs.
fn exists(path: &Path, dir: bool) -> bool {
    static STUCK: LazyLock<Mutex<HashSet<OsString>>> = LazyLock::new(Mutex::default);
    let check = move |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_dir() == dir);
    let Some(root) = remote_root(path) else {
        no_error_boxes();
        return check(path);
    };
    if !STUCK.lock().insert(root.clone()) {
        return false;
    }
    let (tx, rx) = crossbeam_channel::bounded(1);
    let owned = path.to_owned();
    let started = std::thread::Builder::new().name("fx-exists".into()).spawn({
        let root = root.clone();
        move || {
            no_error_boxes();
            let found = check(&owned);
            STUCK.lock().remove(&root);
            let _ = tx.send(found);
        }
    });
    if started.is_err() {
        STUCK.lock().remove(&root);
        return false;
    }
    rx.recv_timeout(Duration::from_secs(1)).unwrap_or(false)
}

/// Recent files (from the user's Recent folder, resolved, existing, newest first).
pub fn recent_files(max: usize) -> Vec<PathBuf> {
    let _com = Apartment::enter();
    let Some(dir) = known_path(&FOLDERID_Recent) else {
        return Vec::new();
    };
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut links: Vec<_> = read
        .filter_map(Result::ok)
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
        })
        .filter_map(|e| Some((e.metadata().ok()?.last_write_time(), e.path())))
        .collect();
    links.sort_unstable_by(|a, b| b.cmp(a));

    let mut seen = HashSet::new();
    links
        .into_iter()
        .filter_map(|(_, link)| crate::launch::shortcut_target(&link))
        .filter(|target| seen.insert(path_key(target)) && exists(target, false))
        .take(max)
        .collect()
}

/// Computers / shares visible on the network; may take seconds.
pub fn network_places() -> Vec<Place> {
    let (tx, rx) = unbounded();
    // Own thread: discovery can hang far longer than anybody wants to wait.
    let started = spawn_sta("fx-network", move || {
        // SAFETY: plain COM call.
        let folder = unsafe {
            SHGetKnownFolderItem::<IShellItem>(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None)
        };
        let Ok(folder) = folder else { return };
        let _ = for_each_child(&folder, |item| match item_path(&item) {
            // Media devices and routers have no UNC path and cannot be browsed.
            Some(path) if path.as_os_str().as_encoded_bytes().starts_with(br"\\") => {
                let name = item_name(&item).unwrap_or_else(|| leaf_name(&path));
                tx.send(Place { name, path }).is_ok()
            }
            _ => true,
        });
    });
    let mut out = Vec::new();
    let limit = if started {
        after(Duration::from_secs(10))
    } else {
        never()
    };
    loop {
        select! {
            recv(rx) -> place => match place {
                Ok(p) => out.push(p),
                Err(_) => break,
            },
            recv(limit) -> _ => break,
        }
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out.dedup_by_key(|p| path_key(&p.path));
    out
}

/// Shares of `\\server`.
pub fn server_shares(server: &Path) -> Result<Vec<Place>, String> {
    let base = server.to_string_lossy().trim_end_matches('\\').to_owned();
    let name = HSTRING::from(base.as_str());
    let mut buf: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total) = (0u32, 0u32);
    // SAFETY: out-pointers are live locals. The buffer is owned by us and freed below also after ERROR_MORE_DATA.
    let status = unsafe {
        NetShareEnum(
            &name,
            1,
            &mut buf,
            MAX_PREFERRED_LENGTH,
            &mut read,
            &mut total,
            None,
        )
    };
    let mut out = Vec::new();
    if !buf.is_null() {
        // SAFETY: on success the buffer holds `read` SHARE_INFO_1 records with valid strings.
        unsafe {
            if status == 0 {
                for share in std::slice::from_raw_parts(buf.cast::<SHARE_INFO_1>(), read as usize) {
                    let special = share.shi1_type.0 & STYPE_SPECIAL.0 != 0;
                    let is_disk = share.shi1_type.0 & STYPE_MASK.0 == STYPE_DISKTREE.0;
                    let name = OsString::from_wide(share.shi1_netname.as_wide())
                        .to_string_lossy()
                        .into_owned();
                    if is_disk && !special && !name.ends_with('$') {
                        out.push(Place {
                            path: PathBuf::from(format!(r"{base}\{name}")),
                            name,
                        });
                    }
                }
            }
            NetApiBufferFree(Some(buf.cast_const().cast()));
        }
    }
    if status != 0 {
        return Err(message(&Error::from_hresult(
            WIN32_ERROR(status).to_hresult(),
        )));
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    Ok(out)
}

/// SID of the current user in text form.
pub(crate) fn user_sid() -> Option<String> {
    let mut token = HANDLE::default();
    // SAFETY: the token is closed on every path; the buffer is 8-byte aligned and its size in bytes is passed;
    // the SID pointer refers into it and the returned string is freed with LocalFree.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut buf = [0u64; 32];
        let mut len = 0;
        let size = size_of_val(&buf) as u32;
        let got = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            size,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.ok()?;
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let sid = text.to_string().ok();
        LocalFree(Some(HLOCAL(text.0.cast())));
        sid
    }
}

/// Contents of an `$I...` file.
#[derive(Debug, PartialEq, Eq)]
struct DeletedInfo {
    size: u64,
    deleted: u64,
    original: PathBuf,
}

fn parse_deleted_info(data: &[u8]) -> Option<DeletedInfo> {
    let word = |at: usize| Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?));
    let version = word(0)?;
    let name = match version {
        // Windows Vista - 8.1: fixed MAX_PATH buffer.
        1 => data.get(24..)?,
        // Windows 10+: length in characters including the NUL, then the text.
        2 => {
            let len = u32::from_le_bytes(data.get(24..28)?.try_into().ok()?) as usize;
            let rest = data.get(28..)?;
            &rest[..rest.len().min(len.saturating_mul(2))]
        }
        _ => return None,
    };
    let units: Vec<u16> = name
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    // Overlong paths are stored with the `\\?\` prefix.
    let original = plain(Path::new(&from_buf(&units)));
    (original.is_absolute()).then_some(DeletedInfo {
        size: word(8)?,
        deleted: word(16)?,
        original,
    })
}

/// `$I` companion of a physical `$R` path.
pub(crate) fn info_file(physical: &Path) -> Option<PathBuf> {
    let name = physical.file_name()?.to_str()?;
    let rest = name
        .strip_prefix("$R")
        .or_else(|| name.strip_prefix("$r"))?;
    Some(physical.with_file_name(format!("$I{rest}")))
}

fn read_bin(dir: &Path, out: &mut Vec<Entry>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for item in read.filter_map(Result::ok) {
        let physical = item.path();
        let Some(info) = info_file(&physical) else {
            continue;
        };
        // Items without a readable companion are leftovers that Explorer does not show either.
        let Some(info) = std::fs::read(info)
            .ok()
            .and_then(|d| parse_deleted_info(&d))
        else {
            continue;
        };
        let (Ok(meta), Some(name)) = (item.metadata(), info.original.file_name()) else {
            continue;
        };
        let mut entry = Entry::new(
            name,
            meta.file_attributes(),
            info.size,
            meta.last_write_time(),
            meta.creation_time(),
        );
        entry.recycle = Some(Box::new(RecycleInfo {
            physical,
            original_dir: info.original.parent().unwrap_or(Path::new("")).to_owned(),
            deleted: info.deleted.min(now_filetime()),
        }));
        out.push(entry);
    }
}

/// Contents of the Recycle Bin of all drives; entries have `recycle` set and `name` = original name.
pub fn recycle_bin() -> Result<Vec<Entry>, String> {
    no_error_boxes();
    let sid = user_sid().ok_or("The current user could not be determined.")?;
    let mask = drive_mask();
    let mut out = Vec::new();
    for bit in (0..26u8).filter(|b| mask & (1 << b) != 0) {
        let root = format!("{}:\\", char::from(b'A' + bit));
        if matches!(
            drive_kind(&HSTRING::from(&root)),
            Some(DriveKind::Fixed | DriveKind::Removable)
        ) {
            read_bin(&Path::new(&root).join("$Recycle.Bin").join(&sid), &mut out);
        }
    }
    Ok(out)
}

/// (item count, total bytes)
pub fn recycle_bin_info() -> (u64, u64) {
    let _com = Apartment::enter();
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure size is set; a null root asks for all drives.
    match unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) } {
        Ok(()) => (info.i64NumItems.max(0) as u64, info.i64Size.max(0) as u64),
        Err(_) => (0, 0),
    }
}

/// Attributes of the item itself (links are not followed); `None` when it does not exist.
pub(crate) fn attributes(path: &Path) -> Option<u32> {
    // SAFETY: valid NUL-terminated path.
    let attrs = unsafe { windows::Win32::Storage::FileSystem::GetFileAttributesW(&verbatim(path)) };
    (attrs != u32::MAX).then_some(attrs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "uses the Windows shell"]
    fn folders() {
        let known = known_folders();
        assert!(!known.is_empty() && known.iter().all(|p| p.path.is_dir() && !p.name.is_empty()));
        assert!(
            cloud_folders()
                .iter()
                .all(|p| p.path.is_dir() && !p.name.is_empty())
        );
        assert!(
            explorer_pins()
                .iter()
                .all(|p| p.path.is_absolute() && !p.name.is_empty())
        );
    }

    #[test]
    fn drive_list() {
        let start = Instant::now();
        let drives = drives();
        assert!(start.elapsed() < Duration::from_secs(4));
        let system = drives.iter().find(|d| d.root == Path::new("C:\\")).unwrap();
        assert!(system.total > system.free && system.free > 0 && !system.file_system.is_empty());
        assert!(system.name.contains("C:") && system.kind == DriveKind::Fixed);
        assert!(drives.iter().all(|d| !d.name.is_empty()));
        assert_ne!(drive_mask() & 4, 0);
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn recent() {
        let files = recent_files(5);
        assert!(files.len() <= 5 && files.iter().all(|f| f.is_file()));
    }

    #[test]
    fn unreachable_server_is_bounded() {
        // TEST-NET address: never answers.
        let start = Instant::now();
        assert!(!exists(Path::new(r"\\192.0.2.1\share\file.txt"), false));
        assert!(!exists(Path::new(r"\\192.0.2.1\share\other.txt"), false));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    fn info_bytes(version: u64, path: &str) -> Vec<u8> {
        let mut units: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut data = [version, 1234, 5678]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<u8>>();
        if version == 1 {
            units.resize(260, 0);
        } else {
            data.extend((units.len() as u32).to_le_bytes());
        }
        data.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        data
    }

    #[test]
    fn folders_of_the_system() {
        let all = system_folders(Path::new(r"X:\some\folder"));
        assert!(all.contains(&crate::util::windows_dir()), "{all:?}");
        assert!(all.contains(&PathBuf::from(r"X:\Program Files")), "{all:?}");
        assert!(all.contains(&PathBuf::from(r"X:\Windows.old")), "{all:?}");
        let data = std::env::var_os("APPDATA").unwrap();
        assert!(all.contains(&PathBuf::from(data)), "{all:?}");
    }

    #[test]
    fn deleted_info_formats() {
        let expected = DeletedInfo {
            size: 1234,
            deleted: 5678,
            original: r"C:\Ünï\файл.txt".into(),
        };
        for version in [1, 2] {
            let data = info_bytes(version, r"C:\Ünï\файл.txt");
            assert_eq!(parse_deleted_info(&data).as_ref(), Some(&expected));
            for cut in 0..28 {
                assert_eq!(parse_deleted_info(&data[..cut]), None);
            }
        }
        assert_eq!(parse_deleted_info(&info_bytes(3, r"C:\a")), None);
        assert_eq!(parse_deleted_info(&info_bytes(2, "")), None);
        assert_eq!(
            info_file(Path::new(r"C:\x\$RAB12.txt")).unwrap(),
            Path::new(r"C:\x\$IAB12.txt")
        );
        assert_eq!(info_file(Path::new(r"C:\x\other")), None);
    }

    #[test]
    #[ignore = "reads the user's Recycle Bin"]
    fn bin_listing() {
        let (count, _) = recycle_bin_info();
        let items = recycle_bin().unwrap();
        println!("shell counts {count}, listed {}", items.len());
        assert!(
            items
                .iter()
                .all(|e| e.recycle.is_some() && !e.name.is_empty())
        );
    }
}
