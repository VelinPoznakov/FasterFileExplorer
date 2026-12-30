use crate::tags::{Tag, TagSet};
use crate::text::{contains_folded, fold_search, search_key};
use crate::view::wildcard_match;
use crate::{Entry, FileKind, date};

/// Parsed search box input. Terms are ANDed. Syntax:
/// `foo bar` (both substrings), `"exact phrase"`, `*.txt` (wildcard on whole name), `ext:rs,toml`, `kind:image`,
/// `size:>10mb`, `size:<1kb`, `size:1mb..5mb`, `date:today|yesterday|week|month|year`, `date:>2024-01-31`,
/// `date:2024-01-01..2024-02-01`, `content:needle` (file text), `is:folder|file|hidden`,
/// `tag:red`, `tag:red,blue` (one of them; also `етикет:`), and a leading `-` negates any term.
/// Malformed filters fall back to being plain name terms; parsing never fails.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Query {
    pub terms: Vec<Term>,
    /// Lower-cased `content:` needles (all must occur). Kept apart because matching them needs file I/O.
    /// They cannot be negated: `-content:x` is treated as a name term.
    pub content: Vec<String>,
    /// `tag:` terms: the item must have one tag of each. Kept apart because an entry does not know its tags.
    pub tags: Vec<TagSet>,
    /// None of these.
    pub without_tags: TagSet,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Term {
    pub negate: bool,
    pub matcher: Matcher,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Matcher {
    /// Lower-cased substring.
    Contains(String),
    /// Lower-cased wildcard over the whole name.
    Wildcard(String),
    /// Lower-cased extensions.
    Ext(Vec<String>),
    Kind(FileKind),
    /// Inclusive byte range; files only.
    Size(u64, u64),
    /// Inclusive FILETIME range on `modified`. Never includes 0 (unknown).
    Modified(u64, u64),
    IsFolder,
    IsFile,
    IsHidden,
}

impl Query {
    pub fn parse(input: &str, now: u64, utc_offset_secs: i32) -> Self {
        Self::parse_with(input, now, utc_offset_secs, &Tag::of_word)
    }
    /// `tag` knows the names of the tags.
    pub fn parse_with(
        input: &str,
        now: u64,
        utc_offset_secs: i32,
        tag: &dyn Fn(&str) -> Option<Tag>,
    ) -> Self {
        let mut query = Self::default();
        let calendar = Calendar {
            today: date::local_day(now, utc_offset_secs),
            utc_offset_secs,
        };
        for token in tokenize(input) {
            let matcher = match token.filter() {
                Some(("content", needle)) if !needle.is_empty() && !token.negate => {
                    query.content.push(search_key(needle));
                    continue;
                }
                Some(("tag", value)) => {
                    if let Some(tags) = parse_tags(value, tag) {
                        if token.negate {
                            query.without_tags = query.without_tags.or(tags);
                        } else {
                            query.tags.push(tags);
                        }
                        continue;
                    }
                    None
                }
                Some((key, value)) => parse_filter(key, value, &calendar),
                None => None,
            };
            let matcher = matcher.unwrap_or_else(|| token.name_matcher());
            query.terms.push(Term {
                negate: token.negate,
                matcher,
            });
        }
        query
    }
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
            && self.content.is_empty()
            && self.tags.is_empty()
            && self.without_tags.is_empty()
    }
    /// The `tag:` terms, for an item with these tags.
    pub fn matches_tags(&self, tags: TagSet) -> bool {
        !tags.overlaps(self.without_tags) && self.tags.iter().all(|t| tags.overlaps(*t))
    }
    /// Everything except `content`. Hot path: called for millions of entries, must not allocate for ASCII names.
    pub fn matches_meta(&self, entry: &Entry) -> bool {
        self.terms
            .iter()
            .all(|term| term.matcher.matches(entry) != term.negate)
    }
    pub fn has_date(&self) -> bool {
        self.terms.iter().any(|term| term.is_date())
    }
    /// Like `matches_meta` for an entry whose date is not known: false only if no date would make it match.
    pub fn may_match(&self, entry: &Entry) -> bool {
        self.terms
            .iter()
            .all(|term| term.is_date() || term.matcher.matches(entry) != term.negate)
    }
}

impl Term {
    fn is_date(&self) -> bool {
        matches!(self.matcher, Matcher::Modified(..))
    }
}

impl Matcher {
    pub fn matches(&self, entry: &Entry) -> bool {
        match self {
            Self::Contains(needle) => contains_folded(&entry.name, needle),
            Self::Wildcard(pattern) => wildcard_match(pattern, &entry.name),
            Self::Ext(list) => {
                let ext = entry.ext();
                !ext.is_empty()
                    && list
                        .iter()
                        .any(|want| ext.chars().map(fold_search).eq(want.chars()))
            }
            Self::Kind(kind) => FileKind::of(entry) == *kind,
            Self::Size(min, max) => !entry.is_dir() && (*min..=*max).contains(&entry.size),
            Self::Modified(min, max) => (*min..=*max).contains(&entry.modified),
            Self::IsFolder => entry.is_dir(),
            Self::IsFile => !entry.is_dir(),
            Self::IsHidden => entry.is_hidden(),
        }
    }
}

/// Understood like `tag`, whatever the language of the program is.
pub const TAG_IN_BULGARIAN: &str = "етикет";

/// One or several with commas between them. All must be known.
fn parse_tags(value: &str, tag: &dyn Fn(&str) -> Option<Tag>) -> Option<TagSet> {
    if let Some(one) = tag(value) {
        return Some(one.into());
    }
    let mut all = TagSet::NONE;
    for word in value.split(',').filter(|w| !w.trim().is_empty()) {
        all = all.or(tag(word)?.into());
    }
    (!all.is_empty()).then_some(all)
}

#[derive(Debug, PartialEq)]
struct Token {
    negate: bool,
    /// Without quotes.
    text: String,
    /// Started with a quote: always a literal phrase.
    phrase: bool,
    /// Position in `text` of the ':' that ends a possible filter name.
    colon: Option<usize>,
}

impl Token {
    /// (lower-cased filter name, value as typed)
    fn filter(&self) -> Option<(&'static str, &str)> {
        let colon = self.colon?;
        let name = &self.text[..colon];
        let known = ["ext", "kind", "size", "date", "content", "is", "tag"]
            .into_iter()
            .find(|k| k.eq_ignore_ascii_case(name))
            .or_else(|| (search_key(name) == TAG_IN_BULGARIAN).then_some("tag"))?;
        Some((known, &self.text[colon + 1..]))
    }

    fn name_matcher(&self) -> Matcher {
        let text = search_key(&self.text);
        if !self.phrase && text.contains(['*', '?']) {
            Matcher::Wildcard(text)
        } else {
            Matcher::Contains(text)
        }
    }
}

/// Split at blanks outside quotes. An unclosed quote reaches to the end of the input.
fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut rest = input.trim_start();
    while !rest.is_empty() {
        let negated = rest
            .strip_prefix('-')
            .filter(|r| r.starts_with(|c: char| !c.is_whitespace()));
        let negate = negated.is_some();
        rest = negated.unwrap_or(rest);

        let phrase = rest.starts_with('"');
        let (mut text, mut colon, mut quoted) = (String::new(), None, false);
        let mut end = rest.len();
        for (i, c) in rest.char_indices() {
            match c {
                '"' if phrase && quoted => {
                    end = i + 1;
                    break;
                }
                '"' => quoted = !quoted,
                c if c.is_whitespace() && !quoted => {
                    end = i;
                    break;
                }
                c => {
                    if c == ':' && colon.is_none() && !quoted {
                        colon = Some(text.len());
                    }
                    text.push(c);
                }
            }
        }
        rest = rest[end..].trim_start();
        if !text.is_empty() {
            tokens.push(Token {
                negate,
                text,
                phrase,
                colon,
            });
        }
    }
    tokens
}

/// `None` when the value makes no sense for the filter.
fn parse_filter(key: &str, value: &str, calendar: &Calendar) -> Option<Matcher> {
    match key {
        "ext" => {
            let list: Vec<String> = value
                .split([',', ';'])
                .map(|e| search_key(e.trim().trim_start_matches('.')))
                .filter(|e| !e.is_empty())
                .collect();
            (!list.is_empty()).then_some(Matcher::Ext(list))
        }
        "kind" => parse_kind(value).map(Matcher::Kind),
        "size" => {
            let single = parse_size(value.strip_prefix('=').unwrap_or(value));
            let exact = |v: &str| parse_size(v).map(|(bytes, _)| (bytes, bytes));
            single
                .or_else(|| parse_range(value, exact))
                .map(|(min, max)| Matcher::Size(min, max))
        }
        "date" => {
            let (first, last) = parse_range(value, |v| calendar.parse_days(v))?;
            let start = |day| date::day_start(day, calendar.utc_offset_secs);
            // From here on both ends are ticks; 0 stands for "unknown" and must never match.
            let min = if first == i64::MIN {
                1
            } else {
                start(first).max(1)
            };
            let max = if last == i64::MAX {
                u64::MAX
            } else {
                start(last + 1).saturating_sub(1)
            };
            Some(Matcher::Modified(min, max))
        }
        "is" => match value.to_ascii_lowercase().as_str() {
            "folder" | "dir" | "directory" => Some(Matcher::IsFolder),
            "file" => Some(Matcher::IsFile),
            "hidden" => Some(Matcher::IsHidden),
            _ => None,
        },
        _ => None,
    }
}

fn parse_kind(value: &str) -> Option<FileKind> {
    let value = value.to_ascii_lowercase();
    let singular = value.strip_suffix('s').unwrap_or(&value);
    let alias = match singular {
        "picture" | "photo" => FileKind::Image,
        "movie" => FileKind::Video,
        "music" | "sound" => FileKind::Audio,
        "doc" => FileKind::Document,
        "zip" => FileKind::Archive,
        "program" | "app" => FileKind::Executable,
        "link" => FileKind::Shortcut,
        _ => {
            return FileKind::ALL
                .into_iter()
                .find(|k| k.label().eq_ignore_ascii_case(singular));
        }
    };
    Some(alias)
}

/// Integers with the bounds and neighbours that open and exclusive ranges need.
trait Bound: Copy + Ord {
    const MIN: Self;
    const MAX: Self;
    fn before(self) -> Option<Self>;
    fn after(self) -> Option<Self>;
}

macro_rules! impl_bound {
    ($($t:ty),*) => {$(
        impl Bound for $t {
            const MIN: Self = <$t>::MIN;
            const MAX: Self = <$t>::MAX;
            fn before(self) -> Option<Self> {
                self.checked_sub(1)
            }
            fn after(self) -> Option<Self> {
                self.checked_add(1)
            }
        }
    )*};
}
impl_bound!(u64, i64);

/// `>a`, `>=a`, `<a`, `<=a`, `a..b`, `a..`, `..b`, `=a` or `a`, as an inclusive range. A single value such as "5mb" or
/// "2024" is itself a range; comparisons refer to its near or far end. Ranges nothing can satisfy (`size:<0`) are
/// returned with min > max.
fn parse_range<T: Bound>(value: &str, parse: impl Fn(&str) -> Option<(T, T)>) -> Option<(T, T)> {
    let nothing = (T::MAX, T::MIN);
    let parse = |v: &str| parse(v.trim());
    if let Some(v) = value.strip_prefix(">=") {
        return Some((parse(v)?.0, T::MAX));
    }
    if let Some(v) = value.strip_prefix("<=") {
        return Some((T::MIN, parse(v)?.1));
    }
    if let Some(v) = value.strip_prefix('>') {
        return Some(parse(v)?.1.after().map_or(nothing, |min| (min, T::MAX)));
    }
    if let Some(v) = value.strip_prefix('<') {
        return Some(parse(v)?.0.before().map_or(nothing, |max| (T::MIN, max)));
    }
    if let Some((from, to)) = value.split_once("..") {
        return match (from.trim().is_empty(), to.trim().is_empty()) {
            (true, true) => None,
            (true, false) => Some((T::MIN, parse(to)?.1)),
            (false, true) => Some((parse(from)?.0, T::MAX)),
            (false, false) => {
                let (a, b) = (parse(from)?, parse(to)?);
                Some((a.0.min(b.0), a.1.max(b.1)))
            }
        };
    }
    parse(value.strip_prefix('=').unwrap_or(value))
}

/// Exact number of bytes, and the last size that still reads as the same number ("5mb": just under 6 MB, "1.5kb": just
/// under 1.6 KB). The latter makes `size:5mb` useful; comparisons and ranges use the exact value.
fn parse_size(text: &str) -> Option<(u64, u64)> {
    let digits = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let shift = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kb" => 10,
        "m" | "mb" => 20,
        "g" | "gb" => 30,
        "t" | "tb" => 40,
        _ => return None,
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if number.is_empty() || whole.is_empty() || fraction.contains('.') {
        return None;
    }
    let mut bytes = whole.parse::<u64>().ok()?.checked_mul(1 << shift)?;
    let mut step = 1u64 << shift;
    if !fraction.is_empty() {
        let part = format!("0.{fraction}").parse::<f64>().ok()? * step as f64;
        bytes = bytes.checked_add(part as u64)?;
        step = fraction.bytes().fold(step, |s, _| s / 10).max(1);
    }
    Some((bytes, bytes.saturating_add(step - 1)))
}

struct Calendar {
    /// Local day number.
    today: i64,
    utc_offset_secs: i32,
}

impl Calendar {
    /// First and last day of `today`, `yesterday`, `week`, `month`, `year`, `2024`, `2024-01` or `2024-01-31`.
    fn parse_days(&self, text: &str) -> Option<(i64, i64)> {
        let (year, month, _) = date::date_from_day(self.today);
        let whole_month = |y, m| {
            let first = date::day_from_date(y, m, 1);
            (first, first + i64::from(date::days_in_month(y, m)) - 1)
        };
        let whole_year = |y| (date::day_from_date(y, 1, 1), date::day_from_date(y, 12, 31));
        match text.to_ascii_lowercase().as_str() {
            "today" => return Some((self.today, self.today)),
            "yesterday" => return Some((self.today - 1, self.today - 1)),
            "week" => {
                let monday = self.today - i64::from(date::weekday(self.today));
                return Some((monday, monday + 6));
            }
            "month" => return Some(whole_month(year, month)),
            "year" => return Some(whole_year(year)),
            _ => {}
        }
        let mut parts = text.split('-');
        let year = number(parts.next()?, 4, 4).filter(|y| *y >= 1601)? as i32;
        let Some(month) = parts.next() else {
            return Some(whole_year(year));
        };
        let month = number(month, 1, 2).filter(|m| (1..=12).contains(m))?;
        let Some(day) = parts.next() else {
            return Some(whole_month(year, month));
        };
        let day =
            number(day, 1, 2).filter(|d| (1..=date::days_in_month(year, month)).contains(d))?;
        let day = date::day_from_date(year, month, day);
        parts.next().is_none().then_some((day, day))
    }
}

fn number(text: &str, min_len: usize, max_len: usize) -> Option<u32> {
    let well_formed =
        (min_len..=max_len).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    if well_formed { text.parse().ok() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{ATTR_DIRECTORY, ATTR_HIDDEN};
    use crate::format::filetime_from_unix;
    use crate::testutil::Rng;

    /// Thursday 2024-03-14, 23:30 UTC; at +02:00 it is already Friday the 15th.
    const NOW: u64 = filetime_from_unix(1_710_459_000);
    const OFFSET: i32 = 7200;

    fn parse(input: &str) -> Query {
        Query::parse(input, NOW, OFFSET)
    }
    fn single(input: &str) -> Matcher {
        let q = parse(input);
        assert_eq!((q.terms.len(), q.content.len()), (1, 0), "{input}: {q:?}");
        assert!(!q.terms[0].negate, "{input}");
        q.terms[0].matcher.clone()
    }
    fn contains(s: &str) -> Matcher {
        Matcher::Contains(s.into())
    }
    fn file(name: &str, size: u64, modified: u64) -> Entry {
        Entry::new(name.as_ref(), 0, size, modified, 0)
    }
    fn matches(input: &str, name: &str) -> bool {
        parse(input).matches_meta(&file(name, 0, 0))
    }

    #[test]
    fn terms_and_quotes() {
        assert!(parse("").is_empty() && parse("  \t ").is_empty() && parse("\"\"").is_empty());
        let q = parse(r#"  Foo "Exact  Phrase" -bar -"no no" *.TXT "#);
        let terms: Vec<_> = q.terms.into_iter().map(|t| (t.negate, t.matcher)).collect();
        let expected = [
            (false, contains("foo")),
            (false, contains("exact  phrase")),
            (true, contains("bar")),
            (true, contains("no no")),
            (false, Matcher::Wildcard("*.txt".into())),
        ];
        assert_eq!(terms, expected);
        assert_eq!(single("\"ext:rs\""), contains("ext:rs"));
        assert_eq!(single("\"a*b\""), contains("a*b"));
        assert_eq!(single("\"open end"), contains("open end"));
        assert_eq!(single("-"), contains("-"));
        assert_eq!(single("ДОМ"), contains("дом"));
        assert!(parse("--x").terms[0].negate);
        assert_eq!(parse("a - b").terms.len(), 3);
        assert_eq!(parse("\"a\"b").terms.len(), 2);
    }

    #[test]
    fn content_is_kept_apart() {
        let q = parse(r#"content:"Hello World" content:X foo"#);
        assert_eq!(q.content, ["hello world", "x"]);
        assert_eq!(q.terms.len(), 1);
        assert!(!parse("content:x").is_empty());
        assert_eq!(single("content:"), contains("content:"));
        let q = parse("-content:x");
        assert!(q.content.is_empty() && q.terms[0].negate);
    }

    #[test]
    fn tags_are_kept_apart() {
        let set = |tags: &[Tag]| tags.iter().fold(TagSet::NONE, |s, t| s.or((*t).into()));
        let q = parse("tag:red report -TAG:blue етикет:жълт,Зелено");
        assert_eq!(q.tags, [set(&[Tag::Red]), set(&[Tag::Yellow, Tag::Green])]);
        assert_eq!(q.without_tags, set(&[Tag::Blue]));
        assert_eq!(q.terms.len(), 1);
        assert!(q.matches_tags(set(&[Tag::Red, Tag::Green])));
        assert!(!q.matches_tags(set(&[Tag::Red])));
        assert!(!q.matches_tags(set(&[Tag::Red, Tag::Green, Tag::Blue])));
        assert!(!parse("tag:red").is_empty() && !parse("-tag:red").is_empty());
        for (input, tag) in [
            ("Етикет:червен", Tag::Red),
            ("ЕТИКЕТ:Синьо", Tag::Blue),
            ("tag:gray", Tag::Grey),
            ("tag:лилаво", Tag::Purple),
            ("tag:\"red\"", Tag::Red),
        ] {
            assert_eq!(parse(input).tags, [set(&[tag])], "{input}");
        }
        // Unknown ones are plain text.
        for input in ["tag:", "tag:nothing", "tag:,", "tag:red,nothing", "етикет:"] {
            assert_eq!(single(input), contains(input));
        }
        let named = |word: &str| (word == "Very urgent").then_some(Tag::Orange);
        let q = Query::parse_with("tag:\"Very urgent\"", NOW, OFFSET, &named);
        assert_eq!(q.tags, [set(&[Tag::Orange])]);
    }

    #[test]
    fn filters() {
        assert_eq!(
            single("ext:RS,.toml;;Md"),
            Matcher::Ext(vec!["rs".into(), "toml".into(), "md".into()])
        );
        assert_eq!(single("KIND:Images"), Matcher::Kind(FileKind::Image));
        assert_eq!(single("kind:folder"), Matcher::Kind(FileKind::Folder));
        assert_eq!(single("kind:music"), Matcher::Kind(FileKind::Audio));
        assert_eq!(single("is:folder"), Matcher::IsFolder);
        assert_eq!(single("is:FILE"), Matcher::IsFile);
        assert_eq!(single("is:hidden"), Matcher::IsHidden);
    }

    #[test]
    fn malformed_filters_are_name_terms() {
        for input in [
            "ext:",
            "ext:,",
            "kind:",
            "kind:nonsense",
            "size:",
            "size:big",
            "size:1..2..3",
            "size:-5",
            "size:1e5",
            "size:..",
            "size:.5",
            "size:1.2.3",
            "size:99999999999999999999",
            "size:99999999tb",
            "size:>",
            "date:",
            "date:2024-13",
            "date:2024-02-30",
            "date:24-01-01",
            "date:2024-1-1-1",
            "date:1600",
            "date:>",
            "date:2024-01-01..",
            "is:",
            "is:what",
            "foo:bar",
            ":x",
            "c:",
        ] {
            if input == "date:2024-01-01.." {
                assert!(matches!(single(input), Matcher::Modified(_, u64::MAX)));
            } else {
                assert_eq!(single(input), contains(input));
            }
        }
        assert_eq!(single("size:?"), Matcher::Wildcard("size:?".into()));
    }

    #[test]
    fn sizes() {
        const MB: u64 = 1 << 20;
        for (input, min, max) in [
            ("size:>10mb", 10 * MB + 1, u64::MAX),
            ("size:>=10MB", 10 * MB, u64::MAX),
            ("size:<1kb", 0, 1023),
            ("size:<=1k", 0, 1024),
            ("size:1mb..5mb", MB, 5 * MB),
            ("size:5mb..1mb", MB, 5 * MB),
            ("size:1mb..", MB, u64::MAX),
            ("size:..1mb", 0, MB),
            ("size:100", 100, 100),
            ("size:=100b", 100, 100),
            ("size:5mb", 5 * MB, 6 * MB - 1),
            ("size:>1.5gb", (3 << 29) + 1, u64::MAX),
            ("size:1.5kb", 1536, 1536 + 101),
            ("size:>=2tb", 2 << 40, u64::MAX),
            ("size:\"> 1kb\"", 1025, u64::MAX),
        ] {
            assert_eq!(single(input), Matcher::Size(min, max), "{input}");
        }
        assert!(!matches("size:<0", "empty"));
        assert!(!parse(&format!("size:>{}", u64::MAX)).matches_meta(&file("a", u64::MAX, 0)));
        let folder = Entry::new("d".as_ref(), ATTR_DIRECTORY, 0, 0, 0);
        assert!(!parse("size:<1kb").matches_meta(&folder));
        assert!(parse("size:<1kb").matches_meta(&file("f", 1023, 0)));
    }

    #[test]
    fn dates() {
        let start = |y, m, d| date::day_start(date::day_from_date(y, m, d), OFFSET);
        for (input, from, to) in [
            ("date:today", start(2024, 3, 15), start(2024, 3, 16)),
            ("date:Yesterday", start(2024, 3, 14), start(2024, 3, 15)),
            ("date:week", start(2024, 3, 11), start(2024, 3, 18)),
            ("date:month", start(2024, 3, 1), start(2024, 4, 1)),
            ("date:year", start(2024, 1, 1), start(2025, 1, 1)),
            ("date:2024-02-29", start(2024, 2, 29), start(2024, 3, 1)),
            ("date:2024-2", start(2024, 2, 1), start(2024, 3, 1)),
            ("date:2023", start(2023, 1, 1), start(2024, 1, 1)),
            (
                "date:2024-01-01..2024-02-01",
                start(2024, 1, 1),
                start(2024, 2, 2),
            ),
            (
                "date:2024-02..2024-01",
                start(2024, 1, 1),
                start(2024, 3, 1),
            ),
            ("date:2024-01..today", start(2024, 1, 1), start(2024, 3, 16)),
        ] {
            assert_eq!(single(input), Matcher::Modified(from, to - 1), "{input}");
        }
        assert_eq!(
            single("date:>2024-01-31"),
            Matcher::Modified(start(2024, 2, 1), u64::MAX)
        );
        assert_eq!(
            single("date:>=2024-01-31"),
            Matcher::Modified(start(2024, 1, 31), u64::MAX)
        );
        assert_eq!(
            single("date:<2024-01-31"),
            Matcher::Modified(1, start(2024, 1, 31) - 1)
        );
        assert_eq!(
            single("date:<=2024"),
            Matcher::Modified(1, start(2025, 1, 1) - 1)
        );
        assert!(!matches("date:<2024", "unknown date"));
        assert!(!matches("date:>1601", "unknown date"));
        assert!(matches("-date:<2024", "unknown date"));
    }

    #[test]
    fn matching() {
        assert!(matches("foo bar", "BAR and Foo.txt"));
        assert!(!matches("foo bar", "foo.txt"));
        assert!(!matches("foo -txt", "foo.txt"));
        assert!(matches("*.txt", "A.TXT"));
        assert!(!matches("*.txt", "a.txt.zip"));
        assert!(matches("ext:jpg,png", "a.PNG"));
        assert!(!matches("ext:jpg", "jpg"));
        assert!(matches("-ext:jpg", "jpg"));
        assert!(matches("ext:жж", "a.ЖЖ"));
        assert!(matches("доклад", "Годишен ДОКЛАД.docx"));
        assert!(matches("kind:image", "x.webp"));
        assert!(matches("", "anything"));
        let hidden = Entry::new("d.txt".as_ref(), ATTR_DIRECTORY | ATTR_HIDDEN, 0, 0, 0);
        assert!(parse("is:hidden is:folder").matches_meta(&hidden));
        assert!(!parse("is:file").matches_meta(&hidden));
        assert!(!parse("ext:txt").matches_meta(&hidden));
    }

    #[test]
    fn arbitrary_input_never_panics() {
        let alphabet: Vec<char> = "extsizedakn:\"-.<>=*?0129 mbg,;жİ\u{0}".chars().collect();
        let mut rng = Rng::new(21);
        for _ in 0..30_000 {
            let mut input = rng
                .pick(&["", "size:", "date:", "ext:", "-", "date:2024-"])
                .to_owned();
            input.push_str(&rng.string(&alphabet, 12));
            let now = rng.pick(&[0, NOW, u64::MAX]);
            Query::parse(&input, now, OFFSET).matches_meta(&file(
                &rng.string(&alphabet, 8),
                rng.next(),
                rng.next(),
            ));
        }
    }
}
