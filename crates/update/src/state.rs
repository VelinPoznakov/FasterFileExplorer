//! What has to be remembered between starts. The file can be changed by any program of the user, therefore nothing in it is
//! trusted: it can make us do less, but never run or delete something else than an update would anyway.
use crate::config::Config;
use crate::manifest::{self, Manifest, Version};
use crate::win::{self, Turn};
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_STATE: u64 = 256 * 1024;
const MAX_REFUSED: usize = 20;
const MAX_INSTALLS: usize = 16;
const PATIENCE: Duration = Duration::from_secs(3);

const DAY: u64 = 24 * 3600;
const OVERDUE: u64 = 2 * DAY;
/// Whoever starts a crashing program again and again does not ask GitHub every time.
const AFTER_CRASH: u64 = 10 * 60;
const AFTER_FAILURE: u64 = 6 * 3600;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// When we last looked for a new version, in seconds since 1970, and whether that failed.
    pub tried: u64,
    pub failed: bool,
    /// It was not brought to an end, because the window was closed or the program crashed. That is not a failure.
    pub interrupted: bool,
    /// When it last succeeded.
    pub checked: u64,
    /// Versions that did not work on this PC.
    pub refused: Vec<Version>,
    /// This version did not show its window in time, once.
    pub slow: Option<Version>,
    /// The user has asked for this version, so it is installed even if automatic updates are off.
    pub asked: Option<Version>,
    /// The user has been told that this version has to be fetched by hand.
    pub told: Option<Version>,
    /// SHA-256 of the program of which a part has been downloaded.
    pub part: String,
    /// Programs that are or were being replaced.
    pub installs: Vec<Install>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    pub exe: PathBuf,
    #[serde(default)]
    pub change: Option<Change>,
    /// The files next to the program with our two names are ours and no longer needed.
    #[serde(default)]
    pub leftovers: bool,
    /// When replacing the program was not possible, in seconds since 1970, although nothing was wrong with the new version.
    #[serde(default)]
    pub paused: u64,
}

/// Written before the first file next to the program is touched and removed when the new version has shown its window. As long
/// as it exists, both extra names next to the program are ours.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub from: Version,
    pub to: Version,
    /// How often replacing the program was begun and cut off by a crash or power cut.
    pub attempts: u32,
    /// How often the new version was started without having proved itself.
    pub starts: u32,
    /// The new version is no good; the old one has to come back.
    pub undo: bool,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

impl State {
    /// Missing or damaged: a fresh one. An error means that it exists but cannot be read now.
    pub fn load(config: &Config) -> io::Result<Self> {
        Ok(read_small(&config.dir.join("state.json"), MAX_STATE)?
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default())
    }

    /// Change the state while no other process can.
    pub fn update<T>(config: &Config, change: impl FnOnce(&mut Self) -> T) -> io::Result<T> {
        std::fs::create_dir_all(&config.dir)?;
        let _turn = Turn::take(&config.name("state"), PATIENCE)?;
        let mut state = Self::load(config)?;
        let before = state.clone();
        let result = change(&mut state);
        state.trim();
        if state != before {
            win::write_whole(
                &config.dir.join("state.json"),
                &serde_json::to_vec_pretty(&state)?,
            )?;
        }
        Ok(result)
    }

    fn trim(&mut self) {
        self.installs
            .retain(|i| i.change.is_some() || i.leftovers || i.paused > 0);
        let excess = self.installs.len().saturating_sub(MAX_INSTALLS);
        self.installs.drain(..excess);
        let excess = self.refused.len().saturating_sub(MAX_REFUSED);
        self.refused.drain(..excess);
    }

    pub fn install(&self, exe: &Path) -> Option<&Install> {
        self.installs.iter().find(|i| same(&i.exe, exe))
    }

    pub fn change(&self, exe: &Path) -> Option<&Change> {
        self.install(exe)?.change.as_ref()
    }

    pub fn install_mut(&mut self, exe: &Path) -> &mut Install {
        let at = self.installs.iter().position(|i| same(&i.exe, exe));
        let at = at.unwrap_or_else(|| {
            self.installs.push(Install {
                exe: exe.to_owned(),
                change: None,
                leftovers: false,
                paused: 0,
            });
            self.installs.len() - 1
        });
        &mut self.installs[at]
    }

    pub fn refuse(&mut self, version: Version) {
        if !self.refused.contains(&version) {
            self.refused.push(version);
        }
    }

    /// Seconds until the next automatic check. Times in the future come from a wrong clock and do not count.
    pub fn due_in(&self, now: u64) -> u64 {
        if self.tried > now || self.interrupted {
            return 0;
        }
        let pause = if self.failed { AFTER_FAILURE } else { DAY };
        (self.tried + pause).saturating_sub(now)
    }

    /// The last success was days ago, for example because the program is always open for a few seconds only.
    pub fn is_overdue(&self, now: u64) -> bool {
        self.checked > now || now - self.checked > OVERDUE
    }

    /// After a crash the usual pauses do not count: there may be a repaired version.
    pub fn is_due_after_crash(&self, now: u64) -> bool {
        self.interrupted || self.tried > now || now - self.tried >= AFTER_CRASH
    }
}

/// `None` when there is no such file. Larger ones are an error.
fn read_small(path: &Path, max: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match win::patiently(|| std::fs::File::open(path)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(bytes))
}

/// Two signed envelopes are kept: the newest one ever seen and the one that belongs to the downloaded program.
#[derive(Clone, Copy, Debug)]
pub enum Kept {
    Newest,
    Staged,
}

impl Kept {
    pub fn file(self, config: &Config) -> PathBuf {
        config.dir.join(match self {
            Self::Newest => "envelope.json",
            Self::Staged => "staged.json",
        })
    }

    /// Checked again every time, so that changing the file achieves nothing.
    pub fn read(self, config: &Config) -> Option<Manifest> {
        let bytes = read_small(&self.file(config), manifest::MAX_ENVELOPE).ok()??;
        manifest::verify(&bytes, &config.keys, &config.downloads).ok()
    }

    pub fn write(self, config: &Config, envelope: &[u8]) -> io::Result<()> {
        win::write_whole(&self.file(config), envelope)
    }
}

/// Largest serial seen so far. Comes from a signed text and not from the state, so nobody can invent one that would block
/// all later updates.
pub fn highest_serial(config: &Config) -> u64 {
    Kept::Newest.read(config).map_or(0, |m| m.serial)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Signer, manifest};

    fn config(dir: &Path) -> Config {
        Config {
            dir: dir.join("update"),
            scope: format!("FFE-Test-{}", win::nonce().unwrap()),
            keys: vec![Signer::new("a", 1).public()],
            ..Config::of_this_program()
        }
    }

    #[test]
    fn round_trip_and_damage() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        let exe = Path::new(r"C:\Tools\X.exe");
        assert_eq!(State::load(&config).unwrap(), State::default());
        State::update(&config, |s| {
            s.refuse(Version(1, 2, 3));
            s.refuse(Version(1, 2, 3));
            s.install_mut(exe).leftovers = true;
            s.install_mut(Path::new(r"C:\Tools\Y.exe"));
        })
        .unwrap();
        let state = State::load(&config).unwrap();
        assert_eq!(state.refused, [Version(1, 2, 3)]);
        assert_eq!(state.installs.len(), 1);
        assert!(state.install(Path::new(r"c:\tools\x.EXE")).is_some());

        let file = config.dir.join("state.json");
        for junk in ["", "{", "[]", "\"x\"", r#"{"refused":["x"]}"#] {
            std::fs::write(&file, junk).unwrap();
            assert_eq!(State::load(&config).unwrap(), State::default(), "{junk}");
        }
        std::fs::write(&file, vec![b' '; MAX_STATE as usize + 10]).unwrap();
        assert_eq!(State::load(&config).unwrap(), State::default());
        // Fields of a later version do not matter.
        std::fs::write(&file, r#"{"tried":7,"new_field":[1]}"#).unwrap();
        assert_eq!(State::load(&config).unwrap().tried, 7);
    }

    #[test]
    fn stays_small() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        State::update(&config, |s| {
            for i in 0..100 {
                s.refuse(Version(i, 0, 0));
                s.install_mut(Path::new(&format!(r"C:\{i}.exe"))).leftovers = true;
            }
        })
        .unwrap();
        let state = State::load(&config).unwrap();
        assert_eq!(state.refused.last(), Some(&Version(99, 0, 0)));
        assert_eq!(
            (state.refused.len(), state.installs.len()),
            (MAX_REFUSED, MAX_INSTALLS)
        );
        assert!(state.install(Path::new(r"C:\99.exe")).is_some());
    }

    #[test]
    fn many_processes_can_write() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        std::thread::scope(|s| {
            for i in 0..4 {
                let config = &config;
                s.spawn(move || {
                    for k in 0..4 {
                        // On a slow disk the others may take longer than anybody waits. That must be reported; nothing may get lost.
                        while let Err(e) = State::update(config, |s| s.refuse(Version(i, k, 0))) {
                            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
                        }
                    }
                });
            }
        });
        assert_eq!(State::load(&config).unwrap().refused.len(), 16);
    }

    #[test]
    fn when_to_look_again() {
        let mut s = State::default();
        assert_eq!(s.due_in(5_000_000), 0);
        s.tried = 1000;
        assert_eq!(s.due_in(1001), DAY - 1);
        assert_eq!(s.due_in(1000 + DAY), 0);
        s.failed = true;
        assert_eq!(s.due_in(1000), AFTER_FAILURE);
        // The clock was wrong once, or is now.
        assert_eq!(s.due_in(10), 0);
        s.tried = u64::MAX;
        assert_eq!(s.due_in(10), 0);
        // Closing the window is not a failure.
        (s.tried, s.interrupted) = (1000, true);
        assert_eq!(s.due_in(1000), 0);
    }

    #[test]
    fn sooner_than_usual() {
        let mut s = State::default();
        assert!(s.is_overdue(5_000_000) && s.is_due_after_crash(5_000_000));
        (s.tried, s.checked) = (1000, 1000);
        assert!(!s.is_overdue(1000 + DAY) && !s.is_overdue(1000 + OVERDUE));
        assert!(s.is_overdue(1001 + OVERDUE) && s.is_overdue(999));
        assert!(!s.is_due_after_crash(1001) && s.is_due_after_crash(1000 + AFTER_CRASH));
        s.interrupted = true;
        assert!(s.is_due_after_crash(1001));
    }

    #[test]
    fn serial_only_from_signed_text() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(dir.path());
        std::fs::create_dir_all(&config.dir).unwrap();
        assert_eq!(highest_serial(&config), 0);
        let good = Signer::new("a", 1).seal(&manifest(7, "0.3.0", b"x"));
        Kept::Newest.write(&config, &good).unwrap();
        assert_eq!(highest_serial(&config), 7);
        let forged = Signer::new("a", 2).seal(&manifest(u64::MAX, "0.3.0", b"x"));
        Kept::Newest.write(&config, &forged).unwrap();
        assert_eq!(highest_serial(&config), 0);
    }
}
