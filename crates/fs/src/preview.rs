use crate::list;
use crate::text::{self, Bom};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_NO_RECALL;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextPreview {
    pub text: String,
    /// Only the first part of the file is included.
    pub truncated: bool,
    /// "UTF-8", "UTF-8 BOM", "UTF-16 LE", "UTF-16 BE", "ANSI"
    pub encoding: &'static str,
}

/// Keeps the buffer lengths far away from the 32-bit limits of Win32.
const HARD_LIMIT: usize = 256 * 1024 * 1024;

/// First `max_bytes` of a text file, decoded (never splits a character). `Ok(None)` = binary file.
/// Line ends are normalised to `\n`; control characters other than tabs become U+FFFD. Files which are only in the cloud
/// give an error instead of being downloaded.
pub fn load_text(path: &Path, max_bytes: usize) -> io::Result<Option<TextPreview>> {
    // Before opening, because that alone may recall an offline file.
    if list::stat(path).is_ok_and(|e| e.is_cloud_only()) {
        return Err(cloud_only());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_NO_RECALL.0)
        .open(list::verbatim(path))?;
    // Again, because `path` may be a link.
    if is_cloud_only(file.metadata()?.file_attributes()) {
        return Err(cloud_only());
    }
    let max = max_bytes.min(HARD_LIMIT);
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() > max;
    bytes.truncate(max);
    Ok(
        decode(&bytes, truncated).map(|(text, encoding)| TextPreview {
            text: clean(&text),
            truncated,
            encoding,
        }),
    )
}

fn is_cloud_only(attrs: u32) -> bool {
    fx_core::Entry::new("".as_ref(), attrs, 0, 0, 0).is_cloud_only()
}

fn cloud_only() -> io::Error {
    io::Error::other("The file is available online only")
}

fn decode(bytes: &[u8], truncated: bool) -> Option<(String, &'static str)> {
    if text::is_binary(bytes) {
        return None;
    }
    let cut = |rest: &[u8], complete: usize| if truncated { complete } else { rest.len() };
    match Bom::detect(bytes) {
        Some((Bom::Utf8, skip)) => {
            let rest = &bytes[skip..];
            let rest = &rest[..cut(rest, text::utf8_complete_len(rest))];
            Some((String::from_utf8_lossy(rest).into_owned(), "UTF-8 BOM"))
        }
        Some((bom, skip)) => {
            let rest = &bytes[skip..];
            let rest = &rest[..cut(rest, text::utf16_complete_len(rest, bom))];
            Some((
                text::decode_utf16(rest, bom),
                if bom == Bom::Utf16Le {
                    "UTF-16 LE"
                } else {
                    "UTF-16 BE"
                },
            ))
        }
        None => {
            let utf8 = &bytes[..cut(bytes, text::utf8_complete_len(bytes))];
            if let Ok(s) = std::str::from_utf8(utf8) {
                return Some((s.to_owned(), "UTF-8"));
            }
            if looks_like_noise(bytes) {
                return None;
            }
            if mostly_utf8(utf8) {
                return Some((String::from_utf8_lossy(utf8).into_owned(), "UTF-8"));
            }
            let page = text::ansi();
            Some((
                page.decode(&bytes[..cut(bytes, page.complete_len(bytes))]),
                "ANSI",
            ))
        }
    }
}

/// Short binary files may contain no NUL, but text hardly ever has many control characters.
fn looks_like_noise(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(text::SNIFF_BYTES)];
    let control = sample
        .iter()
        .filter(|&&b| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B))
        .count();
    control * 20 > sample.len()
}

/// UTF-8 with a few damaged places: ANSI text practically never forms many valid sequences by chance.
fn mostly_utf8(bytes: &[u8]) -> bool {
    let (mut good, mut bad) = (0usize, 0usize);
    for chunk in bytes.utf8_chunks() {
        good += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        bad += usize::from(!chunk.invalid().is_empty());
    }
    good > bad * 4
}

fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                '\n'
            }
            '\n' | '\t' => c,
            c if c.is_control() => char::REPLACEMENT_CHARACTER,
            c => c,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn load(bytes: &[u8], max: usize) -> Option<TextPreview> {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f.txt");
        fs::write(&p, bytes).unwrap();
        load_text(&p, max).unwrap()
    }

    fn preview(text: &str, truncated: bool, encoding: &'static str) -> Option<TextPreview> {
        Some(TextPreview {
            text: text.into(),
            truncated,
            encoding,
        })
    }

    #[test]
    fn encodings() {
        assert_eq!(
            load("héllo Жук 😀".as_bytes(), 1000),
            preview("héllo Жук 😀", false, "UTF-8")
        );
        assert_eq!(
            load(b"\xEF\xBB\xBFabc", 1000),
            preview("abc", false, "UTF-8 BOM")
        );
        let utf16 = |bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            "\u{FEFF}Жa\r\n".encode_utf16().flat_map(bytes).collect()
        };
        assert_eq!(
            load(&utf16(u16::to_le_bytes), 1000),
            preview("Жa\n", false, "UTF-16 LE")
        );
        assert_eq!(
            load(&utf16(u16::to_be_bytes), 1000),
            preview("Жa\n", false, "UTF-16 BE")
        );
        let ansi = load(b"caf\xE9 au lait\r\n", 1000).unwrap();
        assert_eq!((ansi.encoding, ansi.truncated), ("ANSI", false));
        assert!(ansi.text.starts_with("caf") && ansi.text.ends_with(" au lait\n"));
        assert_eq!(load(b"", 1000), preview("", false, "UTF-8"));
        assert_eq!(load(b"abc", 0), preview("", true, "UTF-8"));
    }

    #[test]
    fn damaged_utf8_stays_utf8() {
        let mut bytes = "Много кирилица".as_bytes().to_vec();
        bytes.push(0xFF);
        assert_eq!(
            load(&bytes, 1000),
            preview("Много кирилица\u{FFFD}", false, "UTF-8")
        );
    }

    #[test]
    fn truncation_respects_characters() {
        let s = "aЖ€😀z";
        for max in 0..s.len() {
            let p = load(s.as_bytes(), max).unwrap();
            assert!(
                p.truncated && p.encoding == "UTF-8" && s.starts_with(&p.text),
                "{max}: {p:?}"
            );
        }
        assert_eq!(load(s.as_bytes(), s.len()), preview(s, false, "UTF-8"));
        let utf16: Vec<u8> = "\u{FEFF}a😀b"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for max in 4..8 {
            assert_eq!(load(&utf16, max), preview("a", true, "UTF-16 LE"));
        }
    }

    #[test]
    fn line_ends_and_control_characters() {
        assert_eq!(
            load(b"a\r\nb\rc\n\td\x1B\x07", 100),
            preview("a\nb\nc\n\td\u{FFFD}\u{FFFD}", false, "UTF-8")
        );
    }

    #[test]
    fn binaries_and_errors() {
        assert_eq!(load(b"MZ\x90\0\x03", 100), None);
        assert_eq!(load(&[0x89, 1, 2, 3, 0xFE, 5, 6], 100), None);
        assert_eq!(
            load_text(Path::new(r"C:\surely\not\here.txt"), 10)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        let t = tempfile::tempdir().unwrap();
        assert!(load_text(t.path(), 10).is_err());
    }

    #[test]
    fn reads_files_open_for_writing() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("log");
        let _writer = fs::File::create(&p).unwrap();
        assert_eq!(load_text(&p, 10).unwrap(), preview("", false, "UTF-8"));
    }
}
