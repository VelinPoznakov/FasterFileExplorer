//! Text encodings shared by the preview and the content search.
#[cfg_attr(windows, path = "text/windows.rs")]
#[cfg_attr(target_os = "macos", path = "text/macos.rs")]
mod system;

pub(crate) use system::{CodePage, ansi, oem};

/// How much of a file is inspected to tell text from binary.
pub(crate) const SNIFF_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bom {
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Bom {
    /// Byte order mark at the start of a file, and its length.
    pub fn detect(start: &[u8]) -> Option<(Self, usize)> {
        match start {
            [0xEF, 0xBB, 0xBF, ..] => Some((Self::Utf8, 3)),
            [0xFF, 0xFE, ..] => Some((Self::Utf16Le, 2)),
            [0xFE, 0xFF, ..] => Some((Self::Utf16Be, 2)),
            _ => None,
        }
    }
}

/// Without a UTF-16 mark, a NUL near the start means that this is not text.
pub(crate) fn is_binary(start: &[u8]) -> bool {
    !matches!(Bom::detect(start), Some((Bom::Utf16Le | Bom::Utf16Be, _)))
        && memchr::memchr(0, &start[..start.len().min(SNIFF_BYTES)]).is_some()
}

/// UTF-16 with an optional odd byte or unpaired surrogate at the end removed.
pub(crate) fn utf16_complete_len(bytes: &[u8], bom: Bom) -> usize {
    let even = bytes.len() & !1;
    let high = |i: usize| match bom {
        Bom::Utf16Be => bytes[i],
        _ => bytes[i + 1],
    };
    if even >= 2 && (0xD8..0xDC).contains(&high(even - 2)) {
        even - 2
    } else {
        even
    }
}

pub(crate) fn decode_utf16(bytes: &[u8], bom: Bom) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|&pair| match bom {
        Bom::Utf16Be => u16::from_be_bytes(pair),
        _ => u16::from_le_bytes(pair),
    });
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Length of `bytes` without a UTF-8 sequence cut off at the end. Other invalid bytes do not matter.
pub(crate) fn utf8_complete_len(bytes: &[u8]) -> usize {
    let tail = bytes.len().saturating_sub(3);
    for at in (tail..bytes.len()).rev() {
        let need = match bytes[at] {
            0x80..=0xBF => continue,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        return if at + need > bytes.len() {
            at
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_never_split_characters() {
        let s = "aЖ€😀";
        for cut in 0..=s.len() {
            let n = utf8_complete_len(&s.as_bytes()[..cut]);
            assert!(
                n <= cut && cut - n < 4 && s.is_char_boundary(n),
                "{cut} -> {n}"
            );
        }
        let le: Vec<u8> = "a😀".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = "a😀".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let lens = [0, 0, 2, 2, 2, 2, 6];
        for (cut, want) in lens.into_iter().enumerate() {
            assert_eq!(utf16_complete_len(&le[..cut], Bom::Utf16Le), want);
            assert_eq!(utf16_complete_len(&be[..cut], Bom::Utf16Be), want);
        }
        assert_eq!(decode_utf16(&be, Bom::Utf16Be), "a😀");
    }

    #[test]
    fn code_pages() {
        let cyrillic = CodePage::new(1251);
        assert_eq!(cyrillic.decode(b"\xCF\xF0\xE8\xE2\xE5\xF2"), "Привет");
        assert_eq!(cyrillic.complete_len(b"\xCF\xF0"), 2);
        let japanese = CodePage::new(932);
        let text = b"a\x93\xFA\x96\x7B";
        assert_eq!(japanese.decode(text), "a日本");
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(|n| japanese.complete_len(&text[..n])),
            [0, 1, 1, 3, 3, 5]
        );
    }

    #[test]
    fn binary_sniffing() {
        assert!(is_binary(b"MZ\0\0"));
        assert!(!is_binary(b"\xFF\xFEa\0"));
        assert!(!is_binary(b"plain"));
        let mut late = vec![b'a'; SNIFF_BYTES];
        late.push(0);
        assert!(!is_binary(&late));
    }
}
