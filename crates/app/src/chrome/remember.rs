//! What the sidebar needs for the first frame, remembered from the last run: special folders, drives and the state of the
//! Recycle Bin. Everything is verified and refreshed shortly after the start, so nothing here has to be right, and a damaged file
//! only means a slower start.
use super::places::Folders;
use fx_shell::places::{Drive, DriveKind, Place, drive_mask};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const VERSION: u64 = 1;
/// Much more than ever needed; protects against a wrong file.
const MAX_FILE: u64 = 4 << 20;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Remembered {
    pub known: Vec<Place>,
    pub cloud: Vec<Place>,
    pub drives: Vec<Drive>,
    pub bin: (u64, u64),
}

const KINDS: [(DriveKind, &str); 6] = [
    (DriveKind::Fixed, "fixed"),
    (DriveKind::Removable, "removable"),
    (DriveKind::Network, "network"),
    (DriveKind::Optical, "optical"),
    (DriveKind::RamDisk, "ram"),
    (DriveKind::Unknown, "unknown"),
];

/// The file lives next to the settings.
fn beside(settings_file: &Path, name: &str) -> PathBuf {
    settings_file.with_file_name(name)
}

fn read(path: &Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(path).ok()?.len();
    (size <= MAX_FILE).then(|| std::fs::read(path).ok())?
}

/// Replaces the file at once; a reader sees the old or the new one, never half of it.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
    let result = std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

impl Remembered {
    pub fn new(folders: &Folders, drives: &[Drive], bin: (u64, u64)) -> Self {
        Self {
            known: folders.known.clone(),
            cloud: folders.cloud.clone(),
            drives: drives.to_vec(),
            bin,
        }
    }

    /// Free space changes all the time and is not worth writing a file.
    pub fn differs_notably(&self, other: &Self) -> bool {
        let shape = |r: &Self| {
            let drives = r.drives.iter().map(|d| Drive {
                free: 0,
                ..d.clone()
            });
            (drives.collect::<Vec<_>>(), r.bin.0 > 0)
        };
        self.known != other.known || self.cloud != other.cloud || shape(self) != shape(other)
    }

    fn to_json(&self) -> Value {
        // JSON holds Unicode only; anything else is simply looked up again.
        let places = |list: &[Place]| -> Value {
            let item = |p: &Place| Some(json!([p.name, p.path.to_str()?]));
            list.iter().filter_map(item).collect()
        };
        let drive = |d: &Drive| {
            let kind = KINDS.iter().find(|(k, _)| *k == d.kind)?.1;
            Some(json!({
                "root": d.root.to_str()?, "name": d.name, "kind": kind,
                "fs": d.file_system, "total": d.total, "free": d.free,
            }))
        };
        json!({
            "version": VERSION,
            "known": places(&self.known),
            "cloud": places(&self.cloud),
            "drives": self.drives.iter().filter_map(drive).collect::<Value>(),
            "bin": [self.bin.0, self.bin.1],
        })
    }

    fn from_json(v: &Value) -> Option<Self> {
        if v.get("version")?.as_u64()? != VERSION {
            return None;
        }
        let places = |key: &str| -> Option<Vec<Place>> {
            let item = |p: &Value| {
                Some(Place {
                    name: p.get(0)?.as_str()?.to_owned(),
                    path: p.get(1)?.as_str()?.into(),
                })
            };
            Some(v.get(key)?.as_array()?.iter().filter_map(item).collect())
        };
        let drive = |d: &Value| {
            let text = |key: &str| d.get(key)?.as_str();
            let kind = text("kind")?;
            let kind = KINDS.iter().find(|(_, name)| *name == kind)?.0;
            Some(Drive {
                root: text("root")?.into(),
                name: text("name")?.to_owned(),
                kind,
                file_system: text("fs")?.to_owned(),
                total: d.get("total")?.as_u64()?,
                free: d.get("free")?.as_u64()?,
                ejectable: matches!(kind, DriveKind::Removable | DriveKind::Optical),
            })
        };
        let bin = |n: usize| v.get("bin")?.get(n)?.as_u64();
        Some(Self {
            known: places("known")?,
            cloud: places("cloud")?,
            drives: v
                .get("drives")?
                .as_array()?
                .iter()
                .filter_map(drive)
                .collect(),
            bin: (bin(0)?, bin(1)?),
        })
    }

    /// Forget what is gone. Asks only the mount manager and local disks, so it cannot block.
    fn drop_vanished(&mut self, mask: u32) {
        self.drives
            .retain(|d| letter_bit(&d.root).is_some_and(|b| mask & b != 0));
        let local: Vec<PathBuf> = self
            .drives
            .iter()
            .filter(|d| d.kind == DriveKind::Fixed)
            .map(|d| d.root.clone())
            .collect();
        let there = |p: &Place| {
            let on_local = local
                .iter()
                .any(|root| fx_core::location::is_same_or_inside(&p.path, root));
            match letter_bit(&p.path) {
                Some(bit) if mask & bit == 0 => false,
                _ => !on_local || p.path.is_dir(),
            }
        };
        self.known.retain(there);
        self.cloud.retain(there);
    }

    /// `None`: nothing usable, everything has to be looked up first.
    pub fn load(settings_file: &Path) -> Option<Self> {
        let bytes = read(&beside(settings_file, "places.json"))?;
        let mut all = Self::from_json(&serde_json::from_slice(&bytes).ok()?)?;
        all.drop_vanished(drive_mask());
        // Every PC has these; without them the file is worthless.
        (!all.known.is_empty() && !all.drives.is_empty()).then_some(all)
    }

    pub fn save(&self, settings_file: &Path) -> std::io::Result<()> {
        write(
            &beside(settings_file, "places.json"),
            self.to_json().to_string().as_bytes(),
        )
    }
}

/// Bit of a drive letter in `drive_mask`.
fn letter_bit(path: &Path) -> Option<u32> {
    let bytes = path.as_os_str().as_encoded_bytes();
    let letter = bytes.first()?.to_ascii_uppercase();
    (letter.is_ascii_uppercase() && bytes.get(1) == Some(&b':')).then(|| 1 << (letter - b'A'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(dir: &Path) -> Remembered {
        let root: PathBuf = dir.ancestors().last().unwrap().into();
        let drive = |root: PathBuf, kind, free| Drive {
            root,
            name: "Дял (X:)".into(),
            kind,
            file_system: "NTFS".into(),
            total: 1000,
            free,
            ejectable: false,
        };
        Remembered {
            known: vec![Place {
                name: "Музика".into(),
                path: dir.into(),
            }],
            cloud: vec![Place {
                name: "Cloud".into(),
                path: "\\\\server\\share".into(),
            }],
            drives: vec![drive(root, DriveKind::Fixed, 10)],
            bin: (3, 4096),
        }
    }

    #[cfg(windows)]
    #[test]
    fn round_trip_and_vanished_entries() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join("settings.json");
        assert_eq!(Remembered::load(&file), None);
        let mut r = sample(dir.path());
        r.save(&file).unwrap();
        assert_eq!(Remembered::load(&file), Some(r.clone()));

        r.known.push(Place {
            name: "Gone".into(),
            path: dir.path().join("gone"),
        });
        r.save(&file).unwrap();
        assert_eq!(Remembered::load(&file).unwrap().known.len(), 1);
        // No temporary files are left behind.
        assert_eq!(
            std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[cfg(windows)]
    #[test]
    fn unplugged_drives_are_dropped() {
        let mut r = sample(Path::new("C:\\"));
        let usb = Drive {
            root: "Q:\\".into(),
            kind: DriveKind::Removable,
            ejectable: true,
            ..r.drives[0].clone()
        };
        r.drives.push(usb);
        r.cloud.push(Place {
            name: "On Q".into(),
            path: "Q:\\cloud".into(),
        });
        r.drop_vanished(1 << 2);
        assert_eq!(r.drives.len(), 1);
        assert_eq!(r.cloud.len(), 1, "the share stays, the folder on Q: goes");
    }

    #[cfg(windows)]
    #[test]
    fn damaged_files_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let good = sample(dir.path()).to_json().to_string();
        let texts = [
            "",
            "{",
            "[]",
            "null",
            "{\"version\":1}",
            &good.replace("\"version\":1", "\"version\":2"),
            &good[..good.len() / 2],
            &good.replace("\"drives\":[", "\"drives\":[7,{},"),
        ];
        for (n, text) in texts.iter().enumerate() {
            std::fs::write(dir.path().join("places.json"), text).unwrap();
            // The last one has a usable drive among nonsense.
            assert_eq!(
                Remembered::load(&file).is_some(),
                n + 1 == texts.len(),
                "{text}"
            );
        }
    }

    #[test]
    fn only_notable_changes_are_written() {
        let a = sample(Path::new("C:\\x"));
        let mut b = a.clone();
        b.drives[0].free = 1;
        b.bin = (7, 1);
        assert!(!a.differs_notably(&b));
        b.bin = (0, 0);
        assert!(a.differs_notably(&b));
        b = a.clone();
        b.known.clear();
        assert!(a.differs_notably(&b));
    }
}
