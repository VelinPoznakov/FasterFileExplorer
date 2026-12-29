//! The entry "Open in Faster File Explorer" in the menu of Windows Explorer: for folders, for the empty space inside a
//! folder, and for drives. It consists of a few keys of the current user only and never becomes what a double click does.
use crate::util::{from_buf, message};
use fx_core::location::same_path;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_CREATE_KEY_DISPOSITION, REG_CREATED_NEW_KEY,
    REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
    RegDeleteKeyExW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW,
};
use windows::core::{Error, HSTRING, PCWSTR, Result};

/// Where the per-user file types are.
const CLASSES: &str = r"Software\Classes";
/// Folders, the empty space inside them, drives.
const PLACES: [&str; 3] = [
    r"Directory\shell",
    r"Directory\Background\shell",
    r"Drive\shell",
];
const OURS: &str = "FasterFileExplorer";
/// Value of our key: the keys above it that did not exist before, to be removed with it.
const MADE: &str = "CreatedKeys";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Off,
    /// Starts this program.
    On,
    /// Starts another copy of the program, or one that is gone.
    Other(PathBuf),
}

/// What the menu of Windows Explorer has now.
pub fn entry(exe: &Path) -> Entry {
    Place::real().entry(exe)
}

/// Add the entry, or correct it. `text` is what the menu shows.
pub fn add(exe: &Path, text: &str) -> std::result::Result<(), String> {
    if exe.as_os_str().as_encoded_bytes().contains(&b'%') {
        // Windows would take that for a placeholder.
        let why = "The path of the program contains a percent sign. Move the program to another folder first.";
        return Err(why.to_owned());
    }
    Place::real().add(exe, text).map_err(|e| message(&e))
}

/// Remove everything that `add` has made.
pub fn remove() -> std::result::Result<(), String> {
    Place::real().remove().map_err(|e| message(&e))
}

/// The program was moved: let an entry that leads nowhere start this copy. Another copy that still exists keeps it.
pub fn repair(exe: &Path) {
    let _ = Place::real().repair(exe);
}

/// Root of everything below; tests have one of their own.
struct Place(String);

impl Place {
    fn real() -> Self {
        Self(CLASSES.to_owned())
    }

    fn key(&self, place: &str) -> String {
        format!(r"{}\{place}\{OURS}", self.0)
    }

    fn entry(&self, exe: &Path) -> Entry {
        let command = |place| read(&format!(r"{}\command", self.key(place)), "");
        // One is enough: then there is something to switch off.
        match PLACES.into_iter().filter_map(command).find_map(program) {
            None => Entry::Off,
            Some(p) if same_path(&p, exe) => Entry::On,
            Some(p) => Entry::Other(p),
        }
    }

    fn add(&self, exe: &Path, text: &str) -> Result<()> {
        let program: Vec<u16> = exe.as_os_str().encode_wide().collect();
        let quoted = |rest: &str| -> Vec<u16> {
            let quote = [u16::from(b'"')];
            [&quote, &program[..], &quote, &plain(rest)].concat()
        };
        let result = PLACES.iter().try_for_each(|place| {
            let made = self.make_parents(place)?;
            let key = Key::create(&self.key(place))?.0;
            if !made.is_empty() {
                key.set(MADE, &plain(&made.join(";")))?;
            }
            key.set("", &plain(text))?;
            key.set("Icon", &quoted(",0"))?;
            // Otherwise Windows starts the program inside the folder, which then can't be deleted or renamed.
            key.set("NoWorkingDirectory", &[])?;
            // One window for one folder, instead of a dozen at once.
            key.set("MultiSelectModel", &plain("Single"))?;
            let command = Key::create(&format!(r"{}\command", self.key(place)))?.0;
            // `%V` of a drive is `C:\`: the backslash in front of the quote is dealt with where arguments are read.
            command.set("", &quoted(" \"%V\""))
        });
        if result.is_err() {
            // All or nothing.
            let _ = self.remove();
        }
        result
    }

    /// Create the keys that ours needs above it. Returns those that were not there, innermost first.
    fn make_parents(&self, place: &str) -> Result<Vec<String>> {
        let mut made = self.made(place);
        let ends = place
            .match_indices('\\')
            .map(|(i, _)| i)
            .chain([place.len()]);
        for end in ends {
            let parent = &place[..end];
            if Key::create(&format!(r"{}\{parent}", self.0))?.1 && !made.iter().any(|m| m == parent)
            {
                made.insert(0, parent.to_owned());
            }
        }
        Ok(made)
    }

    /// What `add` noted there. Nothing but keys above our own counts, whatever it says.
    fn made(&self, place: &str) -> Vec<String> {
        let list = read(&self.key(place), MADE).unwrap_or_default();
        let list = list.to_string_lossy();
        let above = |k: &&str| place == *k || place.starts_with(&format!(r"{k}\"));
        let keys = list.split(';').filter(|k| !k.is_empty()).filter(above);
        keys.map(str::to_owned).collect()
    }

    fn remove(&self) -> Result<()> {
        let mut result = Ok(());
        let mut made: Vec<String> = Vec::new();
        for place in PLACES {
            made.extend(self.made(place));
            // SAFETY: plain call; the path always ends in our own key.
            let code =
                unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.key(place))) };
            if code != ERROR_FILE_NOT_FOUND && code != ERROR_PATH_NOT_FOUND {
                result = result.and(check(code));
            }
        }
        // The innermost first. What others have put there meanwhile keeps them alive.
        made.sort_by_key(|k| (std::cmp::Reverse(k.len()), k.clone()));
        made.dedup();
        for parent in made {
            remove_if_empty(&format!(r"{}\{parent}", self.0));
        }
        result
    }

    fn repair(&self, exe: &Path) -> Result<()> {
        match self.entry(exe) {
            Entry::Other(old) if !old.exists() => {
                let text = read(&self.key(PLACES[0]), "");
                let text = text.map_or_else(
                    || "Open in Faster File Explorer".to_owned(),
                    |t| t.to_string_lossy().into_owned(),
                );
                self.add(exe, &text)
            }
            _ => Ok(()),
        }
    }
}

fn plain(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `C:\a b\x.exe` from `"C:\a b\x.exe" "%V"`.
fn program(command: OsString) -> Option<PathBuf> {
    let units: Vec<u16> = command.encode_wide().collect();
    let quote = u16::from(b'"');
    let mut parts = units.strip_prefix(&[quote])?.split(|u| *u == quote);
    let path = parts.next().filter(|p| !p.is_empty())?;
    Some(OsString::from_wide(path).into())
}

fn check(code: WIN32_ERROR) -> Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(Error::from_hresult(code.to_hresult()))
    }
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `create` or `open`, closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    /// `true`: it did not exist.
    fn create(path: &str) -> Result<(Self, bool)> {
        let mut key = HKEY::default();
        let mut how = REG_CREATE_KEY_DISPOSITION::default();
        // SAFETY: the out pointers are locals.
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                None,
                &mut key,
                Some(&mut how),
            )
        })?;
        Ok((Self(key), how == REG_CREATED_NEW_KEY))
    }

    fn open(path: &str, access: REG_SAM_FLAGS) -> Result<Self> {
        let mut key = HKEY::default();
        // SAFETY: the out pointer is a local.
        check(unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                access,
                &mut key,
            )
        })?;
        Ok(Self(key))
    }

    /// `""` = the default value.
    fn set(&self, name: &str, text: &[u16]) -> Result<()> {
        let bytes: Vec<u8> = text
            .iter()
            .chain([&0])
            .flat_map(|u| u.to_le_bytes())
            .collect();
        // SAFETY: the key is open; the data is a terminated string.
        check(unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, REG_SZ, Some(&bytes)) })
    }

    fn is_empty(&self) -> bool {
        let (mut keys, mut values) = (1, 1);
        // SAFETY: the out pointers are locals.
        let code = unsafe {
            RegQueryInfoKeyW(
                self.0,
                None,
                None,
                None,
                Some(&mut keys),
                None,
                None,
                Some(&mut values),
                None,
                None,
                None,
                None,
            )
        };
        code == ERROR_SUCCESS && keys == 0 && values == 0
    }
}

fn remove_if_empty(path: &str) {
    if Key::open(path, KEY_READ).is_ok_and(|k| k.is_empty()) {
        // SAFETY: plain call. It refuses to delete a key that has got another one inside meanwhile.
        let _ = unsafe { RegDeleteKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), 0, None) };
    }
}

/// A text as it is, unlike `util::reg_string` without a limit that would hide a long one.
fn read(key: &str, value: &str) -> Option<OsString> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut buf = vec![0u16; 2048];
    for _ in 0..4 {
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: `len` is the size of `buf` in bytes.
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &key,
                &value,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if code == ERROR_SUCCESS {
            return Some(from_buf(&buf));
        }
        if code != ERROR_MORE_DATA {
            return None;
        }
        buf.resize(buf.len().max(len as usize / 2) * 2, 0);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const ROOT: &str = r"Software\FasterFileExplorer-Test";

    /// A branch of the registry that nobody else looks at.
    struct Test(Place);
    impl Test {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let (process, n) = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            Self(Place(format!(r"{ROOT}\{process}-{n}")))
        }
        fn path(&self, key: &str) -> String {
            format!(r"{}\{key}", self.0.0)
        }
        fn there(&self, key: &str) -> bool {
            Key::open(&self.path(key), KEY_READ).is_ok()
        }
        fn command(&self, place: &str) -> String {
            let key = self.path(&format!(r"{place}\{OURS}\command"));
            read(&key, "").unwrap().into_string().unwrap()
        }
    }
    impl Drop for Test {
        fn drop(&mut self) {
            // SAFETY: plain call for the branch made above.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.0.0)) };
            remove_if_empty(ROOT);
        }
    }

    #[test]
    fn on_and_off_leaves_no_trace() {
        let t = Test::new();
        let exe = Path::new(r"C:\Program Files\Пример\Faster File Explorer.exe");
        assert_eq!(t.0.entry(exe), Entry::Off);
        t.0.remove().unwrap();
        t.0.add(exe, "Open here").unwrap();
        assert_eq!(t.0.entry(exe), Entry::On);
        for place in PLACES {
            let expected = format!("\"{}\" \"%V\"", exe.display());
            assert_eq!(t.command(place), expected);
            let ours = t.path(&format!(r"{place}\{OURS}"));
            assert_eq!(read(&ours, "").unwrap(), "Open here");
            assert_eq!(
                read(&ours, "Icon").unwrap(),
                &*format!("\"{}\",0", exe.display())
            );
            assert_eq!(read(&ours, "NoWorkingDirectory").unwrap(), "");
            assert_eq!(
                read(&t.path(place), ""),
                None,
                "never what a double click does"
            );
        }
        // Twice must not make it forget what it has created.
        t.0.add(exe, "Open here").unwrap();
        t.0.remove().unwrap();
        assert_eq!(t.0.entry(exe), Entry::Off);
        assert!(!t.there("Directory") && !t.there("Drive"));
    }

    #[test]
    fn keys_of_others_stay() {
        let t = Test::new();
        let exe = Path::new(r"C:\x.exe");
        let other = Key::create(&t.path(r"Directory\shell\Other\command"))
            .unwrap()
            .0;
        other.set("", &plain("other.exe")).unwrap();
        // Empty, but not made by us.
        drop(Key::create(&t.path("Drive")).unwrap());
        t.0.add(exe, "x").unwrap();
        // Somebody moves in next to us.
        drop(Key::create(&t.path(r"Directory\Background\shell\Late")).unwrap());
        t.0.remove().unwrap();
        assert_eq!(t.command_of_other(), "other.exe");
        assert!(t.there(r"Directory\Background\shell\Late"));
        assert!(t.there("Drive") && !t.there(r"Drive\shell"));
        assert!(!t.there(&format!(r"Directory\shell\{OURS}")));
    }
    impl Test {
        fn command_of_other(&self) -> OsString {
            read(&self.path(r"Directory\shell\Other\command"), "").unwrap()
        }
    }

    #[test]
    fn only_a_dead_entry_is_repaired() {
        let t = Test::new();
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old.exe"), dir.path().join("new.exe"));
        t.0.repair(&new).unwrap();
        assert_eq!(t.0.entry(&new), Entry::Off, "never switched on by itself");
        std::fs::write(&old, "").unwrap();
        t.0.add(&old, "Отваряне").unwrap();
        t.0.repair(&new).unwrap();
        assert_eq!(t.0.entry(&new), Entry::Other(old.clone()), "it still works");
        std::fs::remove_file(&old).unwrap();
        t.0.repair(&new).unwrap();
        assert_eq!(t.0.entry(&new), Entry::On);
        let text = read(&t.path(&format!(r"Drive\shell\{OURS}")), "").unwrap();
        assert_eq!(text, "Отваряне", "in the language of the user");
        // The same file, spelled differently.
        let shouted: PathBuf = new.to_string_lossy().to_uppercase().into();
        assert_eq!(t.0.entry(&shouted), Entry::On);
    }

    #[test]
    fn notes_of_others_are_not_followed() {
        let t = Test::new();
        drop(Key::create(&t.path("Precious")).unwrap());
        t.0.add(Path::new(r"C:\x.exe"), "x").unwrap();
        let ours = Key::create(&t.0.key(PLACES[0])).unwrap().0;
        ours.set(MADE, &plain(r"Precious;..;;Directory\shell"))
            .unwrap();
        t.0.remove().unwrap();
        assert!(t.there("Precious"));
    }

    #[test]
    fn placeholders_in_the_path_are_refused() {
        // Before anything is written.
        assert!(add(Path::new(r"C:\100%V\x.exe"), "x").is_err());
    }
}
