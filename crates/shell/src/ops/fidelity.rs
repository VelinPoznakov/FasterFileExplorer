//! Test helper: a folder with everything that makes copying difficult, and an exact description of a tree.
use crate::util::{Apartment, Items, disk_path, from_buf, verbatim, wide};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, SetFileSecurityW,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES, FindClose, FindFirstStreamW,
    FindNextStreamW, FindStreamInfoStandard, SetFileAttributesW, WIN32_FIND_STREAM_DATA,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FileOperation, IFileOperation,
};
use windows::core::{PCWSTR, PWSTR};

pub fn tool(program: &str, args: &[&str]) -> bool {
    // `cmd` takes `/sub` in an unquoted path for a switch.
    let plain = |a: &&str| {
        if a.contains(":\\") {
            a.replace('/', "\\")
        } else {
            (*a).to_owned()
        }
    };
    Command::new(program)
        .args(args.iter().map(plain))
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Rights of the older kind, without the "auto-inherited" flag, as the roots of many drives have them.
pub fn old_style_rights(folder: &Path) {
    let text = windows::core::w!("D:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;BU)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid strings; the descriptor is allocated with LocalAlloc and freed here.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(text, SDDL_REVISION_1, &mut sd, None)
            .unwrap();
        let set = SetFileSecurityW(&verbatim(folder), DACL_SECURITY_INFORMATION, sd);
        LocalFree(Some(HLOCAL(sd.0)));
        set.ok().unwrap();
    }
}

pub fn set_times(path: &Path, seconds_ago: u64) {
    let t = SystemTime::now() - Duration::from_secs(seconds_ago);
    let times = std::fs::FileTimes::new().set_modified(t).set_accessed(t);
    let times =
        std::os::windows::fs::FileTimesExt::set_created(times, t - Duration::from_secs(1000));
    let file = std::fs::OpenOptions::new()
        .access_mode(0x100)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(disk_path(path))
        .unwrap();
    file.set_times(times).unwrap();
}

pub fn set_attrs(path: &Path, attrs: u32) {
    // SAFETY: valid path.
    unsafe { SetFileAttributesW(&verbatim(path), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }.unwrap();
}

/// Fills `root` (existing, empty).
pub fn build(root: &Path) {
    let file = |rel: &str, text: &[u8]| {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    };
    let s = |p: &Path| p.to_str().unwrap().to_owned();
    file("empty.txt", b"");
    file("ünï/日本/файл 🎉.txt", b"unicode");
    std::fs::create_dir_all(root.join("empty folder/inner")).unwrap();
    file(
        "big.bin",
        &(0..3_000_000u32)
            .flat_map(|i| (i as u16).to_le_bytes())
            .collect::<Vec<_>>(),
    );
    std::fs::write(
        s(&file("zone.txt", b"downloaded")) + ":Zone.Identifier",
        "[ZoneTransfer]\r\nZoneId=3\r\n",
    )
    .unwrap();
    std::fs::write(
        s(&file("streams.bin", b"main")) + ":other",
        vec![7u8; 100_000],
    )
    .unwrap();
    let with_stream = file("folder stream/x", b"x");
    std::fs::write(s(with_stream.parent().unwrap()) + ":note", "on a folder").unwrap();

    let compact = file("compressed/c.txt", &[b'a'; 200_000]);
    tool("compact", &["/c", &s(compact.parent().unwrap())]);
    tool("compact", &["/c", &s(&compact)]);
    let sparse = file("sparse.bin", b"start");
    tool("fsutil", &["sparse", "setflag", &s(&sparse)]);
    tool("fsutil", &["file", "seteof", &s(&sparse), "5000000"]);
    let granted = file("acl/granted.txt", b"acl");
    tool("icacls", &[&s(&granted), "/grant", "*S-1-1-0:(R)"]);
    tool(
        "icacls",
        &[
            &s(granted.parent().unwrap()),
            "/grant",
            "*S-1-1-0:(OI)(CI)(RX)",
        ],
    );
    file("acl/child.txt", b"inherits");
    std::fs::hard_link(root.join("empty.txt"), root.join("hard link.txt")).unwrap();

    let target = file("links/target/t.txt", b"target");
    let links = root.join("links");
    tool(
        "cmd",
        &[
            "/c",
            "mklink",
            "/J",
            &s(&links.join("junction")),
            &s(target.parent().unwrap()),
        ],
    );
    tool(
        "cmd",
        &["/c", "mklink", "/J", &s(&links.join("cycle")), &s(&links)],
    );

    let ini = file(
        "custom/desktop.ini",
        b"[.ShellClassInfo]\r\nIconResource=C:\\Windows\\System32\\imageres.dll,20\r\n",
    );
    for (rel, seconds) in [
        ("empty.txt", 5000),
        ("big.bin", 90_000),
        ("custom/desktop.ini", 777),
        ("ünï", 40_000),
    ] {
        set_times(&root.join(rel), seconds);
    }
    set_times(&root.join("empty folder/inner"), 1_000_000);
    set_attrs(&ini, 0x26);
    set_attrs(&root.join("custom"), 0x11);
    set_attrs(&file("hidden.txt", b"h"), 0x22);
    set_attrs(&file("readonly.txt", b"r"), 0x21);
    set_attrs(&file("system.txt", b"s"), 0x24);
    set_attrs(&file("no archive.txt", b"n"), 0x80);
    set_attrs(&file("not indexed.txt", b"n"), 0x2020);
    set_attrs(&file("hidden folder/a", b"n"), 0x20);
    set_attrs(&root.join("hidden folder"), 0x12);
    set_attrs(&file("temporary.tmp", b"t"), 0x120);
}

pub fn sddl(path: &Path) -> String {
    let what = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut text = PWSTR::null();
    // SAFETY: both results are allocated with LocalAlloc and freed here.
    unsafe {
        let r = GetNamedSecurityInfoW(
            &verbatim(path),
            SE_FILE_OBJECT,
            what,
            None,
            None,
            None,
            None,
            &mut sd,
        );
        assert_eq!(r.0, 0);
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            what,
            &mut text,
            None,
        )
        .unwrap();
        let out = text.to_string().unwrap();
        LocalFree(Some(HLOCAL(text.0.cast())));
        LocalFree(Some(HLOCAL(sd.0)));
        out
    }
}

pub fn streams(path: &Path) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut data = WIN32_FIND_STREAM_DATA::default();
    let name = wide(verbatim(path).to_os_string());
    // SAFETY: the structure matches the information level; the handle is closed.
    unsafe {
        let found = FindFirstStreamW(
            PCWSTR(name.as_ptr()),
            FindStreamInfoStandard,
            (&raw mut data).cast(),
            None,
        );
        if let Ok(h) = found {
            loop {
                out.push((
                    from_buf(&data.cStreamName).to_string_lossy().into_owned(),
                    data.StreamSize,
                ));
                if FindNextStreamW(h, (&raw mut data).cast()).is_err() {
                    break;
                }
            }
            let _ = FindClose(h);
        }
    }
    out.sort();
    out
}

/// One line per item below `root`: attributes, times ("new" when after `started`), streams, ACL, link target, content.
pub fn describe(root: &Path, started: SystemTime) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, started: SystemTime, out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(disk_path(dir))
            .unwrap()
            .map(Result::unwrap)
        {
            let path = dir.join(entry.file_name());
            let meta = std::fs::symlink_metadata(disk_path(&path)).unwrap();
            let link = meta.file_attributes() & 0x400 != 0;
            let time = |t: SystemTime, ticks: u64| {
                if t >= started {
                    "new".to_owned()
                } else {
                    ticks.to_string()
                }
            };
            let mut line = format!(
                "attrs {:x} size {} modified {} created {} streams {:?} acl {}",
                meta.file_attributes(),
                if meta.is_file() { meta.len() } else { 0 },
                time(meta.modified().unwrap(), meta.last_write_time()),
                time(meta.created().unwrap(), meta.creation_time()),
                streams(&path),
                sddl(&path),
            );
            if link {
                let _ = write!(line, " -> {:?}", std::fs::read_link(&path));
            } else if meta.is_file() {
                let sum = |data: Vec<u8>| {
                    data.iter()
                        .fold(7u64, |h, b| h.wrapping_mul(31).wrapping_add(u64::from(*b)))
                };
                let _ = write!(
                    line,
                    " hash {:x}",
                    sum(std::fs::read(disk_path(&path)).unwrap())
                );
                for (name, _) in streams(&path).iter().filter(|(n, _)| n != "::$DATA") {
                    let stream = format!("{}{}", path.display(), name.trim_end_matches(":$DATA"));
                    let _ = write!(line, " {name} {:x}", sum(std::fs::read(stream).unwrap()));
                }
            }
            out.insert(path.strip_prefix(root).unwrap().display().to_string(), line);
            if meta.is_dir() && !link {
                walk(root, &path, started, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, started, &mut out);
    out
}

/// The same operation done by Windows' own engine, for comparison.
pub fn by_windows(sources: &[PathBuf], dest: &Path, moving: bool, flags: FILEOPERATION_FLAGS) {
    let _com = Apartment::ole();
    let (mut items, mut folders) = (Items::default(), Items::default());
    let dest = folders.get(dest).unwrap();
    // SAFETY: plain COM calls with live items.
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
        op.SetOperationFlags(flags | FOF_NO_UI | FOF_NO_CONNECTED_ELEMENTS)
            .unwrap();
        for source in sources {
            let item = items.get(source).unwrap();
            let queued = if moving {
                op.MoveItem(&item, &dest, None, None)
            } else {
                op.CopyItem(&item, &dest, None, None)
            };
            queued.unwrap();
        }
        op.PerformOperations().unwrap();
        assert!(!op.GetAnyOperationsAborted().unwrap().as_bool());
    }
}

/// Lines that differ between two descriptions.
pub fn differences(ours: &BTreeMap<String, String>, windows: &BTreeMap<String, String>) -> String {
    let names: std::collections::BTreeSet<_> = ours.keys().chain(windows.keys()).collect();
    let mut out = String::new();
    for name in names
        .into_iter()
        .filter(|n| ours.get(*n) != windows.get(*n))
    {
        let _ = write!(
            out,
            "{name}\n  ours    {:?}\n  windows {:?}\n",
            ours.get(name),
            windows.get(name)
        );
    }
    out
}
