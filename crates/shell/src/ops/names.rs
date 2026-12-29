use crate::places::attributes;
use crate::util::{from_buf, plain, verbatim};
use std::collections::HashSet;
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

/// Case-insensitive identity of a path, with or without `\\?\` and separators at the end.
pub fn key(path: &Path) -> String {
    plain(path)
        .to_string_lossy()
        .trim_end_matches('\\')
        .to_lowercase()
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

/// Names in one folder, regardless of case.
#[derive(Default)]
pub struct NameSet(HashSet<String>);

impl NameSet {
    pub fn contains(&self, name: &OsStr) -> bool {
        self.0.contains(&name.to_string_lossy().to_lowercase())
    }
    pub fn insert(&mut self, name: &OsStr) {
        self.0.insert(name.to_string_lossy().to_lowercase());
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
