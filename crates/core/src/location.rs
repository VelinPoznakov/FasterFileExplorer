use crate::i18n::{tr, trf};
use crate::text;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
#[cfg(unix)]
pub use system::file_url;
pub use system::identity;
pub(crate) use system::storage_key;

/// What paths look like: with drives and shares on Windows, with a single root elsewhere.
#[cfg_attr(windows, path = "location/windows.rs")]
#[cfg_attr(not(windows), path = "location/unix.rs")]
mod system;

/// Anything a pane can display.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Location {
    Home,
    ThisPc,
    RecycleBin,
    Network,
    Folder(PathBuf),
    /// Inside a .zip or .7z file: `inner` uses '/' separators, "" is the archive root.
    Archive {
        zip: PathBuf,
        inner: String,
    },
    /// Recursive search below `root`; `root == None` means every fixed drive.
    Search {
        root: Option<PathBuf>,
        query: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Crumb {
    pub label: String,
    pub location: Location,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    /// Unknown virtual name or malformed path.
    Invalid(String),
}

impl Location {
    /// Interpret address-bar input: quotes, surrounding whitespace, `%VAR%`, `~`, '/' as '\', `C:` as `C:\`,
    /// UNC, `file:///` URLs, names such as "This PC" / "Home" / "Recycle Bin" / "Network" (case-insensitive),
    /// and paths relative to `cwd`, with `.`/`..` normalised lexically. No disk access: existence is the caller's job.
    /// `env` resolves variable names (injected for tests); an unknown variable is left as typed.
    ///
    /// `zip|inner/dir` (see [`Location::address`]) is the only form that yields an `Archive`; to accept Explorer's
    /// `C:\x.zip\inner` as well, pass the result through [`Location::resolve_archive`].
    pub fn parse(
        input: &str,
        cwd: Option<&Path>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ParseError> {
        let typed = input.trim();
        let invalid = || ParseError::Invalid(typed.to_owned());
        let unquoted = match typed.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
            Some(inner) => inner,
            None => typed,
        };
        if let Some((zip, inner)) = unquoted.split_once('|') {
            return match Self::parse(zip, cwd, env) {
                Ok(folder @ Self::Folder(_)) if folder.has_name() => {
                    let Self::Folder(zip) = folder else {
                        return Err(invalid());
                    };
                    Ok(Self::Archive {
                        zip,
                        inner: normalize_inner(inner),
                    })
                }
                _ => Err(invalid()),
            };
        }

        let bare = unquoted.replace('"', "");
        if bare.trim().is_empty() {
            return Err(ParseError::Empty);
        }
        if let Some(virt) = virtual_name(bare.trim()) {
            return Ok(virt);
        }
        system::parse(&bare, cwd, env)
            .map(Self::Folder)
            .ok_or_else(invalid)
    }

    /// Short name for tabs ("Downloads", "C:\\", "This PC", "photos.zip", "Search: foo").
    pub fn title(&self) -> String {
        match self {
            Self::Home => tr("Home").into(),
            Self::ThisPc => tr("This PC").into(),
            Self::RecycleBin => tr("Recycle Bin").into(),
            Self::Network => tr("Network").into(),
            Self::Folder(p) => system::folder_title(p),
            Self::Archive { zip, inner } => match inner.trim_end_matches('/').rsplit('/').next() {
                Some(last) if !last.is_empty() => last.to_owned(),
                _ => system::folder_title(zip),
            },
            Self::Search { query, .. } => trf("Search: {query}", &[("query", query)]),
        }
    }

    /// Text for the address bar in edit mode; `parse(address())` must round-trip for non-search locations.
    ///
    /// Archives read `C:\photos.zip|inner/dir` ('|' cannot occur in a file name). Paths that would be altered when typed
    /// (two '%', trailing dots or blanks, device names) get the `\\?\` prefix. Searches yield the address of the searched folder.
    pub fn address(&self) -> String {
        let text = match self {
            Self::Home | Self::ThisPc | Self::RecycleBin | Self::Network => return self.title(),
            Self::Folder(p) => system::literal_path(p),
            Self::Archive { zip, inner } => format!("{}|{inner}", system::literal_path(zip)),
            Self::Search {
                root: Some(root), ..
            } => system::literal_path(root),
            Self::Search { root: None, .. } => return Self::ThisPc.title(),
        };
        if text.ends_with([' ', '"']) || text.ends_with(char::is_whitespace) {
            format!("\"{text}\"")
        } else {
            text
        }
    }

    /// "Up" button target. Drive root -> ThisPc, `\\server\share` -> Network, archive root -> containing folder.
    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Home | Self::ThisPc | Self::RecycleBin | Self::Network => None,
            Self::Folder(p) => system::parent(p),
            Self::Archive { zip, inner } => {
                let inner = inner.trim_end_matches('/');
                if inner.is_empty() {
                    return Self::Folder(zip.clone()).parent();
                }
                let up = inner.rsplit_once('/').map_or("", |(up, _)| up);
                Some(Self::Archive {
                    zip: zip.clone(),
                    inner: up.into(),
                })
            }
            Self::Search { root, .. } => Some(root.clone().map_or(Self::ThisPc, Self::Folder)),
        }
    }

    /// Breadcrumb trail, outermost first, last element is `self`.
    /// Network paths include the server ("Network > server > share"), although "Up" skips it.
    pub fn crumbs(&self) -> Vec<Crumb> {
        let mut trail = Vec::new();
        let mut next = Some(self.clone());
        while let Some(location) = next {
            next = location.parent();
            let server = location
                .folder()
                .and_then(system::share_server)
                .map(Self::Folder);
            trail.push(Crumb {
                label: location.title(),
                location,
            });
            if let Some(location) = server {
                trail.push(Crumb {
                    label: location.title(),
                    location,
                });
            }
        }
        trail.reverse();
        trail
    }

    /// Real folder on disk, if this is one.
    pub fn folder(&self) -> Option<&Path> {
        if let Self::Folder(p) = self {
            Some(p)
        } else {
            None
        }
    }

    /// Turn a path that leads into an archive *file* (`C:\x.zip`, `C:\x.zip\inner`) into the matching `Archive`.
    /// `is_file` is only asked about path prefixes that look like one. May touch the disk: call it on a worker.
    pub fn resolve_archive(self, is_file: &dyn Fn(&Path) -> bool) -> Self {
        let Self::Folder(path) = &self else {
            return self;
        };
        for zip in path.ancestors() {
            if is_archive(zip) && is_file(zip) {
                let inner = path.strip_prefix(zip).unwrap_or(Path::new(""));
                let inner: Vec<_> = inner.iter().map(OsStr::to_string_lossy).collect();
                return Self::Archive {
                    zip: zip.into(),
                    inner: inner.join("/"),
                };
            }
        }
        self
    }

    fn has_name(&self) -> bool {
        self.folder().is_some_and(system::has_name)
    }
}

/// Whether a file of this name is an archive that is looked into like a folder. More kinds are known as archives, but only
/// these can be read.
pub fn is_archive(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| ["zip", "7z"].iter().any(|a| e.eq_ignore_ascii_case(a)))
}

/// Case-insensitive Windows path equality ignoring a trailing separator (roots keep theirs).
pub fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str() || identity(a) == identity(b)
}

/// True when `child` is `ancestor` itself or lies below it (case-insensitive, component-wise).
pub fn is_same_or_inside(child: &Path, ancestor: &Path) -> bool {
    identity(child).starts_with(&identity(ancestor))
}

/// Equal for names that cannot both be in one folder, except where a drive tells upper and lower case apart.
pub fn name_identity(name: &OsStr) -> Vec<u8> {
    system::name_identity(name)
}

/// Folds the valid parts of a name and keeps invalid bytes, so distinct broken names stay distinct.
pub(crate) fn os_key(name: &OsStr) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len());
    for chunk in name.as_encoded_bytes().utf8_chunks() {
        key.extend_from_slice(text::name_key(chunk.valid()).as_bytes());
        key.extend_from_slice(chunk.invalid());
    }
    key
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

fn virtual_name(text: &str) -> Option<Location> {
    // The names on screen, and always the English ones: addresses are kept and passed on across a change of the language.
    let typed = text.to_lowercase();
    let shown = |l: Location| (l.title().to_lowercase() == typed).then_some(l);
    let found = [
        Location::Home,
        Location::ThisPc,
        Location::RecycleBin,
        Location::Network,
    ];
    if let Some(l) = found.into_iter().find_map(shown) {
        return Some(l);
    }
    let is = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(text));
    if is(&["Home", "Quick access", "shell:Home"]) {
        Some(Location::Home)
    } else if is(&[
        "This PC",
        "ThisPC",
        "Computer",
        "My Computer",
        "shell:MyComputerFolder",
    ]) {
        Some(Location::ThisPc)
    } else if is(&["Recycle Bin", "RecycleBin", "shell:RecycleBinFolder"]) {
        Some(Location::RecycleBin)
    } else if is(&["Network", "shell:NetworkPlacesFolder"]) {
        Some(Location::Network)
    } else {
        None
    }
}

/// Malformed escapes stay as they are.
pub fn percent_decode(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let escaped = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| {
                Some(char::from(h[0]).to_digit(16)? << 4 | char::from(h[1]).to_digit(16)?)
            });
        match escaped {
            Some(b) => {
                out.push(b as u8);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

fn normalize_inner(inner: &str) -> String {
    let mut parts = Vec::new();
    for part in inner.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    parts.join("/")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::Component;

    fn env(name: &str) -> Option<String> {
        match name.to_ascii_uppercase().as_str() {
            "USERPROFILE" => Some(r"C:\Users\me".into()),
            "TEMP" => Some("C:/Temp/".into()),
            "SHARE" => Some(r"\\srv\data".into()),
            "NAME" => Some("me".into()),
            _ => None,
        }
    }
    fn parse_in(input: &str, cwd: &str) -> Result<Location, ParseError> {
        Location::parse(input, Some(Path::new(cwd)), &env)
    }
    /// Exact text of the parsed folder (PathBuf equality would hide separators).
    fn text_in(input: &str, cwd: &str) -> String {
        match parse_in(input, cwd) {
            Ok(Location::Folder(p)) => p.into_os_string().into_string().unwrap(),
            other => panic!("{input:?} -> {other:?}"),
        }
    }
    fn text(input: &str) -> String {
        text_in(input, r"C:\work\src")
    }
    fn assert_invalid(input: &str) {
        let got = parse_in(input, r"C:\work\src");
        assert!(
            matches!(got, Err(ParseError::Invalid(_))),
            "{input:?} -> {got:?}"
        );
    }
    fn folder(p: &str) -> Location {
        Location::Folder(p.into())
    }

    #[test]
    fn absolute_paths() {
        for (input, path) in [
            (r"C:\Windows", r"C:\Windows"),
            (r"  C:\Windows\  ", r"C:\Windows"),
            (r#""C:\Program Files""#, r"C:\Program Files"),
            (r#""C:\Program Files"\x"#, r"C:\Program Files\x"),
            (r#""C:\unbalanced"#, r"C:\unbalanced"),
            ("C:/a/b", r"C:\a\b"),
            (r"C:\\a\/b\\", r"C:\a\b"),
            ("c:", r"C:\"),
            (r"C:\", r"C:\"),
            (r"C:\a\.\b\..\c", r"C:\a\c"),
            (r"C:\..\..\a", r"C:\a"),
            (r"C:\..", r"C:\"),
            (r"C:\a.\b ", r"C:\a\b"),
            (r"C:\x\photos.zip", r"C:\x\photos.zip"),
            (r"C:\100%\50% off", r"C:\100%\50% off"),
            (r"C:\Документи\снимки", r"C:\Документи\снимки"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
    }

    #[test]
    fn unc_paths() {
        for (input, path) in [
            (r"\\server\share\dir\", r"\\server\share\dir"),
            ("//server/share", r"\\server\share"),
            (r"\\server\share\", r"\\server\share"),
            (r"\\server", r"\\server"),
            (r"\\server\", r"\\server"),
            (r"\\server\share\..\..", r"\\server\share"),
            (r"\\10.0.0.1\c$", r"\\10.0.0.1\c$"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
    }

    #[test]
    fn verbatim_paths() {
        for (input, path) in [
            (r"\\?\C:\a\b", r"C:\a\b"),
            (r"\\?\c:\", r"C:\"),
            (r"\\?\C:", r"C:\"),
            ("//?/C:/a", r"C:\a"),
            (r"\\?\UNC\server\share\x", r"\\server\share\x"),
            (r"\\?\C:\a\trailing.", r"\\?\C:\a\trailing."),
            (r"\\?\C:\a\nul", r"\\?\C:\a\nul"),
            (r"\\?\C:\%TEMP%", r"C:\%TEMP%"),
            (r"\\?\Volume{1b2c}\x", r"\\?\Volume{1b2c}\x"),
            (r"\\?\Volume{1b2c}\", r"\\?\Volume{1b2c}\"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
    }

    #[test]
    fn relative_paths() {
        for (input, path) in [
            ("foo", r"C:\work\src\foo"),
            (r".\foo/bar", r"C:\work\src\foo\bar"),
            (".", r"C:\work\src"),
            ("..", r"C:\work"),
            (r"..\..\..\..", r"C:\"),
            (r"\foo", r"C:\foo"),
            ("/", r"C:\"),
            (r".\Home", r"C:\work\src\Home"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
        assert_eq!(text_in(r"\foo", r"\\srv\data\a\b"), r"\\srv\data\foo");
        assert_eq!(text_in("..", r"\\srv\data"), r"\\srv\data");
        assert_eq!(text_in("data", r"\\srv"), r"\\srv\data");
        for input in ["foo", "..", r"\foo", "~x"] {
            assert!(
                matches!(
                    Location::parse(input, None, &env),
                    Err(ParseError::Invalid(_))
                ),
                "{input}"
            );
        }
    }

    #[test]
    fn variables_and_home() {
        for (input, path) in [
            (r"%UserProfile%\Downloads", r"C:\Users\me\Downloads"),
            ("%TEMP%", r"C:\Temp"),
            (r"%SHARE%\x", r"\\srv\data\x"),
            (r"C:\%NOPE%\x", r"C:\%NOPE%\x"),
            (r"C:\50%%TEMP", r"C:\50%%TEMP"),
            (r"C:\%NOPE%NAME%", r"C:\%NOPEme"),
            ("~", r"C:\Users\me"),
            ("~/Desktop", r"C:\Users\me\Desktop"),
            ("~foo", r"C:\work\src\~foo"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
    }

    #[test]
    fn file_urls() {
        for (input, path) in [
            ("file:///C:/Program%20Files/x", r"C:\Program Files\x"),
            ("FILE:///c:/", r"C:\"),
            ("file:///C:", r"C:\"),
            ("file://localhost/C:/a", r"C:\a"),
            ("file://server/share/a%20b", r"\\server\share\a b"),
            ("file:////server/share", r"\\server\share"),
            ("file:///C:/%D0%B4%D0%B0", r"C:\да"),
            ("file:///C:/100%/%zz", r"C:\100%\%zz"),
            ("file:///C:/%25TEMP%25", r"C:\%TEMP%"),
        ] {
            assert_eq!(text(input), path, "{input}");
        }
        for input in [
            "file:",
            "file:///",
            "file:///foo",
            "file:///C:/%ff",
            "file:///C:/a%00b",
            "file://host",
        ] {
            assert_invalid(input);
        }
    }

    #[test]
    fn invalid_input() {
        for input in [
            "C:foo",
            "1:\\",
            "https://example.com",
            r"C:\a*b",
            r"C:\a?b",
            "C:\\a\tb",
            r"C:\file.txt:stream",
            r"\\",
            r"\\.\PhysicalDrive0",
            r"\\?\",
            r"C:\...",
            "|",
            "Home|x",
            r"C:\|x",
            "shell:Unknown",
        ] {
            assert_invalid(input);
        }
        for input in ["", "   ", "\"\"", "\" \"", "\""] {
            assert_eq!(parse_in(input, r"C:\"), Err(ParseError::Empty), "{input:?}");
        }
    }

    #[test]
    fn virtual_names() {
        assert_eq!(parse_in(" this pc ", r"C:\"), Ok(Location::ThisPc));
        assert_eq!(parse_in("HOME", r"C:\"), Ok(Location::Home));
        assert_eq!(
            parse_in("\"Recycle Bin\"", r"C:\"),
            Ok(Location::RecycleBin)
        );
        assert_eq!(parse_in("network", r"C:\"), Ok(Location::Network));
    }

    #[test]
    fn addresses_round_trip() {
        let archive = |zip: &str, inner: &str| Location::Archive {
            zip: zip.into(),
            inner: inner.into(),
        };
        for loc in [
            Location::Home,
            Location::ThisPc,
            Location::RecycleBin,
            Location::Network,
            folder(r"C:\"),
            folder(r"C:\a b\c"),
            folder(r"C:\100% sure"),
            folder(r"C:\%TEMP%\x"),
            folder(r"C:\~"),
            folder(r"C:\Home"),
            folder(r"C:\it's (1) [x] {y} #&"),
            folder(r"\\server"),
            folder(r"\\server\share"),
            folder(r"\\server\share\%TEMP%"),
            folder(r"\\?\C:\dots."),
            folder(r"\\?\C:\blank "),
            folder(r"\\?\UNC\server\share\con"),
            folder(r"\\?\Volume{1b2c}\x"),
            archive(r"C:\x\photos.zip", ""),
            archive(r"C:\x\photos.zip", "a/b c"),
            archive(r"C:\%TEMP%\photos.zip", "%TEMP%/x "),
            archive(r"\\s\d\p.zip", "what?/say \"hi\""),
        ] {
            let address = loc.address();
            let back = Location::parse(&address, None, &env);
            assert_eq!(back.as_ref(), Ok(&loc), "{address}");
        }
        assert_eq!(folder(r"C:\a").address(), r"C:\a");
        assert_eq!(archive(r"C:\p.zip", "a/b").address(), r"C:\p.zip|a/b");
        let search = |root: Option<&str>| Location::Search {
            root: root.map(Into::into),
            query: "q".into(),
        };
        assert_eq!(search(Some(r"C:\a")).address(), r"C:\a");
        assert_eq!(search(None).address(), "This PC");
    }

    #[test]
    fn titles_and_parents() {
        for (path, title, parent) in [
            (
                r"C:\Users\me\Downloads",
                "Downloads",
                folder(r"C:\Users\me"),
            ),
            (r"C:\Users", "Users", folder(r"C:\")),
            (r"C:\", r"C:\", Location::ThisPc),
            (r"\\srv\data\x", "x", folder(r"\\srv\data")),
            (r"\\srv\data", "data", Location::Network),
            (r"\\srv\data\", "data", Location::Network),
            (r"\\srv", "srv", Location::Network),
            (r"\\?\C:\a\b.", "b.", folder(r"C:\a")),
            (r"\\?\Volume{1}\", "Volume{1}", Location::ThisPc),
        ] {
            assert_eq!(folder(path).title(), title, "{path}");
            assert_eq!(folder(path).parent(), Some(parent), "{path}");
        }
        for loc in [
            Location::Home,
            Location::ThisPc,
            Location::RecycleBin,
            Location::Network,
        ] {
            assert_eq!(loc.parent(), None);
        }
        let zip = |inner: &str| Location::Archive {
            zip: r"C:\x\p.zip".into(),
            inner: inner.into(),
        };
        assert_eq!(zip("").title(), "p.zip");
        assert_eq!(zip("a/b").title(), "b");
        assert_eq!(zip("a/b").parent(), Some(zip("a")));
        assert_eq!(zip("a").parent(), Some(zip("")));
        assert_eq!(zip("").parent(), Some(folder(r"C:\x")));
        let search = Location::Search {
            root: Some(r"C:\x".into()),
            query: "foo".into(),
        };
        assert_eq!(search.title(), "Search: foo");
        assert_eq!(search.parent(), Some(folder(r"C:\x")));
        assert_eq!(
            Location::Search {
                root: None,
                query: "foo".into()
            }
            .parent(),
            Some(Location::ThisPc)
        );
    }

    #[test]
    fn breadcrumbs() {
        let labels = |loc: &Location| {
            loc.crumbs()
                .into_iter()
                .map(|c| c.label)
                .collect::<Vec<_>>()
        };
        let zip = Location::Archive {
            zip: r"C:\x\p.zip".into(),
            inner: "a/b".into(),
        };
        assert_eq!(labels(&zip), ["This PC", r"C:\", "x", "p.zip", "a", "b"]);
        assert_eq!(zip.crumbs().last().map(|c| c.location.clone()), Some(zip));
        assert_eq!(
            labels(&folder(r"\\srv\data\x")),
            ["Network", "srv", "data", "x"]
        );
        assert_eq!(
            folder(r"\\srv\data\x").crumbs()[1].location,
            folder(r"\\srv")
        );
        assert_eq!(labels(&folder(r"\\srv")), ["Network", "srv"]);
        assert_eq!(labels(&Location::Home), ["Home"]);
        let search = Location::Search {
            root: Some(r"C:\x".into()),
            query: "foo".into(),
        };
        assert_eq!(labels(&search), ["This PC", r"C:\", "x", "Search: foo"]);
    }

    #[test]
    fn archives_are_resolved_from_plain_paths() {
        let is_file = |p: &Path| p == Path::new(r"C:\x\p.zip");
        let zip = |inner: &str| Location::Archive {
            zip: r"C:\x\p.zip".into(),
            inner: inner.into(),
        };
        assert_eq!(folder(r"C:\x\p.zip").resolve_archive(&is_file), zip(""));
        assert_eq!(
            folder(r"C:\x\p.zip\a\b").resolve_archive(&is_file),
            zip("a/b")
        );
        assert_eq!(
            folder(r"C:\y.zip\a").resolve_archive(&is_file),
            folder(r"C:\y.zip\a")
        );
        assert_eq!(
            folder(r"C:\x\P.7Z\a").resolve_archive(&|p| p == Path::new(r"C:\x\P.7Z")),
            Location::Archive {
                zip: r"C:\x\P.7Z".into(),
                inner: "a".into(),
            }
        );
        assert!(is_archive(Path::new("a.b.zip")) && is_archive(Path::new("a.7z")));
        assert!(
            !["zip", "7z", "a.rar", "a.7z.001", "a.zipx"]
                .iter()
                .any(|n| is_archive(Path::new(n)))
        );
        assert_eq!(Location::Home.resolve_archive(&is_file), Location::Home);
    }

    #[test]
    fn path_identity() {
        let same = |a: &str, b: &str| same_path(Path::new(a), Path::new(b));
        assert!(same(r"C:\Users\Me", r"c:\users\me\"));
        assert!(same("C:/a/b", r"C:\a\b"));
        assert!(same(r"\\?\C:\a", r"C:\A"));
        assert!(same(r"\\SRV\Data\", r"\\srv\data"));
        assert!(same(r"C:\ПРОЕКТ", r"C:\проект"));
        assert!(!same("C:", r"C:\"));
        assert!(!same(r"C:\a", r"C:\ab"));
        assert!(!same(r"C:\a", r"D:\a"));

        let inside = |c: &str, a: &str| is_same_or_inside(Path::new(c), Path::new(a));
        assert!(inside(r"C:\a\b", r"C:\A"));
        assert!(inside(r"C:\a", r"C:\a\"));
        assert!(inside(r"C:\a", r"C:\"));
        assert!(inside(r"\\srv\data\x", r"\\SRV\data"));
        assert!(inside(r"\\?\C:\a\b", r"C:\a"));
        assert!(!inside(r"C:\ab", r"C:\a"));
        assert!(!inside(r"C:\a", r"C:\a\b"));
        assert!(!inside(r"C:\a\..\b", r"C:\a"));
    }

    #[cfg(windows)]
    #[test]
    fn broken_unicode_names_stay_distinct() {
        use std::os::windows::ffi::OsStringExt;
        let path = |unit: u16| {
            let mut wide: Vec<u16> = r"C:\a".encode_utf16().collect();
            wide.push(unit);
            PathBuf::from(OsString::from_wide(&wide))
        };
        assert!(same_path(&path(0xD800), &path(0xD800)));
        assert!(!same_path(&path(0xD800), &path(0xD801)));
        assert_eq!(
            Location::Folder(path(0xD800).join("x")).parent(),
            Some(Location::Folder(path(0xD800)))
        );
    }

    #[test]
    fn whatever_parses_survives_its_own_address() {
        use crate::testutil::Rng;
        let pieces = [
            "C:", "\\", "/", "\\\\", "..", ".", "a", "б в", " ", "\"", "%", "%TEMP%", "%25", "~",
            "|", ":", "\\\\?\\", "UNC\\", "srv", "x.zip", "file:", "//", "nul", "Home", "*",
            "\u{1}",
        ];
        let mut rng = Rng::new(77);
        let mut parsed = 0;
        for _ in 0..60_000 {
            let input: String = (0..1 + rng.below(7)).map(|_| rng.pick(&pieces)).collect();
            let Ok(location) = parse_in(&input, r"\\srv\data\dir") else {
                continue;
            };
            parsed += 1;
            let address = location.address();
            let again = Location::parse(&address, None, &env);
            assert_eq!(again.as_ref(), Ok(&location), "{input:?} -> {address:?}");
            assert_eq!(
                location.crumbs().last().map(|c| &c.location),
                Some(&location)
            );
            if let Some(folder) = location.folder() {
                assert!(
                    !folder
                        .components()
                        .any(|c| matches!(c, Component::ParentDir | Component::CurDir)),
                    "{input:?}"
                );
                assert_eq!(
                    folder,
                    folder.components().collect::<PathBuf>(),
                    "{input:?}"
                );
                assert!(same_path(folder, folder));
            }
        }
        assert!(parsed > 10_000, "only {parsed} inputs were valid");
    }
}
