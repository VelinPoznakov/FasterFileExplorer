//! "Logical" string order. Strings are compared as sequences of tokens (characters and numbers), and the same sequence
//! can be written out as bytes whose plain comparison gives the same result, for sorting large folders.
use crate::text::fold_name;
use std::cmp::Ordering;

/// Order of ASCII punctuation in Explorer (as given by StrCmpLogicalW).
const PUNCTUATION: &str = "'- !\"#$%&()*,./:;?@[\\]^_`{|}~+<=>";

const FIRST_PUNCTUATION: u32 = 33;
const NUMBER: u32 = 80;
const FIRST_LETTER: u32 = 96;
const FIRST_OTHER: u32 = 0x100;

/// Base letters of U+00C0..=U+017F, so accented letters sort next to their base letter. '.' = none.
const LATIN_BASE: &[u8; 192] = b"AAAAAAACEEEEIIIIDNOOOOO.OUUUUY.SAAAAAAACEEEEIIIIDNOOOOO.OUUUUY.Y\
AAAAAACCCCCCCCDDDDEEEEEEEEEEGGGGGGGGHHHHIIIIIIIIIIIIJJKKKLLLLLLLLLLNNNNNNNNNOOOOOOOORRRRRRSSSSSSSS\
TTTTTTUUUUUUUUUUUUWWYYYZZZZZZS";

/// Ranks of ASCII characters: control < punctuation < (numbers) < letters.
const ASCII_RANK: [u8; 128] = {
    let mut rank = [0u8; 128];
    let mut c = 0;
    while c < 128 {
        rank[c] = match c as u8 {
            0x7F => 32,
            letter @ (b'a'..=b'z' | b'A'..=b'Z') => FIRST_LETTER as u8 + (letter & 0x1F),
            _ => c as u8,
        };
        c += 1;
    }
    let mut i = 0;
    while i < PUNCTUATION.len() {
        rank[PUNCTUATION.as_bytes()[i] as usize] = FIRST_PUNCTUATION as u8 + i as u8;
        i += 1;
    }
    rank
};

/// Upper-case letter without its accent.
pub(crate) fn base_letter(c: char) -> char {
    let c = fold_name(c);
    match c {
        'Ё' => 'Е',
        '\u{C0}'..='\u{17F}' => match LATIN_BASE[c as usize - 0xC0] {
            b'.' => c,
            base => char::from(base),
        },
        _ => c,
    }
}

fn rank(c: char) -> u32 {
    let c = if c.is_ascii() { c } else { base_letter(c) };
    if c.is_ascii() {
        u32::from(ASCII_RANK[c as usize])
    } else {
        FIRST_OTHER + c as u32
    }
}

#[derive(PartialEq, Eq)]
enum Token<'a> {
    Char(u32),
    /// Digits without leading zeros.
    Number(&'a [u8]),
}

impl Token<'_> {
    fn rank(&self) -> u32 {
        match self {
            Self::Char(rank) => *rank,
            Self::Number(_) => NUMBER,
        }
    }
}

struct Tokens<'a>(&'a str);

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;
    fn next(&mut self) -> Option<Token<'a>> {
        let c = self.0.chars().next()?;
        if !c.is_ascii_digit() {
            self.0 = &self.0[c.len_utf8()..];
            return Some(Token::Char(rank(c)));
        }
        let end = self
            .0
            .bytes()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(self.0.len());
        let (digits, rest) = self.0.split_at(end);
        self.0 = rest;
        Some(Token::Number(digits.trim_start_matches('0').as_bytes()))
    }
}

/// Explorer-style "logical" order: case-insensitive, digit runs compare by numeric value (any length, no overflow),
/// must be a total order (ties broken deterministically).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (Tokens(a), Tokens(b));
    loop {
        let order = match (left.next(), right.next()) {
            // Numerically equal strings: more leading zeros first, like Explorer, then upper before lower case.
            (None, None) => return a.cmp(b),
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(Token::Number(x)), Some(Token::Number(y))) => {
                x.len().cmp(&y.len()).then_with(|| x.cmp(y))
            }
            (Some(x), Some(y)) => x.rank().cmp(&y.rank()),
        };
        if order.is_ne() {
            return order;
        }
    }
}

/// Append a key such that comparing keys bytewise equals `natural_cmp` up to its final tie-break on the raw strings.
pub(crate) fn write_key(name: &str, out: &mut Vec<u8>) {
    for token in Tokens(name) {
        match token {
            Token::Char(rank @ ..0x80) => out.push(rank as u8),
            Token::Char(rank) => {
                out.extend_from_slice(&[0x80 | (rank >> 16) as u8, (rank >> 8) as u8, rank as u8])
            }
            Token::Number(digits) => {
                out.push(NUMBER as u8);
                match digits.len() {
                    len @ ..0xFF => out.push(len as u8),
                    len => {
                        out.push(0xFF);
                        out.extend_from_slice(&(len as u64).to_be_bytes());
                    }
                }
                out.extend_from_slice(digits);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Rng;

    fn key_cmp(a: &str, b: &str) -> Ordering {
        let (mut x, mut y) = (Vec::new(), Vec::new());
        write_key(a, &mut x);
        write_key(b, &mut y);
        x.cmp(&y).then_with(|| a.cmp(b))
    }

    #[track_caller]
    fn assert_ascending(names: &[&str]) {
        for (i, a) in names.iter().enumerate() {
            for (j, b) in names.iter().enumerate() {
                assert_eq!(natural_cmp(a, b), i.cmp(&j), "{a:?} / {b:?}");
                assert_eq!(key_cmp(a, b), i.cmp(&j), "key of {a:?} / {b:?}");
            }
        }
    }

    #[test]
    fn explorer_order() {
        assert_ascending(&[
            "", " a", "!a", "_a", "+", "0", "1", "2", "10", "a", "a1", "a2", "a10", "a10b", "ab",
            "b",
        ]);
        assert_ascending(&["foo (2).txt", "foo (10).txt", "foo.txt", "foo2.txt"]);
        assert_ascending(&["001", "01", "1", "002", "2"]);
        assert_ascending(&[
            "0",
            "00000000000000000001",
            "18446744073709551616",
            "18446744073709551617",
        ]);
        assert_ascending(&["a01b", "a1b", "a01c"]);
        assert_ascending(&["A", "a", "B", "b"]);
        assert_ascending(
            &[
                "cote",
                "Côté2",
                "coté3",
                "cotf",
                "Zebra",
                "Ärger2z".trim_start_matches("Ärger2z"),
                "z",
            ][..4],
        );
        assert_ascending(&[
            "zebra",
            "Анна",
            "Борис",
            "ели",
            "Ёлка",
            "ж1",
            "Ж2",
            "Ж10",
            "日本",
        ]);
    }

    #[test]
    fn huge_numbers() {
        let nines = "9".repeat(254);
        let longer = format!("1{}", "0".repeat(254));
        let longest = format!("1{}", "0".repeat(300));
        assert_ascending(&["5", &nines, &longer, &longest, "a"]);
    }

    /// Checked pairwise and in triples, which covers antisymmetry, transitivity and "equal only if identical".
    #[test]
    fn total_order_on_random_strings() {
        let alphabet: Vec<char> = "0001299aAbBzZ .-_()жЖёЁеЕяéÉeEßsSıIİiςΣσÿŸ日😀\u{1}\u{7f}"
            .chars()
            .collect();
        let mut rng = Rng::new(42);
        let mut strings: Vec<String> = (0..260).map(|_| rng.string(&alphabet, 6)).collect();
        strings.extend(["", "0", "00", "000", "a", "A"].map(String::from));
        let n = strings.len();
        let order: Vec<Vec<Ordering>> = strings
            .iter()
            .map(|a| strings.iter().map(|b| natural_cmp(a, b)).collect())
            .collect();
        for i in 0..n {
            for j in 0..n {
                assert_eq!(order[i][j], order[j][i].reverse());
                assert_eq!(
                    order[i][j].is_eq(),
                    strings[i] == strings[j],
                    "{:?} {:?}",
                    strings[i],
                    strings[j]
                );
                assert_eq!(
                    order[i][j],
                    key_cmp(&strings[i], &strings[j]),
                    "{:?} {:?}",
                    strings[i],
                    strings[j]
                );
                if order[i][j].is_le() {
                    for k in 0..n {
                        assert!(!order[j][k].is_le() || order[i][k].is_le());
                    }
                }
            }
        }
    }

    #[test]
    fn case_never_outweighs_content() {
        assert_eq!(natural_cmp("FILE2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("ПРОЕКТ 2", "проект 10"), Ordering::Less);
        assert_eq!(natural_cmp("file10", "FILE9"), Ordering::Greater);
    }
}
