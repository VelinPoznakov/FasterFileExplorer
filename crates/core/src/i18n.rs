//! Translations. The English text is the key, so missing entries show English and the code stays readable.
//!
//! * `tr("New tab")` for fixed texts, `trf("Close tab {title}", &[("title", &title)])` with named placeholders,
//!   `trn(n, "{n} item", "{n} items", &[])` for numbers, `trc("New", "conflict")` where one English word has several meanings;
//! * `msg("New tab")` marks a text in a constant that goes through `tr` later;
//! * `tr_msg` translates finished messages from other crates.
//!
//! The tables are plain files (`i18n/bg.txt`, and `mac-*.txt` for what is called otherwise on macOS) that are compiled in. The language belongs to the whole process; only the start
//! of the program and the settings dialog set it, everything else (tests above all) runs in English.
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Lang {
    English,
    Bulgarian,
}

static LANG: AtomicU8 = AtomicU8::new(Lang::English as u8);
static DECIMAL: AtomicU32 = AtomicU32::new('.' as u32);
static THOUSANDS: AtomicU32 = AtomicU32::new(',' as u32);

pub fn set_language(lang: Lang) {
    LANG.store(lang as u8, Relaxed);
}

pub fn language() -> Lang {
    if LANG.load(Relaxed) == Lang::Bulgarian as u8 {
        Lang::Bulgarian
    } else {
        Lang::English
    }
}

/// How the user writes numbers; independent of the language. `None` for `thousands`: digits are not grouped.
pub fn set_separators(decimal: char, thousands: Option<char>) {
    DECIMAL.store(decimal.into(), Relaxed);
    THOUSANDS.store(thousands.map_or(0, u32::from), Relaxed);
}

pub(crate) fn decimal_separator() -> char {
    char::from_u32(DECIMAL.load(Relaxed)).unwrap_or('.')
}

pub(crate) fn thousands_separator() -> Option<char> {
    char::from_u32(THOUSANDS.load(Relaxed)).filter(|c| *c != '\0')
}

struct Text {
    /// For the number one.
    one: Option<Box<str>>,
    other: Box<str>,
}

/// One record of a table, for tests and tools.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub line: usize,
    pub english: String,
    /// English form for the number one.
    pub english_one: Option<String>,
    pub context: String,
    pub text: String,
    pub one: Option<String>,
    /// Arrives as a finished message from another crate, with its placeholders already filled in.
    pub message: bool,
}

pub const BULGARIAN: &str = include_str!("i18n/bg.txt");
/// What is called otherwise on macOS, such as the Trash.
const ON_MAC: [&str; 2] = [
    include_str!("i18n/mac-en.txt"),
    include_str!("i18n/mac-bg.txt"),
];
const MAC: bool = cfg!(target_os = "macos");

/// Read a table: records separated by blank lines, each line `field: text`, `#` starts a comment line.
pub fn parse(table: &str) -> Result<Vec<Record>, String> {
    let mut out: Vec<Record> = Vec::new();
    let mut now: Option<Record> = None;
    for (n, line) in table.lines().chain([""]).enumerate() {
        let line = line.trim_end();
        if line.starts_with('#') {
            continue;
        }
        if line.is_empty() {
            out.extend(now.take());
            continue;
        }
        let bad = || format!("line {}: {line}", n + 1);
        let (field, text) = line.split_once(": ").ok_or_else(bad)?;
        let text = text.replace("\\n", "\n");
        let r = now.get_or_insert_with(|| Record {
            line: n + 1,
            ..Record::default()
        });
        match field {
            "en" => r.english = text,
            "msg" => (r.english, r.message) = (text, true),
            "en1" => r.english_one = Some(text),
            "ctx" => r.context = text,
            "tr" => r.text = text,
            "tr1" => r.one = Some(text),
            _ => return Err(bad()),
        }
    }
    match out
        .iter()
        .find(|r| r.english.is_empty() || r.text.is_empty())
    {
        Some(r) => Err(format!("line {}: not complete", r.line)),
        None => Ok(out),
    }
}

struct Table {
    /// By English text.
    plain: HashMap<Box<str>, Text>,
    /// By context, then English text.
    special: HashMap<Box<str>, HashMap<Box<str>, Text>>,
    messages: Vec<(Box<str>, Box<str>)>,
}

static BULGARIAN_TABLE: LazyLock<Table> = LazyLock::new(|| match MAC {
    true => Table::new(&[ON_MAC[1], BULGARIAN]),
    false => Table::new(&[BULGARIAN]),
});
/// Only for macOS: the texts in the program are those for Windows.
static ENGLISH_TABLE: LazyLock<Table> = LazyLock::new(|| Table::new(&[ON_MAC[0]]));

impl Table {
    /// What an earlier list has goes before the same text in a later one.
    fn new(lists: &[&str]) -> Self {
        let mut t = Self {
            plain: HashMap::new(),
            special: HashMap::new(),
            messages: Vec::new(),
        };
        // A test makes sure that the lists can be read; without them there is still English.
        for r in lists.iter().flat_map(|l| parse(l).unwrap_or_default()) {
            if r.message && r.english.contains('{') {
                t.messages
                    .push((r.english.as_str().into(), r.text.as_str().into()));
            }
            let map = if r.context.is_empty() {
                &mut t.plain
            } else {
                t.special.entry(r.context.into()).or_default()
            };
            map.entry(r.english.into()).or_insert(Text {
                one: r.one.map(Into::into),
                other: r.text.into(),
            });
        }
        t
    }

    /// `None`: all texts are shown as they are in the program.
    fn chosen() -> Option<&'static Self> {
        match language() {
            Lang::English => MAC.then(|| LazyLock::force(&ENGLISH_TABLE)),
            Lang::Bulgarian => Some(&BULGARIAN_TABLE),
        }
    }
}

fn find(english: &str) -> Option<&'static Text> {
    Table::chosen()?.plain.get(english)
}

/// The text in the chosen language.
pub fn tr(english: &'static str) -> &'static str {
    find(english).map_or(english, |t| &t.other)
}

/// The same for a word that needs different translations depending on where it stands.
pub fn trc(english: &'static str, context: &str) -> &'static str {
    let special = Table::chosen().and_then(|t| t.special.get(context)?.get(english));
    special.map_or_else(|| tr(english), |t| &t.other)
}

/// English on purpose: what the user may type although the program speaks another language. `tr_msg` finds its translation if
/// the table has it as a message.
pub fn in_english(english: &'static str, args: &[(&str, &dyn Display)]) -> String {
    fill(english, args)
}

/// With `{name}` placeholders.
pub fn trf(english: &'static str, args: &[(&str, &dyn Display)]) -> String {
    fill(tr(english), args)
}

/// Text with a number; `{n}` stands for the number itself.
pub fn trn(
    n: u64,
    one: &'static str,
    other: &'static str,
    args: &[(&str, &dyn Display)],
) -> String {
    let text = match find(other) {
        Some(t) => match &t.one {
            Some(one) if n == 1 => one,
            _ => &t.other,
        },
        None if n == 1 => one,
        None => other,
    };
    let mut all: Vec<(&str, &dyn Display)> = Vec::with_capacity(args.len() + 1);
    let number = crate::format::count(n);
    all.push(("n", &number));
    all.extend_from_slice(args);
    fill(text, &all)
}

/// Marks a text in a constant as one that is translated when it is shown.
pub const fn msg(english: &'static str) -> &'static str {
    english
}

fn fill(text: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 32);
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find('}').map_or(rest.len(), |e| e + 1);
        let name = rest[1..end].trim_end_matches('}');
        match args.iter().find(|(n, _)| *n == name) {
            Some((_, value)) => {
                // Writing into a string cannot fail.
                let _ = write!(out, "{value}");
            }
            None => out.push_str(&rest[..end]),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Translate a finished message, for example an error from the file engine. Unknown ones stay as they are; those of Windows
/// already come in the language of Windows.
pub fn tr_msg(message: &str) -> Cow<'_, str> {
    let Some(table) = Table::chosen() else {
        return message.into();
    };
    if let Some(t) = table.plain.get(message) {
        return Cow::Borrowed(&t.other);
    }
    for (pattern, text) in &table.messages {
        if let Some(values) = matches(pattern, message) {
            let values: Vec<(&str, Cow<str>)> = values
                .into_iter()
                .map(|(name, value)| (name, tr_msg(value)))
                .collect();
            let args: Vec<(&str, &dyn Display)> = values
                .iter()
                .map(|(name, value)| (*name, value as &dyn Display))
                .collect();
            return fill(text, &args).into();
        }
    }
    message.into()
}

/// Values of the placeholders if `text` looks like `pattern`.
fn matches<'a>(pattern: &'a str, text: &'a str) -> Option<Vec<(&'a str, &'a str)>> {
    let (start, mut rest_pattern) = pattern.split_once('{')?;
    let mut rest = text.strip_prefix(start)?;
    let mut out = Vec::new();
    loop {
        let (name, after) = rest_pattern.split_once('}')?;
        let (literal, next) = match after.split_once('{') {
            Some((literal, next)) => (literal, Some(next)),
            None => (after, None),
        };
        let end = match next {
            None => rest.len().checked_sub(literal.len())?,
            Some(_) => rest.find(literal)?,
        };
        let tail = rest.get(end..)?.strip_prefix(literal)?;
        if end == 0 {
            return None;
        }
        out.push((name, &rest[..end]));
        rest = tail;
        match next {
            Some(next) => rest_pattern = next,
            None => return Some(out),
        }
    }
}

/// Names of the placeholders, sorted.
pub fn placeholders(text: &str) -> Vec<&str> {
    let mut names: Vec<&str> = text
        .split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_needs_no_table() {
        assert_eq!(tr("New tab"), "New tab");
        assert_eq!(trf("{a} and {b}{a}", &[("a", &1), ("b", &"x")]), "1 and x1");
        assert_eq!(trf("{unknown} {", &[]), "{unknown} {");
        assert_eq!(trn(1, "{n} item", "{n} items", &[]), "1 item");
        assert_eq!(trn(1234, "{n} item", "{n} items", &[]), "1,234 items");
        assert_eq!(tr_msg("anything"), "anything");
    }

    /// Lists for macOS only change texts that exist, and none is forgotten.
    #[test]
    fn a_mac_has_a_trash() {
        let all = parse(BULGARIAN).unwrap();
        let [english, bulgarian] = ON_MAC.map(|l| parse(l).unwrap());
        for r in english.iter().chain(&bulgarian) {
            let same = |a: &&Record| {
                (&a.english, &a.english_one, &a.context, a.message)
                    == (&r.english, &r.english_one, &r.context, r.message)
            };
            assert!(all.iter().any(|a| same(&a)), "{r:?}");
            assert_eq!(placeholders(&r.text), placeholders(&r.english), "{r:?}");
            assert_eq!(r.one.is_some(), r.english_one.is_some(), "{r:?}");
            for windows in ["Recycle", "Windows", "Explorer", "Ctrl", " PC"] {
                assert!(!r.text.contains(windows), "{r:?}");
            }
        }
        for r in all.iter().filter(|r| r.english.contains("Recycle Bin")) {
            assert!(english.iter().any(|m| m.english == r.english), "{r:?}");
        }
        // The first list wins.
        let table = Table::new(&[ON_MAC[1], BULGARIAN]);
        assert!(table.special["language"]["System"].other.contains("macOS"));
        assert_eq!(&*table.plain["Recycle Bin"].other, "Кошче");
    }

    #[test]
    fn patterns() {
        let p = "Cannot open {file}: {reason}.";
        assert_eq!(
            matches(p, "Cannot open a.txt: it is gone."),
            Some(vec![("file", "a.txt"), ("reason", "it is gone")])
        );
        assert_eq!(matches(p, "Cannot open a.txt."), None);
        assert_eq!(matches(p, "Cannot open : x."), None);
        assert_eq!(matches("no placeholder", "no placeholder"), None);
    }

    #[test]
    fn tables() {
        let good = "# note\nen: A\ntr: Б\n\nen1: {n} a\nen: {n} as\ntr1: 1\ntr: много\n";
        let records = parse(good).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].one.as_deref(), Some("1"));
        assert!(parse("en: A\n").is_err());
        assert!(parse("xx: A\n").is_err());
    }

    /// Everything about the Bulgarian table that does not need the sources.
    #[test]
    fn the_bulgarian_table_is_sound() {
        let records = parse(BULGARIAN).unwrap();
        let mut seen = std::collections::HashSet::new();
        for r in &records {
            let at = format!("bg.txt line {}: {}", r.line, r.english);
            assert!(seen.insert((&r.context, &r.english)), "twice: {at}");
            assert_eq!(
                placeholders(&r.text),
                placeholders(&r.english),
                "placeholders: {at}"
            );
            assert_eq!(r.one.is_some(), r.english_one.is_some(), "number: {at}");
            if let (Some(one), Some(english)) = (&r.one, &r.english_one) {
                let allowed = placeholders(&r.english);
                assert!(
                    placeholders(one).iter().all(|p| allowed.contains(p)),
                    "placeholders for one: {at}"
                );
                // Leaving the number out is fine, any other loss is not.
                let named = |t| {
                    let mut names: Vec<_> = placeholders(t);
                    names.retain(|n| *n != "n");
                    names.join(",")
                };
                assert_eq!(named(one), named(english), "placeholders for one: {at}");
            }
            let ends = |t: &str| t.chars().last().filter(|c| ".?!:…".contains(*c));
            assert_eq!(ends(&r.text), ends(&r.english), "end of the text: {at}");
            assert!(!r.text.contains("  ") || r.english.contains("  "), "{at}");
        }
    }
}
