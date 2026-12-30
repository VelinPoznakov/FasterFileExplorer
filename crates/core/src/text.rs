//! Case folding. Two different notions are needed: *identity* of file names, which must agree with the file system
//! exactly, and *searching*, which should be forgiving. Both map one char to one char, so no buffers are required.

/// What ends a line in text for other programs.
pub const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// Upper-case mapping used by Windows to decide whether two file names are the same.
/// It is Unicode's simple mapping minus letters Windows keeps distinct (for example `ı`/`I` and `ς`/`Σ`).
pub fn fold_name(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    match c as u32 {
        0xB5
        | 0x131
        | 0x17F
        | 0x19B
        | 0x1C5
        | 0x1C8
        | 0x1CB
        | 0x1F2
        | 0x23F
        | 0x240
        | 0x252
        | 0x25C
        | 0x261
        | 0x264..=0x266
        | 0x26A
        | 0x26C
        | 0x277
        | 0x27C
        | 0x282
        | 0x287
        | 0x29D
        | 0x29E
        | 0x345
        | 0x3C2
        | 0x3D0
        | 0x3D1
        | 0x3D5
        | 0x3D6
        | 0x3F0
        | 0x3F1
        | 0x3F3
        | 0x3F5
        | 0x525
        | 0x527
        | 0x529
        | 0x52B
        | 0x52D
        | 0x52F
        | 0x10D0..=0x10FF
        | 0x13F8..=0x13FD
        | 0x1C80..=0x1C8A
        | 0x1D8E
        | 0x1E9B
        | 0x1FBE
        | 0x2C5F
        | 0x2CEC
        | 0x2CEE
        | 0x2CF3
        | 0x2D27
        | 0x2D2D
        | 0xA661
        | 0xA699
        | 0xA69B
        | 0xA791..=0xA7F6
        | 0xAB4B..=0xABBF
        | 0x1_0000.. => c,
        u @ 0x1F80..=0x1FAF => char::from_u32(u | 8).unwrap_or(c),
        u @ (0x1FB3 | 0x1FC3 | 0x1FF3) => char::from_u32(u + 9).unwrap_or(c),
        _ => single(c.to_uppercase()).unwrap_or(c),
    }
}

/// Lower-case mapping for searching: `İ` finds `i` and a final `ς` finds `σ`.
pub fn fold_search(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    match c {
        'İ' => 'i',
        'ς' => 'σ',
        _ => single(c.to_lowercase()).unwrap_or(c),
    }
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

/// Whole string through [`fold_name`]: equal results mean "same name" to Windows.
pub fn name_key(s: &str) -> String {
    s.chars().map(fold_name).collect()
}

/// Whole string through [`fold_search`]; the form in which search needles are stored.
pub fn search_key(s: &str) -> String {
    s.chars().map(fold_search).collect()
}

/// The text with every letter apart from its marks. Older volumes of a Mac store names like this, and to all of them both
/// forms are the same name.
#[cfg(target_os = "macos")]
pub fn decomposed(name: &str) -> std::borrow::Cow<'_, str> {
    if name.is_ascii() {
        return name.into();
    }
    objc2::rc::autoreleasepool(|_| {
        objc2_foundation::NSString::from_str(name)
            .decomposedStringWithCanonicalMapping()
            .to_string()
            .into()
    })
}

/// File-name equality as Windows sees it.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b || a.chars().map(fold_name).eq(b.chars().map(fold_name))
}

/// Case-insensitive substring test without allocating. `needle` must come from [`search_key`].
pub fn contains_folded(haystack: &str, needle: &str) -> bool {
    find_folded(haystack, needle).is_some()
}

/// Byte range of the first case-insensitive occurrence (e.g. for highlighting). `needle` must come from [`search_key`].
pub fn find_folded(haystack: &str, needle: &str) -> Option<std::ops::Range<usize>> {
    let Some(&first) = needle.as_bytes().first() else {
        return Some(0..0);
    };
    if haystack.is_ascii() {
        let (h, n) = (haystack.as_bytes(), needle.as_bytes());
        let last_start = h.len().checked_sub(n.len())?;
        return (0..=last_start)
            .find(|&i| {
                h[i].to_ascii_lowercase() == first && h[i..i + n.len()].eq_ignore_ascii_case(n)
            })
            .map(|i| i..i + n.len());
    }
    haystack.char_indices().find_map(|(start, _)| {
        let mut rest = haystack[start..].char_indices();
        for want in needle.chars() {
            if fold_search(rest.next()?.1) != want {
                return None;
            }
        }
        Some(start..start + rest.offset())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fold_like_windows() {
        assert!(same_name("Straße.TXT", "sTRAßE.txt"));
        assert!(same_name("ПРОЕКТ", "проект"));
        assert!(same_name("é", "É"));
        assert!(!same_name("ı", "I"), "dotless i is a separate name on NTFS");
        assert!(!same_name("İ", "i"));
        assert!(!same_name("ß", "SS"));
        assert!(!same_name("a", "ab"));
        assert!(same_name("", ""));
        assert_eq!(fold_name('ᾀ'), 'ᾈ');
        assert_eq!(fold_name('ᾈ'), 'ᾈ');
        assert_eq!(fold_name('ᾳ'), 'ᾼ');
        assert_eq!(fold_name('𐐨'), '𐐨');
    }

    #[test]
    fn folding_is_idempotent() {
        for c in (0..=0x10_FFFF).filter_map(char::from_u32) {
            let n = fold_name(c);
            assert_eq!(fold_name(n), n, "{c:?}");
            let s = fold_search(c);
            assert_eq!(fold_search(s), s, "{c:?}");
        }
    }

    #[test]
    fn finds_substrings() {
        assert_eq!(find_folded("Hello World", "world"), Some(6..11));
        assert_eq!(find_folded("Hello", "hello!"), None);
        assert_eq!(find_folded("aaab", "aab"), Some(1..4));
        assert_eq!(find_folded("abc", ""), Some(0..0));
        assert_eq!(find_folded("", "a"), None);
        assert_eq!(
            find_folded("Моят ДОКУМЕНТ.txt", &search_key("документ")),
            Some(9..25)
        );
        assert_eq!(find_folded("Моят.TXT", "txt"), Some(9..12));
        assert!(contains_folded("İSTANBUL", &search_key("istanbul")));
        assert!(contains_folded("ΟΔΟΣ", &search_key("οδος")));
        assert!(contains_folded("οδός", &search_key("ΟΔΌΣ")));
        assert_eq!(find_folded("дa", "a"), Some(2..3));
        assert_eq!(find_folded("да", "да!"), None);
        assert!(!contains_folded("abc", "д"));
    }

    #[test]
    fn what_is_found_can_be_cut_out() {
        use crate::testutil::Rng;
        let alphabet = [
            'a', 'A', 'ß', 'İ', 'ı', 'Ж', 'ж', 'ς', 'Σ', '\u{301}', 'ﬁ', '👍', 'K', 'k', ' ',
        ];
        let mut rng = Rng::new(3);
        for _ in 0..50_000 {
            let (text, part) = (rng.string(&alphabet, 12), rng.string(&alphabet, 3));
            let found = find_folded(&text, &part);
            assert_eq!(
                found.is_some(),
                contains_folded(&text, &part),
                "{text:?} {part:?}"
            );
            if let Some(range) = found {
                let cut = text.get(range).expect("whole characters");
                assert_eq!(search_key(cut), search_key(&part), "{text:?} {part:?}");
            }
        }
    }
}
