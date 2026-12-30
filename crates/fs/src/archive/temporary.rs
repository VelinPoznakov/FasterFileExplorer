//! Files under a temporary name until they are complete. What a killed process leaves behind is recognised by its name and
//! removed by the next operation in the same folder.
use super::folder::Folder;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg_attr(windows, path = "temporary/windows.rs")]
#[cfg_attr(target_os = "macos", path = "temporary/macos.rs")]
mod system;

pub(super) use system::Temporary;
#[cfg(windows)]
pub(super) use system::Vanishing;

// Computer, process number, process start, running number. On Windows the names are those of the copy engine
// (`fx_shell::ops::held`), so that each cleans up after the other. The two must stay the same. This engine counts from far
// above, so that the names of one process never meet.
const PREFIX: &str = "~copy-";
const SUFFIX: &str = ".tmp";
const FIRST_NUMBER: u64 = 1 << 32;

fn name_of(computer: u32, process: u32, start: u64, number: u64) -> String {
    format!("{PREFIX}{computer:08x}-{process:x}-{start:016x}-{number:x}{SUFFIX}")
}

fn new_name() -> String {
    static NUMBER: AtomicU64 = AtomicU64::new(FIRST_NUMBER);
    name_of(
        *COMPUTER,
        std::process::id(),
        *STARTED,
        NUMBER.fetch_add(1, Ordering::Relaxed),
    )
}

/// When this process was started: together with its number that is unique on this computer. 0 = unknown.
static STARTED: LazyLock<u64> = LazyLock::new(|| system::this_process_started().unwrap_or(0));

/// Tells this computer from others that use the same shared folder: a hash (FNV-1a) of what it is known by.
static COMPUTER: LazyLock<u32> = LazyLock::new(|| {
    let name = system::computer().unwrap_or_default();
    name.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
});

/// Whether this name was given by a process of ours, on this computer, that no longer exists. In doubt no.
fn is_stale(name: &str) -> bool {
    let Some(numbers) = name
        .strip_prefix(PREFIX)
        .and_then(|n| n.strip_suffix(SUFFIX))
        .and_then(|n| {
            n.split('-')
                .map(|part| u64::from_str_radix(part, 16).ok())
                .collect::<Option<Vec<_>>>()
        })
    else {
        return false;
    };
    let [_, process, start, number] = numbers[..] else {
        return false;
    };
    let Ok(process) = u32::try_from(process) else {
        return false;
    };
    // Exactly as this computer would write it, and with everything needed to judge it.
    if start == 0
        || *STARTED == 0
        || system::computer().is_none()
        || name != name_of(*COMPUTER, process, start, number)
    {
        return false;
    }
    system::is_gone(process, start)
}

/// Remove the unfinished files that killed or crashed processes of ours have left in `folder`.
pub(super) fn clean_up(folder: &Folder) {
    for name in system::candidates(folder) {
        if name.to_str().is_some_and(is_stale) {
            system::remove(folder, &name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::fs;
    use std::io::{self, Write};
    use std::path::Path;

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn same_scheme_as_the_copy_engine() {
        assert_eq!(
            name_of(0xab, 0x1234, 0x1dc_0000_0000, 0x1_0000_0000),
            "~copy-000000ab-1234-000001dc00000000-100000000.tmp"
        );
    }

    #[test]
    fn only_files_of_dead_processes_are_removed() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let dead = 0xffff_fff0;
        let stale = [
            name_of(*COMPUTER, dead, *STARTED, 1),
            // The number of a living process, but another start.
            name_of(*COMPUTER, std::process::id(), *STARTED - 1, FIRST_NUMBER),
        ];
        let folder = name_of(*COMPUTER, dead, *STARTED, 2);
        let link = name_of(*COMPUTER, dead, *STARTED, 3);
        let mut kept = vec![
            new_name(),
            name_of(!*COMPUTER, dead, *STARTED, 1),
            name_of(*COMPUTER, dead, 0, 1),
            // Not written exactly like ours.
            name_of(*COMPUTER, dead, *STARTED, 4).replace("~copy", "~Copy"),
            name_of(*COMPUTER, dead, *STARTED, 0xab).replace("-ab.", "-AB."),
            name_of(*COMPUTER, dead, *STARTED, 5).replace("-5.", "-05."),
            name_of(*COMPUTER, dead, *STARTED, 6).replace(".tmp", " (2).tmp"),
            format!("x{}", stale[0]),
            format!("{}.txt", stale[0]),
            "~1a2b-0-1dc.zip.tmp".into(),
            "~copy-.tmp".into(),
            "~copy-1-2-3.tmp".into(),
            "~copy-+1-2-3-4.tmp".into(),
            "~copy-my notes.tmp".into(),
        ];
        for name in stale.iter().chain(&kept) {
            fs::write(d.join(name), name).unwrap();
        }
        fs::create_dir(d.join(&folder)).unwrap();
        fs::create_dir(d.join("target")).unwrap();
        fs::write(d.join("target/file"), "x").unwrap();
        crate::testing::junction(&d.join(&link), &d.join("target"));
        clean_up(&Folder::open(d).unwrap());
        kept.extend([folder, link, "target".into()]);
        kept.sort();
        assert_eq!(names(d), kept);
        assert!(d.join("target/file").exists());
        // Not every system finds out that early.
        if let Ok(missing) = Folder::open(&d.join("missing")) {
            clean_up(&missing);
        }
    }

    #[test]
    fn placing_never_replaces() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        fs::write(d.join("file"), "old").unwrap();
        fs::create_dir(d.join("folder")).unwrap();
        let folder = Folder::open(d).unwrap();
        let mut temporary = Temporary::create(&folder, 0o666).unwrap();
        temporary.file().write_all(b"new").unwrap();
        for taken in ["file", "FILE", "folder"] {
            let e = temporary.place(&folder, OsStr::new(taken)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{taken}");
        }
        temporary.place(&folder, OsStr::new("final")).unwrap();
        drop(temporary);
        assert_eq!(fs::read(d.join("file")).unwrap(), b"old");
        assert_eq!(fs::read(d.join("final")).unwrap(), b"new");
        assert_eq!(names(d), ["file", "final", "folder"]);

        let temporary = Temporary::create(&folder, 0o666).unwrap();
        assert!(temporary.path().exists());
        drop(temporary);
        assert_eq!(names(d), ["file", "final", "folder"]);
        let missing = Folder::open(&d.join("missing"));
        assert!(missing.and_then(|f| Temporary::create(&f, 0o666)).is_err());
    }
}
