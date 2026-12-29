//! Where updates come from and where this program is. Tests build their own; the program uses only `of_this_program`, whose
//! values are fixed when it is compiled.
use crate::http::WinHttp;
use crate::manifest::{PublicKey, Version};
use crate::win::{self, Drive};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Public keys whose signatures are accepted: the one in use and a spare one, as printed by `sign-update keygen`.
/// Without any key updates are switched off.
pub const KEYS: &[(&str, &str)] = &[
    ("2026a", "8Cut6MPUS4x6BqgRg+sgyJKrRP9h/MKMvRXolniYMg8="),
    ("2026b", "fafD7sEgw41ttouY6ZhTo1A8YqvEGQ7T0xcfRdDfAlg="),
];

#[cfg(not(feature = "rehearsal"))]
mod source {
    pub const URL: &str = "https://velinpoznakov.github.io/FasterFileExplorer/update.json";
    pub const DOWNLOADS: &str =
        "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/";
    /// Name of the folder in %LOCALAPPDATA% and of the objects that several windows share.
    pub const SCOPE: &str = "FasterFileExplorer";
}

/// A test key and a server on this PC, chosen when compiling.
#[cfg(feature = "rehearsal")]
mod source {
    pub const PORT: &str = env!("FFE_REHEARSAL_PORT");
    pub const KEY: (&str, &str) = ("rehearsal", env!("FFE_REHEARSAL_KEY"));
    pub const URL: &str = concat!(
        "http://127.0.0.1:",
        env!("FFE_REHEARSAL_PORT"),
        "/update.json"
    );
    pub const DOWNLOADS: &str = concat!("http://127.0.0.1:", env!("FFE_REHEARSAL_PORT"), "/");
    pub const SCOPE: &str = "FasterFileExplorer-Rehearsal";
}

pub use source::{DOWNLOADS, URL};

/// Why this program does not update itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inactive {
    /// No key was embedded when it was built.
    NotSetUp,
    /// Built for development.
    Development,
    /// Runs with administrator rights: files that any program of the user can change must not decide what runs with them.
    Elevated,
    /// On a network drive.
    Network,
    /// Reached through a symbolic link, or a leftover of an update that was started by hand.
    Place,
    /// Windows does not tell where the program or the user's folder is.
    Unknown,
}

/// Points at which a crash or power cut would hurt most. Tests stop the process there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Noted,
    Created,
    Copied,
    /// The running version has its second name, but nothing has been replaced yet.
    Linked,
    /// Only without hard links: for a moment there is no program under the usual name.
    MovedAway,
    Replaced,
    Started,
    Counted,
    Confirming,
    UndoNoted,
    Restored,
}

#[derive(Clone)]
pub struct Config {
    pub url: String,
    pub downloads: String,
    pub keys: Vec<PublicKey>,
    /// For our own files; only this user can write there.
    pub dir: PathBuf,
    pub exe: PathBuf,
    pub version: Version,
    /// Settings of the program, where updates may be switched off.
    pub settings: Option<PathBuf>,
    /// Beginning of the names of shared objects.
    pub scope: String,
    pub inactive: Option<Inactive>,
    /// How long a new version may take to show its window.
    pub trial: Duration,
    /// How long a new version has to run before it counts as good. Closing its window normally is enough, too.
    pub probation: Duration,
    /// After this long the program is replaced again when that was not possible because of a full disk or a locked file.
    pub pause: Duration,
    /// Between the start and the first look for a new version: usually, when the last one was days ago, and when the last run
    /// did not end properly, because then a repaired version may be the only help.
    pub first_check: Duration,
    pub first_check_overdue: Duration,
    pub first_check_after_crash: Duration,
    /// Use a second name of the program instead of moving it away. Off only in tests, to behave as on FAT.
    pub links: bool,
    pub reached: fn(Step),
}

impl Config {
    pub fn of_this_program() -> Self {
        let exe = Self::running_program();
        let folder = |name| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let dir = folder("LOCALAPPDATA").map(|d| d.join(source::SCOPE).join("update"));
        let settings =
            folder("APPDATA").map(|d| d.join("FasterFileExplorer").join("settings.json"));
        let keys: Vec<PublicKey> = Self::embedded()
            .iter()
            .filter_map(|(id, key)| PublicKey::new(id, key))
            .collect();
        let inactive = if win::is_elevated() {
            Some(Inactive::Elevated)
        } else if cfg!(debug_assertions) {
            Some(Inactive::Development)
        } else if keys.is_empty() {
            Some(Inactive::NotSetUp)
        } else if dir.is_none() || exe.file_name().is_none() || exe.to_str().is_none() {
            Some(Inactive::Unknown)
        } else {
            None
        };
        Self {
            url: URL.to_owned(),
            downloads: DOWNLOADS.to_owned(),
            keys,
            dir: dir.unwrap_or_default(),
            exe,
            version: env!("CARGO_PKG_VERSION")
                .parse()
                .unwrap_or(Version(0, 0, 0)),
            settings,
            scope: source::SCOPE.to_owned(),
            inactive,
            trial: Duration::from_secs(60),
            probation: Duration::from_secs(25),
            pause: Duration::from_secs(3600),
            first_check: Duration::from_secs(30),
            first_check_overdue: Duration::from_secs(3),
            first_check_after_crash: Duration::from_secs(2),
            links: true,
            reached: |_| (),
        }
    }

    /// Path under which the state is kept.
    pub fn running_program() -> PathBuf {
        std::env::current_exe()
            .map(|exe| win::long_path(&exe))
            .unwrap_or_default()
    }

    #[cfg(not(feature = "rehearsal"))]
    fn embedded() -> &'static [(&'static str, &'static str)] {
        KEYS
    }
    #[cfg(feature = "rehearsal")]
    fn embedded() -> &'static [(&'static str, &'static str)] {
        &[source::KEY]
    }

    pub fn client() -> WinHttp {
        #[cfg(feature = "rehearsal")]
        return WinHttp {
            local: source::PORT.parse().ok(),
        };
        #[cfg(not(feature = "rehearsal"))]
        WinHttp::default()
    }

    /// Nothing may be read or written in the user's folders.
    pub fn hands_off(&self) -> bool {
        matches!(self.inactive, Some(Inactive::Elevated | Inactive::Unknown))
            || self.dir.as_os_str().is_empty()
    }

    /// Whether the program can be replaced where it is. Looks at the disk.
    pub fn check_place(&self) -> Result<(), Inactive> {
        if let Some(why) = self.inactive {
            return Err(why);
        }
        if role_of(&self.exe) != Role::Program || win::is_link(&self.exe).unwrap_or(true) {
            return Err(Inactive::Place);
        }
        match win::drive_of(&self.exe) {
            Drive::Network => Err(Inactive::Network),
            Drive::Local | Drive::ReadOnly => Ok(()),
        }
    }

    /// The user has not switched updates off. Settings that cannot be read count as "off".
    pub fn wanted(&self) -> bool {
        let Some(file) = &self.settings else {
            return false;
        };
        match std::fs::read(file) {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(
                bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes),
            )
            .is_ok_and(|s| s.get("auto_update").is_none_or(|v| *v != false)),
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    }

    pub(crate) fn name(&self, what: &str) -> String {
        format!("{}-{what}", self.scope)
    }
}

const PREVIOUS: &str = ".previous.exe";
const NEW: &str = ".new.exe";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Program,
    /// The version before the last update, started by hand.
    Previous,
    /// The next version, not yet in its place, started by hand.
    New,
}

fn stem_and_role(exe: &Path) -> (String, Role) {
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    for (end, role) in [(PREVIOUS, Role::Previous), (NEW, Role::New)] {
        let at = name.len().saturating_sub(end.len());
        if at > 0 && name.get(at..).is_some_and(|e| e.eq_ignore_ascii_case(end)) {
            return (name[..at].to_owned(), role);
        }
    }
    let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
    (stem.into_owned(), Role::Program)
}

pub fn role_of(exe: &Path) -> Role {
    stem_and_role(exe).1
}

/// The names used while replacing the program `exe`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    pub exe: PathBuf,
    pub previous: PathBuf,
    pub new: PathBuf,
}

impl Names {
    /// Always derived from the program itself and never read from a file.
    pub fn of(exe: &Path) -> Self {
        let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
        Self {
            exe: exe.to_owned(),
            previous: exe.with_file_name(format!("{stem}{PREVIOUS}")),
            new: exe.with_file_name(format!("{stem}{NEW}")),
        }
    }

    /// The names of the program that `copy` ("x.previous.exe") belongs to.
    pub fn of_copy(copy: &Path) -> Self {
        let (stem, _) = stem_and_role(copy);
        Self::of(&copy.with_file_name(format!("{stem}.exe")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_keys_are_sound() {
        for (id, key) in KEYS {
            assert!(PublicKey::new(id, key).is_some(), "{id}");
        }
        assert!(
            KEYS.iter()
                .enumerate()
                .all(|(i, k)| KEYS[..i].iter().all(|o| o.0 != k.0 && o.1 != k.1))
        );
        assert_eq!(URL.get(..8), Some("https://"));
        assert!(DOWNLOADS.starts_with("https://") && DOWNLOADS.ends_with('/'));
    }

    #[test]
    fn this_program_is_inactive_while_testing() {
        let config = Config::of_this_program();
        assert!(config.inactive.is_some());
        assert_eq!(config.version.to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn names_next_to_the_program() {
        let n = Names::of(Path::new(r"C:\a b\FasterFileExplorer (1).EXE"));
        assert_eq!(
            n.previous,
            Path::new(r"C:\a b\FasterFileExplorer (1).previous.exe")
        );
        assert_eq!(n.new, Path::new(r"C:\a b\FasterFileExplorer (1).new.exe"));
        assert_eq!(role_of(&n.exe), Role::Program);
        assert_eq!(role_of(&n.previous), Role::Previous);
        assert_eq!(role_of(&n.new), Role::New);
        assert_eq!(role_of(Path::new(r"C:\.new.exe")), Role::Program);
        let back = Names::of_copy(&n.previous);
        assert_eq!(back.exe, Path::new(r"C:\a b\FasterFileExplorer (1).exe"));
        assert_eq!(back.previous, n.previous);
    }

    #[test]
    fn switched_off_in_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let config = Config {
            settings: Some(file.clone()),
            ..Config::of_this_program()
        };
        assert!(config.wanted());
        for (text, wanted) in [
            ("{}", true),
            (r#"{"auto_update":true}"#, true),
            (r#"{"auto_update":false}"#, false),
            (r#"{"auto_update":"#, false),
            ("", false),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(config.wanted(), wanted, "{text}");
        }
    }
}
