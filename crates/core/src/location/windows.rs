use super::{Location, os_key, percent_decode, strip_prefix_ignore_case};
use crate::rename::is_reserved;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};

/// The folder meant by what was typed, which has no quotes any more; `None` if malformed.
pub(super) fn parse(
    bare: &str,
    cwd: Option<&Path>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    let slashed = bare.trim_start().replace('/', "\\");
    // Verbatim paths are taken literally: no variables, trailing blanks are significant.
    if slashed.starts_with(VERBATIM) {
        return canonical_text(&slashed).and_then(|t| clean(&t));
    }
    let bare = bare.trim();
    if let Some(url) = strip_prefix_ignore_case(bare, "file:") {
        return file_url_path(url).and_then(|t| clean(&t));
    }

    let mut text = expand_vars(bare, env).replace('/', "\\");
    if (text == "~" || text.starts_with("~\\"))
        && let Some(home) = env("USERPROFILE")
    {
        text = home.replace('/', "\\") + &text[1..];
    }
    let is_drive = text.as_bytes().get(1) == Some(&b':');
    if text.starts_with("\\\\") || is_drive {
        return canonical_text(&text).and_then(|t| clean(&t));
    }

    let mut path = cwd.and_then(Absolute::of)?;
    if text.starts_with('\\') {
        path.comps.clear();
    }
    for piece in text.split('\\').filter(|p| !p.is_empty()) {
        match typed_component(piece)? {
            "." => {}
            ".." => {
                path.comps.pop();
            }
            name => path.comps.push(name.into()),
        }
    }
    Some(path.to_path())
}

/// Where "Up" leads from a folder.
pub(super) fn parent(p: &Path) -> Option<Location> {
    let Some(mut path) = Absolute::of(p) else {
        return p
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| Location::Folder(p.into()));
    };
    if path.comps.pop().is_some() {
        return Some(Location::Folder(path.to_path()));
    }
    Some(match path.root {
        Root::Drive(_) | Root::Volume(_) => Location::ThisPc,
        Root::Server(_) | Root::Share(..) => Location::Network,
    })
}

/// Whether there is a name after the root.
pub(super) fn has_name(path: &Path) -> bool {
    Absolute::of(path).is_some_and(|p| !p.comps.is_empty())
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

pub(super) use super::os_key as name_identity;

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

pub(super) fn folder_title(path: &Path) -> String {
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
pub(super) fn share_server(path: &Path) -> Option<PathBuf> {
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
pub(super) fn literal_path(path: &Path) -> String {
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
    let text = String::from_utf8(percent_decode(&path))
        .ok()?
        .replace('/', "\\");
    let unrooted = text.trim_start_matches('\\');
    canonical_text(if split_drive(unrooted).is_some() {
        unrooted
    } else {
        &text
    })
}
