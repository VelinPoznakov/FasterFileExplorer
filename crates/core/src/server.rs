//! Addresses of servers that macOS can connect to ("Connect to server").
use crate::i18n::tr;
use std::fmt;

/// `https` is WebDAV. `http` would send the password for everybody on the way to read.
const SCHEMES: [&str; 4] = ["smb", "afp", "nfs", "https"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressError {
    Scheme,
    Password,
    Server,
}

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Scheme => tr("The address has to begin with smb://, afp://, nfs:// or https://."),
            Self::Password => {
                tr("Leave out the password. macOS asks for it itself when it connects.")
            }
            Self::Server => tr("The name of the server is missing or not valid."),
        })
    }
}

/// The address in the form that the system expects. What the user has typed is not repeated in any error: it may contain a
/// password.
pub fn address(typed: &str) -> Result<String, AddressError> {
    let typed = typed.trim();
    let (scheme, rest) = typed.split_once("://").ok_or_else(|| {
        // "name:password@server"
        if has_password(typed) {
            AddressError::Password
        } else {
            AddressError::Scheme
        }
    })?;
    let scheme = scheme.to_ascii_lowercase();
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    // A slash in a name or password ends the server for everybody who reads the address, and the rest of the password would be
    // taken for a folder. So a colon in front of any "@" is refused, wherever the slashes are. Only behind the port of a web
    // server an "@" is common. A folder that is really called like that can be written with "%40".
    let password = if scheme == "https" {
        has_password(authority) || has_password(path)
    } else {
        has_password(rest)
    };
    if password {
        return Err(AddressError::Password);
    }
    if !SCHEMES.contains(&scheme.as_str()) {
        return Err(AddressError::Scheme);
    }
    let (user, server) = match authority.rsplit_once('@') {
        Some((user, server)) => (Some(user), server),
        None => (None, authority),
    };
    let (host, port) = split_port(server).ok_or(AddressError::Server)?;
    let mut out = format!("{scheme}://");
    if let Some(user) = user.filter(|u| !u.is_empty()) {
        encode(user, ";!$&'()*+,=", &mut out);
        out.push('@');
    }
    if host.starts_with('[') {
        out.push_str(host);
    } else {
        encode(host, "", &mut out);
    }
    out.push_str(port);
    // A "#" or "?" is a part of the name of a folder: nothing else makes sense there.
    encode(path, "/@:;!$&'()*+,=", &mut out);
    Ok(out)
}

/// "name:password@", also with a colon in disguise.
fn has_password(authority: &str) -> bool {
    authority.rsplit_once('@').is_some_and(|(user, _)| {
        let user = user.to_ascii_lowercase();
        user.contains(':') || user.contains("%3a")
    })
}

/// The server and ":port" (or ""), if both are valid.
fn split_port(server: &str) -> Option<(&str, &str)> {
    let end = match server.strip_prefix('[') {
        Some(rest) => rest.find(']')? + 2,
        None => server.find(':').unwrap_or(server.len()),
    };
    let (host, port) = server.split_at(end);
    let number = port.strip_prefix(':');
    let port_fits = match number {
        Some(n) => n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u16>().is_ok_and(|n| n > 0),
        None => port.is_empty(),
    };
    let host_fits = match host.strip_prefix('[') {
        // IPv6.
        Some(inner) => inner
            .trim_end_matches(']')
            .parse::<std::net::Ipv6Addr>()
            .is_ok(),
        None => is_name(host),
    };
    (port_fits && host_fits).then_some((host, port))
}

/// Computers can be called "Anna's Mac" in the local network, also with "%20" for the space.
fn is_name(host: &str) -> bool {
    let bytes = decode(host);
    let fits = |b: &u8| b.is_ascii_alphanumeric() || b"-._~ '()".contains(b) || *b >= 0x80;
    !host.is_empty() && !host.starts_with(['-', '.']) && bytes.iter().all(fits)
}

/// The byte that "%xx" at the beginning stands for.
fn escaped(text: &[u8]) -> Option<u8> {
    let [b'%', a, b, ..] = text else { return None };
    let digit = |c: &u8| char::from(*c).to_digit(16);
    u8::try_from(digit(a)? * 16 + digit(b)?).ok()
}

fn decode(text: &str) -> Vec<u8> {
    let mut rest = text.as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    while let Some(&first) = rest.first() {
        let byte = escaped(rest);
        out.push(byte.unwrap_or(first));
        rest = &rest[if byte.is_some() { 3 } else { 1 }..];
    }
    out
}

/// Everything but letters, digits and `keep` as "%xx". What is written like that already stays.
fn encode(text: &str, keep: &str, out: &mut String) {
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let plain =
            b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.as_bytes().contains(&b);
        if plain || escaped(&bytes[i..]).is_some() {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn good_addresses() {
        for (typed, expected) in [
            ("smb://server/share", "smb://server/share"),
            ("  SMB://Server.local ", "smb://Server.local"),
            ("smb://", ""),
            (
                "afp://anna@10.0.0.5/Музика",
                "afp://anna@10.0.0.5/%D0%9C%D1%83%D0%B7%D0%B8%D0%BA%D0%B0",
            ),
            (
                "nfs://server:2049/export/a b",
                "nfs://server:2049/export/a%20b",
            ),
            ("smb://WORK;anna@server/x", "smb://WORK;anna@server/x"),
            (
                "smb://anna@firm.com@server/x",
                "smb://anna%40firm.com@server/x",
            ),
            ("smb://WORK\\anna@server/x", "smb://WORK%5Canna@server/x"),
            ("smb://@server/x", "smb://server/x"),
            (
                "smb://server/C#/50% off?/a%20b",
                "smb://server/C%23/50%25%20off%3F/a%20b",
            ),
            (
                "smb://Anna's Mac._smb._tcp.local/",
                "smb://Anna%27s%20Mac._smb._tcp.local/",
            ),
            ("smb://[fe80::1]:445/x", "smb://[fe80::1]:445/x"),
            (
                "https://cloud.example.com:8443/dav/files/a@b.com/",
                "https://cloud.example.com:8443/dav/files/a@b.com/",
            ),
        ] {
            let expected = match expected {
                "" => Err(AddressError::Server),
                e => Ok(e.to_owned()),
            };
            assert_eq!(address(typed), expected, "{typed}");
        }
    }

    #[test]
    fn only_these_kinds_of_servers() {
        for typed in [
            "",
            "server",
            "server/share",
            "\\\\server\\share",
            "http://server/dav",
            "ftp://server",
            "file:///etc/passwd",
            "file://server/x",
            "javascript://server/x",
            "ssh://server",
            "vnc://server",
            "x-apple.systempreferences://x",
            "smb:/server",
            "://server",
            "smb ://server",
            "-a smb://server",
        ] {
            assert_eq!(address(typed), Err(AddressError::Scheme), "{typed}");
        }
    }

    #[test]
    fn passwords_are_refused_and_never_repeated() {
        for typed in [
            "smb://anna:secret@server/share",
            "SMB://anna:secret@server",
            "smb://WORK;anna:secret@server",
            "smb://anna:se@cret@server",
            "smb://anna:se#cret?@server",
            "smb://anna%3Asecret@server",
            "smb://anna%3asecret@server",
            "smb://:secret@server",
            "smb://anna:@server",
            "https://anna:secret@server/dav",
            // Also where the kind is wrong or missing.
            "ftp://anna:secret@server",
            "anna:secret@server/share",
            // With a slash in the name or in the password.
            "smb://WORK/anna:secret@server/share",
            "https://WORK/anna:secret@server/dav",
            "smb://anna:123/secret@server/share",
            "smb://anna:secret/secret@server",
            "smb://WORK/anna%3Asecret@server",
            "https://WORK/anna:secret/secret@server/dav",
            "afp://WORK/anna:secret@server",
            "nfs://anna:123/a/secret@server",
        ] {
            let error = address(typed).unwrap_err();
            assert_eq!(error, AddressError::Password, "{typed}");
            assert!(!error.to_string().contains("secret"));
        }
        // Folders with these signs.
        for typed in [
            "smb://server/a@b.com/c:d",
            "smb://server:445/a%40b",
            "https://server:8443/a@b/c:d",
        ] {
            assert_eq!(address(typed).as_deref(), Ok(typed));
        }
    }

    #[test]
    fn bad_servers() {
        for typed in [
            "smb:///share",
            "smb://anna@/share",
            "smb://server:/x",
            "smb://server:0",
            "smb://server:99999",
            "smb://server:+1",
            "smb://server:44a/x",
            "smb://-oProxy/x",
            "smb://..",
            "smb://a\\b/x",
            "smb://a?b",
            "smb://a#b",
            "smb://good%40evil/x",
            "smb://good%2Fevil/x",
            "smb://a%00b/x",
            "smb://a%0Ab/x",
            "smb://a\nb/x",
            "smb://100%/x",
            "smb://[::1/x",
            "smb://[nonsense]/x",
            "smb://[::1]x/x",
        ] {
            assert_eq!(address(typed), Err(AddressError::Server), "{typed:?}");
        }
    }

    #[test]
    fn nothing_typed_can_break_it() {
        for typed in [
            "%",
            "://",
            "smb://%",
            "smb://%e",
            "smb://é%é/é%é",
            "smb://[",
            "smb://[]",
            "@:@",
        ] {
            if let Ok(address) = address(typed) {
                assert!(address.is_ascii(), "{typed}: {address}");
            }
        }
    }
}
