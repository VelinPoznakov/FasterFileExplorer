//! Names: which ones are the same to a Mac, and free ones for copies.
use fx_core::i18n::trf;
use objc2::rc::autoreleasepool;
use objc2_foundation::NSString;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::sync::atomic::{AtomicU64, Ordering};

/// Longest name, in bytes.
const MAX_NAME: usize = 255;

/// The text with every letter apart from its marks. Old volumes store names like this, and to all of them both forms are the
/// same name.
fn decomposed(name: &str) -> String {
    if name.is_ascii() {
        return name.to_owned();
    }
    autoreleasepool(|_| {
        NSString::from_str(name)
            .decomposedStringWithCanonicalMapping()
            .to_string()
    })
}

/// Equal for all names that any volume could take for the same, and perhaps for some more. Only for planning ahead: what is
/// the same in a folder is for the volume to say.
pub fn key(name: &OsStr) -> Vec<u8> {
    match name.to_str() {
        Some(text) => decomposed(&decomposed(text).to_uppercase().to_lowercase()).into_bytes(),
        None => name.as_bytes().to_vec(),
    }
}

/// The same letters, no matter how their marks are stored.
pub fn is_same_text(a: &OsStr, b: &OsStr) -> bool {
    a == b
        || match (a.to_str(), b.to_str()) {
            (Some(a), Some(b)) => decomposed(a) == decomposed(b),
            _ => false,
        }
}

#[derive(Default)]
pub struct NameSet(HashSet<Vec<u8>>);

impl NameSet {
    pub fn contains(&self, name: &OsStr) -> bool {
        self.0.contains(&key(name))
    }
    pub fn insert(&mut self, name: &OsStr) {
        self.0.insert(key(name));
    }
}

/// Under which something unfinished, or on its way out, can be found if the computer is switched off in the middle. Random,
/// so that nobody else uses it.
pub fn temporary(purpose: &str) -> OsString {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    let mut random = [0u8; 8];
    // SAFETY: the buffer is passed with its length.
    unsafe { libc::arc4random_buf(random.as_mut_ptr().cast(), random.len()) };
    let (random, number) = (
        u64::from_ne_bytes(random),
        NUMBER.fetch_add(1, Ordering::Relaxed),
    );
    format!("~{purpose}-{random:016x}-{number:x}.tmp").into()
}

/// Whether the ending of this name says what it is. For folders, that is only so with those that look like a file.
fn has_extension(name: &OsStr, is_dir: bool) -> bool {
    !is_dir || fx_core::entry::is_package_name(name.as_bytes())
}

/// (name without extension, extension with its dot). A dot at the beginning only hides a file.
fn split(name: &OsStr, is_dir: bool) -> (&[u8], &[u8]) {
    let bytes = name.as_bytes();
    let dot = bytes
        .iter()
        .rposition(|&b| b == b'.')
        .filter(|&at| at > 0 && has_extension(name, is_dir));
    bytes.split_at(dot.unwrap_or(bytes.len()))
}

/// Shortens the first part rather than produce a name that cannot be created.
fn join(stem: &[u8], rest: &str, extension: &[u8]) -> OsString {
    let room = MAX_NAME.saturating_sub(rest.len() + extension.len());
    let mut end = stem.len().min(room);
    // Not in the middle of a character.
    while end > 0 && end < stem.len() && stem[end] & 0xC0 == 0x80 {
        end -= 1;
    }
    OsString::from_vec([&stem[..end], rest.as_bytes(), extension].concat())
}

fn first_free(
    name: &OsStr,
    taken: &dyn Fn(&OsStr) -> bool,
    make: impl Fn(u64) -> OsString,
) -> OsString {
    // Where nothing can be examined, no name would ever be free.
    let free = (0..10_000).map(make).find(|n| !taken(n));
    free.unwrap_or_else(|| name.to_owned())
}

/// `name` itself if free, else "name (2).ext", "name (3).ext", ...
pub fn free_name(name: &OsStr, is_dir: bool, taken: &dyn Fn(&OsStr) -> bool) -> OsString {
    if !taken(name) {
        return name.to_owned();
    }
    let (stem, extension) = split(name, is_dir);
    first_free(name, taken, |n| {
        join(stem, &format!(" ({})", n + 2), extension)
    })
}

/// Free name for a copy next to its original, as the Finder chooses it: "name copy.ext", then "name copy 2.ext". A copy of a
/// copy is counted up: "name copy 3.ext".
pub fn copy_name(name: &OsStr, is_dir: bool, taken: &dyn Fn(&OsStr) -> bool) -> OsString {
    let (stem, extension) = split(name, is_dir);
    let copy = trf("{name} copy", &[("name", &"")]);
    let (stem, next) = numbered(stem, copy.as_bytes()).unwrap_or((stem, 1));
    first_free(name, taken, |n| {
        let rest = match n + next {
            1 => copy.clone(),
            n => format!("{copy} {n}"),
        };
        join(stem, &rest, extension)
    })
}

/// Takes "name copy" and "name copy 2" apart: the name, and the number that comes next.
fn numbered<'a>(stem: &'a [u8], copy: &[u8]) -> Option<(&'a [u8], u64)> {
    let digits = stem.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    let (front, number) = stem.split_at(stem.len() - digits);
    let of = |front: &'a [u8]| front.strip_suffix(copy).filter(|name| !name.is_empty());
    if digits == 0 {
        return Some((of(stem)?, 2));
    }
    let number: u64 = std::str::from_utf8(number).ok()?.parse().ok()?;
    Some((of(front.strip_suffix(b" ")?)?, number.checked_add(1)?))
}

/// Name for a link to an item: "name - Shortcut.ext".
pub fn shortcut_name(name: &OsStr, is_dir: bool) -> OsString {
    let (stem, extension) = split(name, is_dir);
    let rest = trf("{name} - Shortcut", &[("name", &"")]);
    join(stem, &rest, extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let same = |a: &str, b: &str| key(a.as_ref()) == key(b.as_ref());
        for (a, b) in [
            ("a.TXT", "A.txt"),
            ("\u{e9}", "E\u{301}"),
            ("\u{439}", "\u{418}\u{306}"),
            ("\u{3c3}", "\u{3c2}"),
        ] {
            assert!(same(a, b), "{a} {b}");
        }
        for (a, b) in [("a", "b"), ("e", "\u{e9}"), ("a", "a "), ("1", "\u{b9}")] {
            assert!(!same(a, b), "{a} {b}");
        }
        let odd = |b: u8| OsString::from_vec(vec![b'a', b]);
        assert_ne!(key(&odd(0xFF)), key(&odd(0xFE)));
        assert!(is_same_text("\u{e9}".as_ref(), "e\u{301}".as_ref()));
        assert!(!is_same_text("a".as_ref(), "A".as_ref()));
        assert_ne!(temporary("copy"), temporary("copy"));
    }

    #[test]
    fn names_for_copies() {
        let copy = |name: &str, is_dir, there: &[&str]| {
            copy_name(name.as_ref(), is_dir, &|n| there.iter().any(|t| n == *t))
                .into_string()
                .unwrap()
        };
        let there = ["a.txt", "a copy.txt", "a copy 2.txt"];
        assert_eq!(copy("a.txt", false, &there[..1]), "a copy.txt");
        assert_eq!(copy("a.txt", false, &there), "a copy 3.txt");
        assert_eq!(copy("a copy.txt", false, &there[..2]), "a copy 2.txt");
        assert_eq!(copy("a copy 9.txt", false, &[]), "a copy 10.txt");
        assert_eq!(copy("copy", false, &[]), "copy copy");
        assert_eq!(copy("a.b", true, &[]), "a.b copy");
        assert_eq!(copy("Some.app", true, &[]), "Some copy.app");
        assert_eq!(copy(".profile", false, &[]), ".profile copy");

        let free = |name: &str, is_dir, there: &[&str]| {
            free_name(name.as_ref(), is_dir, &|n| there.iter().any(|t| n == *t))
                .into_string()
                .unwrap()
        };
        assert_eq!(free("a.txt", false, &[]), "a.txt");
        assert_eq!(free("a.txt", false, &["a.txt", "a (2).txt"]), "a (3).txt");
        assert_eq!(free("a.b", true, &["a.b"]), "a.b (2)");
        assert_eq!(free("Some.app", true, &["Some.app"]), "Some (2).app");
        // As long as a name can be, also in letters of several bytes.
        let long = format!("{}.txt", "ж".repeat(125));
        let new = free(&long, false, &[&long]);
        assert!(new.ends_with("ж (2).txt") && new.len() <= MAX_NAME, "{new}");
        // Where every name is taken, the search ends.
        assert_eq!(free_name("x".as_ref(), false, &|_| true), "x");
        assert_eq!(shortcut_name("a.txt".as_ref(), false), "a - Shortcut.txt");
        assert_eq!(shortcut_name("a.b".as_ref(), true), "a.b - Shortcut");
    }
}
