use super::held;
use crate::places::attributes;
use crate::util::{from_buf, plain, verbatim};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW,
};
use windows::Win32::UI::WindowsAndMessaging::LoadStringW;
use windows::core::{PWSTR, w};

/// Longest name on NTFS, in UTF-16 units.
const MAX_NAME: usize = 255;

/// Text with every character passed through `f`. Halves of surrogate pairs, which names may contain, stay different from
/// each other: they become a zero character, which no name contains, and their number.
fn map_text(text: &OsStr, f: impl Fn(char) -> char) -> String {
    let mut out = String::with_capacity(text.len());
    for c in char::decode_utf16(text.encode_wide()) {
        match c {
            Ok(c) => out.push(f(c)),
            Err(e) => out.push_str(&format!("\0{:x}", e.unpaired_surrogate())),
        }
    }
    out
}

fn text_of(path: &Path, f: impl Fn(char) -> char) -> String {
    let mut text = map_text(plain(path).as_os_str(), f);
    text.truncate(text.trim_end_matches('\\').len());
    text
}

/// Identity of a path the way Windows normally compares names (without regard to case, by its own table), with or without
/// `\\?\` and separators at the end. In case-sensitive folders different items can have the same key: see
/// `held::same_entry`.
pub fn key(path: &Path) -> String {
    text_of(path, fx_core::text::fold_name)
}

/// The path as it is written, except for `\\?\` and separators at the end.
pub fn exact(path: &Path) -> String {
    text_of(path, |c| c)
}

/// `key`, but `exact` where case matters.
#[derive(Default)]
pub struct EntryKeys(HashMap<PathBuf, bool>);

impl EntryKeys {
    pub fn of(&mut self, path: &Path) -> String {
        if path.parent().is_some_and(|p| self.case_matters(p)) {
            exact(path)
        } else {
            key(path)
        }
    }
    fn case_matters(&mut self, folder: &Path) -> bool {
        if let Some(known) = self.0.get(folder) {
            return *known;
        }
        let matters = held::is_case_sensitive(folder)
            || folder.parent().is_some_and(|p| self.case_matters(p));
        self.0.insert(folder.to_owned(), matters);
        matters
    }
}

/// Tells whether a name is taken in `folder`. What cannot be examined counts as taken, but not for ever: where nothing can
/// be examined, no name would ever be free.
pub fn taken_in(folder: &Path) -> impl Fn(&OsStr) -> bool + '_ {
    let asked = Cell::new(0);
    move |name| {
        asked.set(asked.get() + 1);
        asked.get() < 10_000 && !held::is_gone(&folder.join(name))
    }
}

/// Last component with its long name, also when the shell handed out a short (8.3) path for an overlong one.
pub fn leaf(path: &Path) -> Option<OsString> {
    let name = path.file_name()?;
    if !name.as_encoded_bytes().contains(&b'~') {
        return Some(name.to_owned());
    }
    let mut buf = vec![0u16; 32768];
    // SAFETY: valid path; the buffer is passed with its length.
    let len = unsafe { GetLongPathNameW(&verbatim(path), Some(&mut buf)) };
    if len == 0 || len as usize >= buf.len() {
        return Some(name.to_owned());
    }
    PathBuf::from(from_buf(&buf))
        .file_name()
        .map(OsStr::to_owned)
}

/// Names in one folder, compared as Windows normally does.
#[derive(Default)]
pub struct NameSet(HashSet<String>);

impl NameSet {
    pub fn contains(&self, name: &OsStr) -> bool {
        self.0.contains(&map_text(name, fx_core::text::fold_name))
    }
    pub fn insert(&mut self, name: &OsStr) {
        self.0.insert(map_text(name, fx_core::text::fold_name));
    }
}

/// (name without extension, extension with its dot). ".profile" is all extension, as Explorer sees it.
fn split(name: &OsStr, is_dir: bool) -> (OsString, OsString) {
    let bytes: Vec<u16> = name.encode_wide().collect();
    let dot = bytes
        .iter()
        .rposition(|c| *c == u16::from(b'.'))
        .filter(|_| !is_dir)
        .unwrap_or(bytes.len());
    (
        OsString::from_wide(&bytes[..dot]),
        OsString::from_wide(&bytes[dot..]),
    )
}

fn join(parts: &[&OsStr]) -> OsString {
    parts.iter().copied().collect()
}

/// `name` itself if free, else "name (2).ext", "name (3).ext", ...
pub fn free_name(name: &OsStr, is_dir: bool, taken: &dyn Fn(&OsStr) -> bool) -> OsString {
    if !taken(name) {
        return name.to_owned();
    }
    if let Some(text) = name.to_str() {
        return fx_core::rename::unique_name(text, is_dir, &|n| taken(OsStr::new(n))).into();
    }
    let (stem, ext) = split(name, is_dir);
    (2u64..)
        .map(|n| join(&[&stem, format!(" ({n})").as_ref(), &ext]))
        .find(|n| !taken(n))
        .unwrap_or_else(|| name.to_owned())
}

/// How Explorer names a copy next to its original, e.g. "%s - Copy", in the language of Windows.
fn copy_pattern() -> String {
    let mut buf = [0u16; 128];
    // SAFETY: the module is only mapped as data, and stays loaded; the buffer is passed with its length.
    unsafe {
        let flags = LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE;
        if let Ok(shell) = LoadLibraryExW(w!("shell32.dll"), None, flags) {
            LoadStringW(
                Some(shell.into()),
                4178,
                PWSTR(buf.as_mut_ptr()),
                buf.len() as i32,
            );
        }
    }
    let pattern = from_buf(&buf).to_string_lossy().into_owned();
    let valid = pattern.matches('%').count() == 1 && pattern.contains("%s") && pattern.len() > 3;
    if valid {
        pattern
    } else {
        "%s - Copy".to_owned()
    }
}

/// Free name for a copy next to its original, exactly as Explorer chooses it: "name - Copy.ext", then
/// "name - Copy (2).ext". A number the name already contains is counted up instead: "a (2) - Copy" -> "a (3) - Copy".
pub fn copy_name(name: &OsStr, is_dir: bool, taken: &dyn Fn(&OsStr) -> bool) -> OsString {
    static PATTERN: LazyLock<String> = LazyLock::new(copy_pattern);
    let (stem, ext) = split(name, is_dir);
    let (before, after) = PATTERN.split_once("%s").unwrap_or(("", " - Copy"));
    let copy = join(&[before.as_ref(), &stem, after.as_ref()]);
    let first = join(&[&copy, &ext]);
    // Room for a number, too.
    if first.encode_wide().count() > MAX_NAME - 8 {
        return free_name(name, is_dir, taken);
    }
    if !taken(&first) {
        return first;
    }
    if let Some((left, number, right)) = copy.to_str().and_then(numbered)
        && let Some(name) = (1..10_000)
            .map(|n| {
                join(&[
                    left.as_ref(),
                    (number + n).to_string().as_ref(),
                    right.as_ref(),
                    &ext,
                ])
            })
            .find(|n| !taken(n))
    {
        return name;
    }
    free_name(&first, is_dir, taken)
}

/// Takes "a (2) - Copy" apart around its first number in parentheses.
fn numbered(name: &str) -> Option<(&str, u64, &str)> {
    name.match_indices('(').find_map(|(open, _)| {
        let rest = &name[open + 1..];
        let close = rest.find(')')?;
        let number = rest[..close]
            .parse()
            .ok()
            .filter(|_| rest.as_bytes()[0].is_ascii_digit())?;
        Some((&name[..=open], number, &rest[close..]))
    })
}

/// `path` itself if free, else "name (2).ext", "name (3).ext", ...
pub fn unique(path: &Path, is_dir: bool) -> PathBuf {
    if attributes(path).is_none() {
        return path.to_owned();
    }
    let name = path.file_name().unwrap_or_default();
    let (stem, ext) = match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ext)) if !is_dir => (stem, Some(ext)),
        _ => (name, None),
    };
    (2u32..)
        .map(|n| {
            let mut new = stem.to_owned();
            new.push(format!(" ({n})"));
            if let Some(ext) = ext {
                new.push(".");
                new.push(ext);
            }
            path.with_file_name(new)
        })
        .find(|p| attributes(p).is_none())
        .unwrap_or_else(|| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_compare_like_windows() {
        let same = |a: &str, b: &str| key(Path::new(a)) == key(Path::new(b));
        assert!(same(r"C:\Straße\ÄÖ.txt", r"\\?\c:\sTRAßE\äö.TXT\"));
        for (a, b) in [
            ("k", "\u{212A}"),
            ("ß", "\u{1E9E}"),
            ("ω", "\u{2126}"),
            ("å", "\u{212B}"),
            ("i", "İ"),
        ] {
            assert!(!same(a, b), "{a} {b}");
            let mut names = NameSet::default();
            names.insert(a.as_ref());
            assert!(
                names.contains(a.as_ref()) && !names.contains(b.as_ref()),
                "{a}"
            );
        }
        // Names that are no valid text.
        let odd = |unit: u16| PathBuf::from(OsString::from_wide(&[0x61, unit]));
        assert_ne!(key(&odd(0xD800)), key(&odd(0xD801)));
        assert_ne!(key(&odd(0xD800)), key(Path::new("a\u{FFFD}")));
        assert_ne!(exact(Path::new("A")), exact(Path::new("a")));
    }

    #[test]
    fn searching_for_a_name_ends() {
        // Nothing can be said about any name here.
        let asked = taken_in(Path::new("C:\\in:valid*"));
        assert!(!free_name("x".as_ref(), false, &asked).is_empty());
    }
}
