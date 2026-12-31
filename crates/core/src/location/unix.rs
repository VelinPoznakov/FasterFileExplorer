use super::{Location, os_key, percent_decode, strip_prefix_ignore_case};
use std::ffi::OsStr;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// The folder meant by what was typed, which has no quotes any more; `None` if malformed.
pub(super) fn parse(
    bare: &str,
    cwd: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let text = bare.trim();
    if let Some(url) = strip_prefix_ignore_case(text, "file:") {
        return file_url_path(url);
    }
    let home = (text == "~" || text.starts_with("~/"))
        .then(|| env("HOME"))
        .flatten();
    let text = match home {
        Some(home) => home + &text[1..],
        None => text.to_owned(),
    };
    absolute(text.as_bytes(), cwd)
}

/// Without `.`, `..` and repeated separators.
fn absolute(text: &[u8], cwd: Option<&Path>) -> Option<PathBuf> {
    if text.contains(&0) {
        return None;
    }
    let mut path = if text.starts_with(b"/") {
        Vec::new()
    } else {
        names(cwd?)?
    };
    push(&mut path, text);
    Some(join(&path))
}

/// The names in an absolute path, outermost first, with `.` and `..` resolved.
fn names(path: &Path) -> Option<Vec<&[u8]>> {
    let bytes = path.as_os_str().as_bytes();
    let mut names = Vec::new();
    bytes.starts_with(b"/").then(|| push(&mut names, bytes))?;
    Some(names)
}

fn push<'a>(path: &mut Vec<&'a [u8]>, more: &'a [u8]) {
    for name in more.split(|&b| b == b'/') {
        match name {
            b"" | b"." => {}
            b".." => {
                path.pop();
            }
            name => path.push(name),
        }
    }
}

fn join(names: &[&[u8]]) -> PathBuf {
    let mut path = b"/".to_vec();
    path.extend(names.join(&b'/'));
    std::ffi::OsString::from_vec(path).into()
}

/// Where "Up" leads from a folder.
pub(super) fn parent(path: &Path) -> Option<Location> {
    let Some(mut names) = names(path) else {
        return path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| Location::Folder(p.into()));
    };
    Some(match names.pop() {
        Some(_) => Location::Folder(join(&names)),
        None => Location::ThisPc,
    })
}

/// Whether there is a name after the root.
pub(super) fn has_name(path: &Path) -> bool {
    names(path).is_some_and(|n| !n.is_empty())
}

/// Components of a path, folded so that equal vectors mean the same path. Upper and lower case are the same, as on
/// nearly every volume of a Mac, and so are both ways to store letters with marks.
pub(crate) fn identity(path: &Path) -> Vec<Vec<u8>> {
    let Some(names) = names(path) else {
        return path.components().map(|c| os_key(c.as_os_str())).collect();
    };
    let mut key = vec![b"/".to_vec()];
    key.extend(names.iter().map(|n| name_identity(OsStr::from_bytes(n))));
    key
}

pub(super) fn name_identity(name: &OsStr) -> Vec<u8> {
    #[cfg(target_os = "macos")]
    if let Some(name) = name.to_str() {
        return os_key(OsStr::new(&*crate::text::decomposed(name)));
    }
    os_key(name)
}

/// Lower-cased text form of a path, without trailing separator: the key for per-folder settings.
pub(crate) fn storage_key(path: &Path) -> String {
    let clean = names(path).map(|n| join(&n));
    clean
        .as_deref()
        .unwrap_or(path)
        .to_string_lossy()
        .to_lowercase()
}

pub(super) fn folder_title(path: &Path) -> String {
    let names = names(path);
    match names.as_ref().and_then(|n| n.last()) {
        Some(name) => String::from_utf8_lossy(name).into_owned(),
        None => path.to_string_lossy().into_owned(),
    }
}

/// Other computers have no paths of their own here.
pub(super) fn share_server(_: &Path) -> Option<PathBuf> {
    None
}

/// Text that `parse` maps back to exactly this path: a URL if it has characters that mean something in an address.
pub(super) fn literal_path(path: &Path) -> String {
    let clean = names(path).map(|n| join(&n));
    let path = clean.as_deref().unwrap_or(path);
    let is_plain = |t: &&str| {
        !t.ends_with(char::is_whitespace)
            && !t.contains(|c: char| c.is_control() || matches!(c, '|' | '"'))
    };
    if let Some(text) = path.to_str().filter(is_plain) {
        return text.to_owned();
    }
    file_url(path)
}

/// Keeps every byte: the functions of macOS would spell letters with accents in another way.
pub fn file_url(path: &Path) -> String {
    let mut url = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            url.push(b.into());
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

/// The path in what follows "file:".
fn file_url_path(url: &str) -> Option<PathBuf> {
    let path = match url.strip_prefix("//") {
        Some(rest) => {
            let (host, path) = rest.split_at(rest.find('/')?);
            let is_here = host.is_empty() || host.eq_ignore_ascii_case("localhost");
            is_here.then_some(path)?
        }
        None => url,
    };
    let path = percent_decode(path);
    path.starts_with(b"/").then(|| absolute(&path, None))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::location::{ParseError, is_same_or_inside, same_path};

    fn env(name: &str) -> Option<String> {
        (name == "HOME").then(|| "/Users/me".into())
    }
    fn parse(input: &str) -> Result<Location, ParseError> {
        Location::parse(input, Some(Path::new("/work/src")), &env)
    }
    /// Exact text of the parsed folder (PathBuf equality would hide separators).
    fn text(input: &str) -> String {
        match parse(input) {
            Ok(Location::Folder(p)) => p.into_os_string().into_string().unwrap(),
            other => panic!("{input:?} -> {other:?}"),
        }
    }
    fn folder(p: &str) -> Location {
        Location::Folder(p.into())
    }

    #[test]
    fn typed_paths() {
        for (input, path) in [
            ("/", "/"),
            ("/..", "/"),
            ("  /usr/lib/  ", "/usr/lib"),
            ("\"/My Files\"", "/My Files"),
            ("//a/./b//../c", "/a/c"),
            ("~", "/Users/me"),
            ("~/x/../y", "/Users/me/y"),
            ("~other", "/work/src/~other"),
            ("sub", "/work/src/sub"),
            ("../lib", "/work/lib"),
            (r"/a\b:c", r"/a\b:c"),
            ("/100%/%PATH%", "/100%/%PATH%"),
            ("/a. /b.", "/a. /b."),
            ("/снимки", "/снимки"),
            ("file:///My%20Files/%D0%B6", "/My Files/ж"),
            ("FILE://localhost/a%7Cb", "/a|b"),
            ("file:/a", "/a"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
        for input in [
            "file://server/share",
            "file:a",
            "file://",
            "/a\0b",
            "|x",
            "/|x",
        ] {
            assert!(
                matches!(parse(input), Err(ParseError::Invalid(_))),
                "{input:?}"
            );
        }
        assert_eq!(parse(" \"\" "), Err(ParseError::Empty));
        assert_eq!(parse("this pc"), Ok(Location::ThisPc));
        assert!(Location::parse("sub", None, &env).is_err());
    }

    #[test]
    fn addresses_lead_back() {
        let odd = OsStr::from_bytes(b"/not \xFF text");
        for path in [
            "/",
            "/usr/lib",
            "/a|b",
            "/say \"hi\"",
            "/blank ",
            "/new\nline",
            "/50%",
            "/%41",
            "/~",
            "/file:x",
            r"/back\slash",
            "/жук",
        ]
        .map(OsStr::new)
        .into_iter()
        .chain([odd])
        {
            let place = Location::Folder(path.into());
            assert_eq!(parse(&place.address()), Ok(place), "{path:?}");
            if path != "/" {
                let archive = Location::Archive {
                    zip: path.into(),
                    inner: "a/b".into(),
                };
                assert_eq!(parse(&archive.address()), Ok(archive), "{path:?}");
            }
        }
        assert_eq!(folder("/a b/ж").address(), "/a b/ж");
        assert_eq!(folder("/a|b").address(), "file:///a%7Cb");
    }

    #[test]
    fn up_and_titles() {
        let labels =
            |l: Location| -> Vec<String> { l.crumbs().into_iter().map(|c| c.label).collect() };
        assert_eq!(folder("/a/b/").parent(), Some(folder("/a")));
        assert_eq!(folder("/a").parent(), Some(folder("/")));
        assert_eq!(folder("/").parent(), Some(Location::ThisPc));
        let computer = crate::i18n::tr("This PC");
        assert_eq!(labels(folder("/a/b")), [computer, "/", "a", "b"]);
        let archive = Location::Archive {
            zip: "/a/x.zip".into(),
            inner: "in".into(),
        };
        assert_eq!(labels(archive.clone()), [computer, "/", "a", "x.zip", "in"]);
        assert_eq!(
            folder("/a/x.zip/in").resolve_archive(&|p| p == Path::new("/a/x.zip")),
            archive
        );
    }

    #[test]
    fn comparisons() {
        let same = |a: &str, b: &str| same_path(Path::new(a), Path::new(b));
        assert!(same("/A/Ж/", "/a/ж"));
        assert!(same("/a/./b", "/a/c/../b"));
        assert!(!same("/a", "a") && !same("/", "/a"));
        let inside = |a: &str, b: &str| is_same_or_inside(Path::new(a), Path::new(b));
        assert!(inside("/a/b", "/A") && inside("/a", "/") && inside("/a", "/a/"));
        assert!(!inside("/ab", "/a") && !inside("/a", "/a/b"));
        assert_eq!(storage_key(Path::new("/A/Ж/")), "/a/ж");
    }
}
