//! Case-insensitive search for several needles in the text of a file, streaming with bounded memory.
use crate::read;
use crate::text::{self, Bom};
use fx_core::text::fold_search;
use memchr::memmem::Finder;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

const CHUNK: usize = 256 * 1024;

pub(crate) struct Needles {
    finders: Vec<Finder<'static>>,
    longest: usize,
    ascii: bool,
}

/// Reusable buffers of one thread.
pub(crate) struct Buffers {
    raw: Vec<u8>,
    folded: Vec<u8>,
}

impl Buffers {
    pub fn new() -> Self {
        Self {
            raw: Vec::new(),
            folded: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Encoding {
    /// Bytes are compared as they are, which is right for ASCII needles in UTF-8 and in ANSI text.
    Bytes,
    Utf8,
    Utf16(Bom),
    Ansi,
}

impl Needles {
    pub fn new<'a>(needles: impl IntoIterator<Item = &'a str>) -> Self {
        let mut folded = Vec::new();
        for needle in needles.into_iter().filter(|n| !n.is_empty()) {
            let mut bytes = Vec::new();
            fold(needle, &mut bytes);
            folded.push(bytes);
        }
        Self {
            longest: folded.iter().map(Vec::len).max().unwrap_or(0),
            ascii: folded.iter().all(|n| n.is_ascii()),
            finders: folded.iter().map(|n| Finder::new(n).into_owned()).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.finders.is_empty()
    }

    /// The needles as they are compared.
    pub fn folded(&self) -> impl Iterator<Item = &[u8]> {
        self.finders.iter().map(Finder::needle)
    }

    /// Whether all needles occur in the text file `path`. Binary files never match. False once `stop` says so.
    pub fn all_in(
        &self,
        path: &Path,
        buffers: &mut Buffers,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<bool> {
        let mut missing: Vec<&Finder> = Vec::new();
        let overlap = self.longest.saturating_sub(1);
        let mut file = read::open_sequential(path)?;
        read_texts(
            &mut file,
            buffers,
            self.ascii,
            overlap,
            stop,
            &mut |haystack, begins| {
                if begins {
                    missing = self.finders.iter().collect();
                }
                missing.retain(|needle| needle.find(haystack).is_none());
                missing.is_empty()
            },
        )
        .map(|end| end == End::Enough)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// The file is binary, there was nothing to see.
    Binary,
    /// Everything has been seen, or `stop` said so.
    Read,
    /// `each` did not want any more.
    Enough,
}

/// Shows `each` the text of a file piece by piece, folded, in every way in which it can be read. What a search finds and
/// what the index of contents knows both come from here. `bytes`: only ASCII is of interest. Each piece begins with the
/// last `overlap` bytes of the one before. The second argument of `each` is true when the text begins (again); it returns
/// whether it has seen enough.
pub(crate) fn read_texts(
    file: &mut File,
    buffers: &mut Buffers,
    bytes: bool,
    overlap: usize,
    stop: &dyn Fn() -> bool,
    each: &mut dyn FnMut(&[u8], bool) -> bool,
) -> io::Result<End> {
    buffers.raw.resize(CHUNK, 0);
    let start = fill(file, &mut buffers.raw)?;
    let head = &buffers.raw[..start];
    if text::is_binary(head) {
        return Ok(End::Binary);
    }
    let utf8 = if bytes {
        Encoding::Bytes
    } else {
        Encoding::Utf8
    };
    let (encoding, skip) = match Bom::detect(head) {
        Some((bom @ (Bom::Utf16Le | Bom::Utf16Be), n)) => (Encoding::Utf16(bom), n),
        Some((Bom::Utf8, n)) => (utf8, n),
        None => (utf8, 0),
    };
    let mut damaged = false;
    let range = (skip, start);
    if scan(
        file,
        buffers,
        range,
        encoding,
        overlap,
        &mut damaged,
        stop,
        each,
    )? {
        return Ok(End::Enough);
    }
    // Not (entirely) valid UTF-8, so it may be ANSI.
    if damaged && skip == 0 && !stop() {
        file.seek(SeekFrom::Start(0))?;
        let range = (0, fill(file, &mut buffers.raw)?);
        let ansi = Encoding::Ansi;
        if scan(
            file,
            buffers,
            range,
            ansi,
            overlap,
            &mut damaged,
            stop,
            each,
        )? {
            return Ok(End::Enough);
        }
    }
    Ok(End::Read)
}

/// `range` is the part of `buffers.raw` which has been read already.
#[expect(clippy::too_many_arguments, reason = "one half of `read_texts`")]
fn scan(
    file: &mut File,
    buffers: &mut Buffers,
    (mut from, mut to): (usize, usize),
    encoding: Encoding,
    overlap: usize,
    damaged: &mut bool,
    stop: &dyn Fn() -> bool,
    each: &mut dyn FnMut(&[u8], bool) -> bool,
) -> io::Result<bool> {
    let Buffers { raw, folded } = buffers;
    let mut begins = true;
    folded.clear();
    loop {
        let end = to < raw.len();
        let data = &mut raw[from..to];
        let used = if end {
            data.len()
        } else {
            complete_len(encoding, data)
        };
        let (data, rest) = data.split_at_mut(used);
        let rest = rest.len();
        let haystack: &[u8] = if encoding == Encoding::Bytes && end && folded.is_empty() {
            // The whole file is in memory: no need to copy.
            data.make_ascii_lowercase();
            data
        } else {
            append_folded(encoding, data, folded, damaged);
            folded
        };
        if each(haystack, begins) {
            return Ok(true);
        }
        if end || stop() {
            return Ok(false);
        }
        begins = false;
        // Keep what may be the start of a match, and the character cut in two.
        let old = folded.len() - folded.len().min(overlap);
        folded.drain(..old);
        raw.copy_within(to - rest..to, 0);
        from = 0;
        to = rest + fill(file, &mut raw[rest..])?;
    }
}

fn complete_len(encoding: Encoding, data: &[u8]) -> usize {
    match encoding {
        Encoding::Bytes => data.len(),
        Encoding::Utf8 => text::utf8_complete_len(data),
        Encoding::Utf16(bom) => text::utf16_complete_len(data, bom),
        Encoding::Ansi => text::ansi().complete_len(data),
    }
}

fn append_folded(encoding: Encoding, data: &[u8], out: &mut Vec<u8>, damaged: &mut bool) {
    match encoding {
        _ if data.is_ascii() && !matches!(encoding, Encoding::Utf16(_)) => {
            append_lower_ascii(data, out)
        }
        Encoding::Bytes => append_lower_ascii(data, out),
        Encoding::Utf8 => {
            for chunk in data.utf8_chunks() {
                fold(chunk.valid(), out);
                if !chunk.invalid().is_empty() {
                    *damaged = true;
                    // Keeps the parts around the damage from being joined.
                    out.push(0);
                }
            }
        }
        Encoding::Utf16(bom) => fold(&text::decode_utf16(data, bom), out),
        Encoding::Ansi => fold(&text::ansi().decode(data), out),
    }
}

fn append_lower_ascii(data: &[u8], out: &mut Vec<u8>) {
    let start = out.len();
    out.extend_from_slice(data);
    out[start..].make_ascii_lowercase();
}

fn fold(text: &str, out: &mut Vec<u8>) {
    let mut utf8 = [0; 4];
    for c in text.chars() {
        out.extend_from_slice(fold_search(c).encode_utf8(&mut utf8).as_bytes());
    }
}

/// Read until `buffer` is full or the file ends.
fn fill(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut len = 0;
    while len < buffer.len() {
        match file.read(&mut buffer[len..]) {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn found(bytes: &[u8], needles: &[&str]) -> bool {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        fs::write(&p, bytes).unwrap();
        Needles::new(needles.iter().copied())
            .all_in(&p, &mut Buffers::new(), &|| false)
            .unwrap()
    }

    #[test]
    fn plain_text() {
        assert!(found(b"Hello World", &["world"]));
        assert!(found(b"Hello World", &["world", "hell"]));
        assert!(!found(b"Hello World", &["world", "help"]));
        assert!(!found(b"", &["x"]));
        assert!(!found(b"wor", &["world"]));
        assert!(!found(b"MZ\0 world", &["world"]), "binary");
    }

    #[test]
    fn unicode_ignores_case() {
        assert!(found("Първа СТРАНИЦА".as_bytes(), &["страница"]));
        assert!(found(
            "Първа СТРАНИЦА and Latin".as_bytes(),
            &["страница", "LATIN"]
        ));
        assert!(found("\u{FEFF}ЖУК".as_bytes(), &["жук"]));
        assert!(found("ΣΑΣ".as_bytes(), &["σας"]) && found("ΣΑΣΑ".as_bytes(), &["σας"]));
        let utf16 = |bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            "\u{FEFF}Жук Abc".encode_utf16().flat_map(bytes).collect()
        };
        for file in [utf16(u16::to_le_bytes), utf16(u16::to_be_bytes)] {
            assert!(
                found(&file, &["жук"]) && found(&file, &["abc", "ЖУК"]) && !found(&file, &["abcd"])
            );
        }
    }

    #[test]
    fn ansi_and_damaged_utf8() {
        // 0xE9 followed by ASCII is not UTF-8; what it means depends on the system, so ask it.
        let word = format!("caf{}", text::ansi().decode(b"\xE9"));
        assert!(found(b"un CAF\xE9 noir", &["noir", "caf"]));
        assert!(found(b"un caf\xE9 noir", &[&word]));
        let mut mixed = "добро утро ".as_bytes().to_vec();
        mixed.extend(b"\xFF tail");
        assert!(found(&mixed, &["утро"]));
    }

    #[test]
    fn matches_across_chunk_borders() {
        let utf8 = |s: &str| s.as_bytes().to_vec();
        let utf16 = |s: &str| {
            s.encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<u8>>()
        };
        for shift in [0, 1, 2, 3, 5, 9, 12] {
            let mut file = vec![b'.'; CHUNK - shift];
            file.extend(utf8("needle"));
            file.extend(vec![b'.'; CHUNK]);
            assert!(found(&file, &["needle"]), "{shift}");

            let mut file = vec![b'.'; CHUNK - shift];
            file.extend(utf8("ИГЛА€"));
            file.extend(vec![b'.'; 2 * CHUNK]);
            file.extend(b"end");
            assert!(found(&file, &["игла€", "end"]), "{shift}");

            let mut file = utf16(&format!("\u{FEFF}{}", ".".repeat(CHUNK / 2 - shift)));
            file.extend(utf16("😀ИГЛА"));
            file.extend(utf16(&".".repeat(1000)));
            assert!(found(&file, &["😀игла"]), "{shift}");

            let mut file = vec![b'.'; CHUNK - shift];
            file.extend(b"caf\xE9 noir ");
            file.extend(vec![b'.'; CHUNK]);
            assert!(
                found(
                    &file,
                    &[&format!("{} noir", text::ansi().decode(b"caf\xE9"))]
                ),
                "{shift}"
            );
        }
        // A file of exactly one chunk, and a needle split so that its parts are far apart.
        let mut file = vec![b'.'; CHUNK - 3];
        file.extend(b"end");
        assert!(found(&file, &["end"]));
        let mut file = b"nee".to_vec();
        file.extend(vec![b'.'; CHUNK]);
        file.extend(b"dle");
        assert!(!found(&file, &["needle"]));
    }

    #[test]
    fn stops_when_told() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        let mut file = vec![b'.'; 2 * CHUNK];
        file.extend(b"needle");
        fs::write(&p, file).unwrap();
        assert!(
            !Needles::new(["needle"])
                .all_in(&p, &mut Buffers::new(), &|| true)
                .unwrap()
        );
    }
}
