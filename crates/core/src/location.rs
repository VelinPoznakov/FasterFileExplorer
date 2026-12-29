use crate::i18n::{tr, trf};
use crate::rename::is_reserved;
use crate::text;
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};

/// Anything a pane can display.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Location {
    Home,
    ThisPc,
    RecycleBin,
    Network,
    Folder(PathBuf),
    /// Inside a .zip: `inner` uses '/' separators, "" is the archive root.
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
        let slashed = bare.trim_start().replace('/', "\\");
        // Verbatim paths are taken literally: no variables, trailing blanks are significant.
        if slashed.starts_with(VERBATIM) {
            return canonical_text(&slashed)
                .and_then(|t| clean(&t))
                .map(Self::Folder)
                .ok_or_else(invalid);
        }
        let bare = bare.trim();
        if let Some(url) = strip_prefix_ignore_case(bare, "file:") {
            return file_url_path(url)
                .and_then(|t| clean(&t))
                .map(Self::Folder)
                .ok_or_else(invalid);
        }
        if let Some(virt) = virtual_name(bare) {
            return Ok(virt);
        }

        let mut text = expand_vars(bare, env).replace('/', "\\");
        if (text == "~" || text.starts_with("~\\"))
            && let Some(home) = env("USERPROFILE")
        {
            text = home.replace('/', "\\") + &text[1..];
        }
        let is_drive = text.as_bytes().get(1) == Some(&b':');
        if text.starts_with("\\\\") || is_drive {
            return canonical_text(&text)
                .and_then(|t| clean(&t))
                .map(Self::Folder)
                .ok_or_else(invalid);
        }

        let mut path = cwd.and_then(Absolute::of).ok_or_else(invalid)?;
        if text.starts_with('\\') {
            path.comps.clear();
        }
        for piece in text.split('\\').filter(|p| !p.is_empty()) {
            match typed_component(piece).ok_or_else(invalid)? {
                "." => {}
                ".." => {
                    path.comps.pop();
                }
                name => path.comps.push(name.into()),
            }
        }
        Ok(Self::Folder(path.to_path()))
    }

    /// Short name for tabs ("Downloads", "C:\\", "This PC", "photos.zip", "Search: foo").
    pub fn title(&self) -> String {
        match self {
            Self::Home => tr("Home").into(),
            Self::ThisPc => tr("This PC").into(),
            Self::RecycleBin => tr("Recycle Bin").into(),
            Self::Network => tr("Network").into(),
            Self::Folder(p) => folder_title(p),
            Self::Archive { zip, inner } => match inner.trim_end_matches('/').rsplit('/').next() {
                Some(last) if !last.is_empty() => last.to_owned(),
                _ => folder_title(zip),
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
            Self::Folder(p) => literal_path(p),
            Self::Archive { zip, inner } => format!("{}|{inner}", literal_path(zip)),
            Self::Search {
                root: Some(root), ..
            } => literal_path(root),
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
            Self::Folder(p) => {
                let Some(mut path) = Absolute::of(p) else {
                    return p
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(|p| Self::Folder(p.into()));
                };
                if path.comps.pop().is_some() {
                    return Some(Self::Folder(path.to_path()));
                }
                Some(match path.root {
                    Root::Drive(_) | Root::Volume(_) => Self::ThisPc,
                    Root::Server(_) | Root::Share(..) => Self::Network,
                })
            }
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
            let server = location.folder().and_then(share_server).map(Self::Folder);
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

    /// Turn a path that leads into a .zip *file* (`C:\x.zip`, `C:\x.zip\inner`) into the matching `Archive`.
    /// `is_file` is only asked about path prefixes ending in ".zip". May touch the disk: call it on a worker.
    pub fn resolve_archive(self, is_file: &dyn Fn(&Path) -> bool) -> Self {
        let Self::Folder(path) = &self else {
            return self;
        };
        for zip in path.ancestors() {
            if zip
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
                && is_file(zip)
            {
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
        self.folder()
            .and_then(Absolute::of)
            .is_some_and(|p| !p.comps.is_empty())
    }
}

/// Case-insensitive Windows path equality ignoring a trailing separator (roots keep theirs).
pub fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str() == b.as_os_str() || identity(a) == identity(b)
}

/// True when `child` is `ancestor` itself or lies below it (case-insensitive, component-wise).
pub fn is_same_or_inside(child: &Path, ancestor: &Path) -> bool {
    identity(child).starts_with(&identity(ancestor))
}

/// Components of a path, folded so that equal vectors mean the same path to Windows.
pub(crate) fn identity(path: &Path) -> Vec<Vec<u8>> {
    let Some(abs) = Absolute::of(path) else {
        return path.components().map(|c| os_key(c.as_os_str())).collect();
    };
    let mut key = match &abs.root {
        Root::Drive(d) => vec![format!("{d}:\\").into_bytes()],
        Root::Server(server) => vec![prefixed_key("\\\\", server)],
        Root::Share(server, share) => vec![prefixed_key("\\\\", server), os_key(share)],
        Root::Volume(name) => vec![prefixed_key(VERBATIM, name)],
    };
    key.extend(abs.comps.iter().map(|c| os_key(c)));
    key
}

/// Lower-cased text form of a path, without trailing separator: the key for per-folder settings.
pub(crate) fn storage_key(path: &Path) -> String {
    let clean = Absolute::of(path).map(|p| p.to_path());
    clean
        .as_deref()
        .unwrap_or(path)
        .to_string_lossy()
        .to_lowercase()
}

fn prefixed_key(prefix: &str, name: &OsStr) -> Vec<u8> {
    let mut key = prefix.as_bytes().to_vec();
    key.extend(os_key(name));
    key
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

const VERBATIM: &str = r"\\?\";

#[derive(Clone, Debug)]
enum Root {
    Drive(char),
    Server(OsString),
    Share(OsString, OsString),
    /// `\\?\Volume{...}` and similar.
    Volume(OsString),
}

/// An absolute path taken apart; `.` and `..` are already resolved.
#[derive(Clone, Debug)]
struct Absolute {
    root: Root,
    comps: Vec<OsString>,
}

impl Absolute {
    /// `None` for relative paths (including `C:` and `C:foo`) and device paths.
    fn of(path: &Path) -> Option<Self> {
        let mut parts = path.components().peekable();
        let root = match parts.peek()? {
            Component::Prefix(prefix) => {
                let root = match prefix.kind() {
                    Prefix::Disk(d) if path.has_root() => Root::Drive(drive_letter(d)),
                    Prefix::VerbatimDisk(d) => Root::Drive(drive_letter(d)),
                    Prefix::UNC(server, share) => Root::Share(server.into(), share.into()),
                    Prefix::VerbatimUNC(server, share) if !share.is_empty() => {
                        Root::Share(server.into(), share.into())
                    }
                    Prefix::VerbatimUNC(server, _) => Root::Server(server.into()),
                    Prefix::Verbatim(name) => Root::Volume(name.into()),
                    Prefix::Disk(_) | Prefix::DeviceNS(_) => return None,
                };
                parts.next();
                root
            }
            // std does not treat a lone `\\server` as a prefix.
            Component::RootDir if path.as_os_str().as_encoded_bytes().starts_with(b"\\\\") => {
                parts.next();
                match (parts.next(), parts.next()) {
                    (Some(Component::Normal(server)), None) => Root::Server(server.into()),
                    _ => return None,
                }
            }
            _ => return None,
        };
        let mut comps = Vec::new();
        for part in parts {
            match part {
                Component::Normal(name) => comps.push(name.to_owned()),
                Component::ParentDir => {
                    comps.pop();
                }
                Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            }
        }
        Some(Self { root, comps })
    }

    /// With the `\\?\` prefix where the path would mean something else without it, and only there.
    fn to_path(&self) -> PathBuf {
        self.compose(self.is_fragile())
    }

    /// Win32 would silently rewrite this path unless it is marked verbatim.
    fn is_fragile(&self) -> bool {
        self.comps.iter().any(|c| {
            matches!(c.as_encoded_bytes().last(), Some(b'.' | b' '))
                || c.to_str().is_some_and(is_reserved)
        })
    }

    fn compose(&self, verbatim: bool) -> PathBuf {
        let mut out = OsString::new();
        match &self.root {
            Root::Drive(d) => {
                out.push(if verbatim { VERBATIM } else { "" });
                out.push(format!("{d}:\\"));
            }
            Root::Server(server) => {
                out.push(if verbatim { r"\\?\UNC\" } else { "\\\\" });
                out.push(server);
            }
            Root::Share(server, share) => {
                out.push(if verbatim { r"\\?\UNC\" } else { "\\\\" });
                out.push(server);
                out.push("\\");
                out.push(share);
            }
            Root::Volume(name) => {
                out.push(VERBATIM);
                out.push(name);
                out.push("\\");
            }
        }
        for comp in &self.comps {
            if out.as_encoded_bytes().last() != Some(&b'\\') {
                out.push("\\");
            }
            out.push(comp);
        }
        out.into()
    }
}

fn drive_letter(d: u8) -> char {
    char::from(d.to_ascii_uppercase())
}

fn clean(text: &str) -> Option<PathBuf> {
    Absolute::of(Path::new(text)).map(|p| p.to_path())
}

fn folder_title(path: &Path) -> String {
    let Some(abs) = Absolute::of(path) else {
        return path.to_string_lossy().into_owned();
    };
    match (abs.comps.last(), &abs.root) {
        (Some(name), _) => name.to_string_lossy().into_owned(),
        (None, Root::Drive(d)) => format!("{d}:\\"),
        (None, Root::Server(name) | Root::Share(_, name) | Root::Volume(name)) => {
            name.to_string_lossy().into_owned()
        }
    }
}

/// `\\server` when `path` is exactly `\\server\share`.
fn share_server(path: &Path) -> Option<PathBuf> {
    match Absolute::of(path)? {
        Absolute {
            root: Root::Share(server, _),
            comps,
            ..
        } if comps.is_empty() => Some(
            Absolute {
                root: Root::Server(server),
                comps,
            }
            .to_path(),
        ),
        _ => None,
    }
}

/// Text that `parse` maps back to exactly this path.
fn literal_path(path: &Path) -> String {
    let Some(abs) = Absolute::of(path) else {
        return path.to_string_lossy().into_owned();
    };
    let plain = abs.compose(false).to_string_lossy().into_owned();
    let has_variable = plain.bytes().filter(|&b| b == b'%').count() >= 2;
    if has_variable || abs.is_fragile() {
        abs.compose(true).to_string_lossy().into_owned()
    } else {
        plain
    }
}

/// Validate a typed component. Win32 drops trailing dots and blanks, so do the same to show the real name.
fn typed_component(piece: &str) -> Option<&str> {
    if matches!(piece, "." | "..") {
        return Some(piece);
    }
    let name = piece.trim_end_matches(['.', ' ']);
    (!name.is_empty() && is_legal(name)).then_some(name)
}

fn is_legal(name: &str) -> bool {
    !name.contains(|c: char| c.is_control() || r#"<>:"|?*"#.contains(c))
}

/// Bring an absolute path with '\' separators into the one spelling `Absolute::of` understands; `None` if malformed.
fn canonical_text(text: &str) -> Option<String> {
    let verbatim = text.strip_prefix(VERBATIM);
    let prefix = if verbatim.is_some() { VERBATIM } else { "" };
    let component = |piece: &str| match verbatim {
        Some(_) => is_legal(piece).then(|| piece.to_owned()),
        None => typed_component(piece).map(str::to_owned),
    };
    let split = |rest: &str| -> Option<Vec<String>> {
        rest.split('\\')
            .filter(|p| !p.is_empty())
            .map(component)
            .collect()
    };

    if let Some((drive, rest)) = split_drive(verbatim.unwrap_or(text)) {
        return Some(format!("{prefix}{drive}:\\{}", split(rest)?.join("\\")));
    }
    let (head, pieces) = match verbatim {
        Some(rest) => {
            let mut pieces = split(rest)?;
            if pieces.first()?.eq_ignore_ascii_case("UNC") {
                pieces.remove(0);
                (r"\\?\UNC\", pieces)
            } else {
                // A volume name; nothing further to check.
                return Some(format!("{VERBATIM}{}", pieces.join("\\")));
            }
        }
        None => ("\\\\", split(text.strip_prefix("\\\\")?)?),
    };
    // Server and share are names of their own right, not folders one could leave with "..".
    let is_name = |p: &String| !matches!(p.as_str(), "." | "..") && typed_component(p) == Some(p);
    (!pieces.is_empty() && pieces.iter().take(2).all(is_name))
        .then(|| head.to_owned() + &pieces.join("\\"))
}

/// `C:` or `C:\...`; not `C:foo`, which depends on a hidden per-drive state.
fn split_drive(text: &str) -> Option<(char, &str)> {
    let drive = text.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = text[1..].strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with('\\')).then_some((drive.to_ascii_uppercase(), rest))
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

fn expand_vars(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else { break };
        out.push_str(&rest[..start]);
        match Some(&after[..end]).filter(|n| !n.is_empty()).and_then(env) {
            Some(value) => {
                out.push_str(&value);
                rest = &after[end + 1..];
            }
            // The second '%' may open the next variable.
            None => {
                out.push('%');
                out.push_str(&after[..end]);
                rest = &after[end..];
            }
        }
    }
    out + rest
}

/// Canonical path text for what follows "file:".
fn file_url_path(url: &str) -> Option<String> {
    let url = url.replace('\\', "/");
    let path = match url.strip_prefix("//") {
        Some(rest) => {
            let (host, path) = rest.split_at(rest.find('/')?);
            if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
                path.to_owned()
            } else {
                format!("//{host}{path}")
            }
        }
        None => url,
    };
    let text = percent_decode(&path)?.replace('/', "\\");
    let unrooted = text.trim_start_matches('\\');
    canonical_text(if split_drive(unrooted).is_some() {
        unrooted
    } else {
        &text
    })
}

/// Malformed escapes stay as they are; `None` if the result is not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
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
    String::from_utf8(out).ok()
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

#[cfg(test)]
mod tests {
    use super::*;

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
