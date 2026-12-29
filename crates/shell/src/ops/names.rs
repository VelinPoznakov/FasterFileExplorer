use crate::places::attributes;
use crate::util::{from_buf, plain, verbatim};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::GetLongPathNameW;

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
