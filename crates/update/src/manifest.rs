//! The signed description of the newest version. The signature is checked over the raw text before any of it is interpreted.
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Largest envelope that is read, in bytes.
pub const MAX_ENVELOPE: u64 = 64 * 1024;
/// Largest program that is downloaded, in bytes.
pub const MAX_PROGRAM: u64 = 64 * 1024 * 1024;
pub const MAX_NOTES: usize = 3;
pub const MAX_NOTE_CHARS: usize = 200;

/// Precedes the signed text, so that a signature can never be taken for one of something else made with the same key.
const CONTEXT: &[u8] = b"FasterFileExplorer update v1\n";

/// Three numbers. Suffixes such as "-beta" exist only in the names of releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version(pub u32, pub u32, pub u32);

impl FromStr for Version {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        let number = |part: Option<&str>| {
            part.filter(|p| p.bytes().all(|b| b.is_ascii_digit()))
                .filter(|p| *p == "0" || !p.starts_with('0'))
                .and_then(|p| p.parse::<u32>().ok())
                .ok_or(Error::Content("version"))
        };
        let mut parts = text.split('.');
        let version = Self(
            number(parts.next())?,
            number(parts.next())?,
            number(parts.next())?,
        );
        match parts.next() {
            None => Ok(version),
            Some(_) => Err(Error::Content("version")),
        }
    }
}

impl TryFrom<String> for Version {
    type Error = Error;
    fn try_from(text: String) -> Result<Self, Error> {
        text.parse()
    }
}

impl From<Version> for String {
    fn from(version: Version) -> Self {
        version.to_string()
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not an envelope at all, or too large.
    Envelope,
    /// No signature of a key we know fits the text.
    Signature,
    /// Correctly signed, but this field is not acceptable.
    Content(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Envelope => f.write_str("the update information cannot be read"),
            Self::Signature => f.write_str("the signature of the update information is not valid"),
            Self::Content(field) => write!(f, "the update information has an invalid {field}"),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Debug)]
pub struct PublicKey {
    id: String,
    key: VerifyingKey,
}

impl PublicKey {
    /// `None` for anything that is not a sound Ed25519 key.
    pub fn new(id: &str, base64: &str) -> Option<Self> {
        let bytes: [u8; 32] = STANDARD.decode(base64).ok()?.try_into().ok()?;
        let key = VerifyingKey::from_bytes(&bytes).ok()?;
        (!key.is_weak()).then(|| Self {
            id: id.to_owned(),
            key,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct Envelope {
    pub payload: String,
    pub signatures: Vec<Signed>,
}

#[derive(Serialize, Deserialize)]
pub struct Signed {
    pub key: String,
    /// Base64.
    pub sig: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Grows with every published manifest, so that an old one cannot be played back.
    pub serial: u64,
    pub version: Version,
    /// Older programs cannot update themselves to this version.
    pub min_version: Version,
    pub url: String,
    pub size: u64,
    /// 64 lower-case hexadecimal digits.
    pub sha256: String,
    #[serde(default)]
    pub notes: Vec<String>,
    /// When it was signed, in seconds since 1970. Decides nothing, because clocks can be wrong; only shown when it is old.
    #[serde(default)]
    pub signed: u64,
}

impl Manifest {
    /// `downloads` is the only place below which programs are accepted.
    pub fn validate(&self, downloads: &str) -> Result<(), Error> {
        let Some(rest) = self.url.strip_prefix(downloads) else {
            return Err(Error::Content("address"));
        };
        // Exactly "<tag>/<file>" in harmless characters: no way out of the folder, no query, no escapes.
        let plain = |part: &str| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        };
        match rest.split_once('/') {
            Some((tag, file)) if rest.len() <= 200 && plain(tag) && plain(file) => {}
            _ => return Err(Error::Content("address")),
        }
        if self.size == 0 || self.size > MAX_PROGRAM {
            return Err(Error::Content("size"));
        }
        let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        if self.sha256.len() != 64 || !self.sha256.bytes().all(hex) {
            return Err(Error::Content("checksum"));
        }
        Ok(())
    }

    /// What may be shown to the user, however careless the publisher was.
    fn tidy_notes(&mut self) {
        self.notes.truncate(MAX_NOTES);
        for note in &mut self.notes {
            *note = note
                .chars()
                .filter(|c| !c.is_control() && !matches!(c, '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                .take(MAX_NOTE_CHARS)
                .collect::<String>()
                .trim()
                .to_owned();
        }
        self.notes.retain(|n| !n.is_empty());
    }
}

/// The text that is signed.
pub fn message(payload: &str) -> Vec<u8> {
    [CONTEXT, payload.as_bytes()].concat()
}

/// Check the signature, and only then look at the content.
pub fn verify(envelope: &[u8], keys: &[PublicKey], downloads: &str) -> Result<Manifest, Error> {
    if envelope.len() as u64 > MAX_ENVELOPE {
        return Err(Error::Envelope);
    }
    let envelope: Envelope = serde_json::from_slice(envelope).map_err(|_| Error::Envelope)?;
    let message = message(&envelope.payload);
    let genuine = envelope.signatures.iter().take(8).any(|signed| {
        let Some(signature) = STANDARD
            .decode(&signed.sig)
            .ok()
            .and_then(|bytes| Signature::from_slice(&bytes).ok())
        else {
            return false;
        };
        keys.iter()
            .filter(|k| k.id == signed.key)
            .any(|k| k.key.verify_strict(&message, &signature).is_ok())
    });
    if !genuine {
        return Err(Error::Signature);
    }
    let mut manifest: Manifest =
        serde_json::from_str(&envelope.payload).map_err(|_| Error::Content("format"))?;
    manifest.validate(downloads)?;
    manifest.tidy_notes();
    Ok(manifest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    UpToDate,
    /// Older than something we have already seen from the publisher.
    Replayed,
    /// Did not start on this PC.
    Refused,
    /// Newer, but this program is too old to change over by itself.
    ByHand,
    Offer,
}

/// `highest`: largest serial seen so far. The time plays no part, so a wrong clock cannot block anything.
pub fn decide(manifest: &Manifest, own: Version, highest: u64, refused: &[Version]) -> Decision {
    if manifest.serial < highest {
        Decision::Replayed
    } else if manifest.version <= own {
        Decision::UpToDate
    } else if refused.contains(&manifest.version) {
        Decision::Refused
    } else if own < manifest.min_version {
        Decision::ByHand
    } else {
        Decision::Offer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{DOWNLOADS, Signer, manifest};

    #[test]
    fn versions() {
        assert_eq!("0.2.10".parse(), Ok(Version(0, 2, 10)));
        assert!(Version(0, 2, 10) > Version(0, 2, 9));
        assert_eq!(Version(1, 0, 3).to_string(), "1.0.3");
        for bad in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.3-beta",
            "v1.2.3",
            "1.2.+3",
            "1.02.3",
            " 1.2.3",
            "1.2.4294967296",
            "1..3",
        ] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
    }

    #[test]
    fn genuine_envelope() {
        let signer = Signer::new("a", 1);
        let wanted = manifest(5, "0.3.0", b"program");
        let bytes = signer.seal(&wanted);
        assert_eq!(verify(&bytes, &[signer.public()], DOWNLOADS), Ok(wanted));
    }

    #[test]
    fn either_key_is_enough() {
        let (a, b) = (Signer::new("a", 1), Signer::new("b", 2));
        let bytes = b.seal(&manifest(5, "0.3.0", b"x"));
        assert!(verify(&bytes, &[a.public(), b.public()], DOWNLOADS).is_ok());
        assert_eq!(
            verify(&bytes, &[a.public()], DOWNLOADS),
            Err(Error::Signature)
        );
        assert_eq!(verify(&bytes, &[], DOWNLOADS), Err(Error::Signature));
    }

    #[test]
    fn forgeries() {
        let signer = Signer::new("a", 1);
        let keys = [signer.public()];
        let good = signer.seal(&manifest(5, "0.3.0", b"program"));
        let edit = |f: &dyn Fn(&mut Envelope)| {
            let mut e: Envelope = serde_json::from_slice(&good).unwrap();
            f(&mut e);
            verify(&serde_json::to_vec(&e).unwrap(), &keys, DOWNLOADS)
        };
        assert!(edit(&|_| ()).is_ok());
        assert_eq!(
            edit(&|e| e.payload = e.payload.replace("0.3.0", "0.4.0")),
            Err(Error::Signature)
        );
        assert_eq!(edit(&|e| e.payload.push(' ')), Err(Error::Signature));
        assert_eq!(edit(&|e| e.signatures.clear()), Err(Error::Signature));
        assert_eq!(
            edit(&|e| e.signatures[0].key = "b".into()),
            Err(Error::Signature)
        );
        assert_eq!(
            edit(&|e| e.signatures[0].sig = STANDARD.encode([0u8; 64])),
            Err(Error::Signature)
        );
        assert_eq!(
            edit(&|e| e.signatures[0].sig = "?".into()),
            Err(Error::Signature)
        );
        // Another key under the same name.
        let other = Signer::new("a", 9).seal(&manifest(5, "0.3.0", b"program"));
        assert_eq!(verify(&other, &keys, DOWNLOADS), Err(Error::Signature));
        // A signature of the same key over the bare text, without our context.
        let bare = signer.seal_without_context(&manifest(5, "0.3.0", b"program"));
        assert_eq!(verify(&bare, &keys, DOWNLOADS), Err(Error::Signature));
        for junk in [
            &b""[..],
            b"{}",
            b"[]",
            b"null",
            b"\xff\xfe",
            b"<!DOCTYPE html>",
        ] {
            assert_eq!(verify(junk, &keys, DOWNLOADS), Err(Error::Envelope));
        }
        let mut long = good.clone();
        long.resize(MAX_ENVELOPE as usize + 1, b' ');
        assert_eq!(verify(&long, &keys, DOWNLOADS), Err(Error::Envelope));
        long.pop();
        assert!(verify(&long, &keys, DOWNLOADS).is_ok());
    }

    /// Two ways to read one text must not exist: neither around the signature nor in what is signed.
    #[test]
    fn ambiguous_texts() {
        let signer = Signer::new("a", 1);
        let keys = [signer.public()];
        let good = String::from_utf8(signer.seal(&manifest(5, "0.3.0", b"program"))).unwrap();
        let envelope: Envelope = serde_json::from_str(&good).unwrap();
        let payload = serde_json::to_string(&envelope.payload).unwrap();
        let sig = &envelope.signatures[0].sig;
        let around = |signatures: &str| {
            let text = format!(r#"{{"payload":{payload},"signatures":[{signatures}]}}"#);
            verify(text.as_bytes(), &keys, DOWNLOADS)
        };
        let signed = |sig: &str| format!(r#"{{"key":"a","sig":"{sig}"}}"#);
        assert!(around(&signed(sig)).is_ok());
        assert_eq!(
            around(&signed(sig.trim_end_matches('='))),
            Err(Error::Signature)
        );
        assert_eq!(around(&signed(&format!("{sig}\\n"))), Err(Error::Signature));
        let junk = format!("{},", signed("AA=="));
        assert!(around(&(junk.repeat(7) + &signed(sig))).is_ok());
        assert_eq!(
            around(&(junk.repeat(8) + &signed(sig))),
            Err(Error::Signature)
        );
        for text in [
            format!(r#"{{"payload":"evil",{}"#, &good[1..]),
            format!(r#"{},"payload":"evil"}}"#, &good[..good.len() - 1]),
            format!("{good}{{}}"),
            format!("\u{feff}{good}"),
            format!(r#"{{"payload":"x","signatures":{}"#, "[".repeat(60_000)),
        ] {
            let got = verify(text.as_bytes(), &keys, DOWNLOADS);
            assert_eq!(got, Err(Error::Envelope));
        }
        let p = &envelope.payload;
        for text in [
            format!(r#"{{"serial":9,{}"#, &p[1..]),
            p.replace("\"serial\":5", "\"serial\":18446744073709551616"),
            p.replace("\"serial\":5", "\"serial\":-1"),
            p.replace("\"serial\":5", "\"serial\":5.0"),
            p.replace("0.3.0", "0.\u{ff13}.0"),
            format!("{p} x"),
        ] {
            assert_ne!(&text, p);
            let got = verify(&signer.seal_text(&text), &keys, DOWNLOADS);
            assert_eq!(got, Err(Error::Content("format")), "{text}");
        }
    }

    #[test]
    fn only_acceptable_content() {
        let signer = Signer::new("a", 1);
        let check = |f: &dyn Fn(&mut Manifest)| {
            let mut m = manifest(5, "0.3.0", b"program");
            f(&mut m);
            verify(&signer.seal(&m), &[signer.public()], DOWNLOADS)
        };
        for url in [
            "http://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v1/a.exe",
            "https://github.com/Somebody/FasterFileExplorer/releases/download/v1/a.exe",
            "https://github.com.evil.example/VelinPoznakov/FasterFileExplorer/releases/download/v1/a.exe",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/../a.exe",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v1/../a.exe",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v1/%2e%2e",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v1/a.exe?x=1",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/v1\\a.exe",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download/a.exe",
            "https://github.com/VelinPoznakov/FasterFileExplorer/releases/download//a.exe",
        ] {
            let got = check(&|m| m.url = url.into());
            assert_eq!(got, Err(Error::Content("address")), "{url}");
        }
        assert_eq!(check(&|m| m.size = 0), Err(Error::Content("size")));
        assert_eq!(
            check(&|m| m.size = MAX_PROGRAM + 1),
            Err(Error::Content("size"))
        );
        assert_eq!(
            check(&|m| m.sha256.make_ascii_uppercase()),
            Err(Error::Content("checksum"))
        );
        assert_eq!(
            check(&|m| m.sha256.truncate(63)),
            Err(Error::Content("checksum"))
        );
        let notes = check(&|m| {
            m.notes = vec![
                "a\u{202e}b\nc".into(),
                "x".repeat(999),
                " ".into(),
                "d".into(),
            ]
        })
        .unwrap()
        .notes;
        assert_eq!(notes, ["abc".to_owned(), "x".repeat(MAX_NOTE_CHARS)]);
    }

    #[test]
    fn decisions() {
        let m = manifest(5, "0.3.0", b"");
        let own = Version(0, 2, 0);
        assert_eq!(decide(&m, own, 0, &[]), Decision::Offer);
        assert_eq!(decide(&m, own, 5, &[]), Decision::Offer);
        assert_eq!(decide(&m, own, 6, &[]), Decision::Replayed);
        assert_eq!(decide(&m, Version(0, 3, 0), 0, &[]), Decision::UpToDate);
        assert_eq!(decide(&m, Version(1, 0, 0), 0, &[]), Decision::UpToDate);
        assert_eq!(decide(&m, own, 0, &[m.version]), Decision::Refused);
        assert_eq!(decide(&m, Version(0, 1, 0), 0, &[]), Decision::ByHand);
    }
}
