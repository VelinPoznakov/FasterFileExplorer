use crate::date;
use crate::i18n::{msg, tr, trf};
use crate::location::{identity, os_key};
use crate::text::{fold_name, fold_search, name_key};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// NTFS limit, in UTF-16 units.
const MAX_NAME: usize = 255;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    /// One of `\ / : * ? " < > |` or a control character.
    IllegalChar(char),
    /// CON, NUL, COM1... (also with an extension).
    Reserved,
    TrailingDotOrSpace,
    TooLong,
}

impl std::fmt::Display for NameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str(tr("Type a name")),
            Self::IllegalChar(c) if c.is_control() => {
                f.write_str(tr("A name can't contain control characters"))
            }
            Self::IllegalChar(_) => f.write_str(tr(
                "A name can't contain any of these characters: \\ / : * ? \" < > |",
            )),
            Self::Reserved => f.write_str(tr("This name is reserved by Windows")),
            Self::TrailingDotOrSpace => f.write_str(tr("A name can't end with a dot or a space")),
            Self::TooLong => f.write_str(&trf(
                "The name is too long (at most {max} characters)",
                &[("max", &MAX_NAME)],
            )),
        }
    }
}

impl std::error::Error for NameError {}

pub fn validate_name(name: &str) -> Result<(), NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if let Some(c) = name
        .chars()
        .find(|c| r#"\/:*?"<>|"#.contains(*c) || c.is_control())
    {
        return Err(NameError::IllegalChar(c));
    }
    if name.ends_with(['.', ' ']) {
        return Err(NameError::TrailingDotOrSpace);
    }
    if is_reserved(name) {
        return Err(NameError::Reserved);
    }
    if utf16_len(name) > MAX_NAME {
        return Err(NameError::TooLong);
    }
    Ok(())
}

/// Device names, which Windows reserves with any extension and with blanks before the dot.
pub(crate) fn is_reserved(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|r| base.eq_ignore_ascii_case(r))
    {
        return true;
    }
    let mut chars = base.chars();
    let Some(port) = chars.next_back() else {
        return false;
    };
    let device = chars.as_str();
    matches!(port, '0'..='9' | '¹' | '²' | '³')
        && (device.eq_ignore_ascii_case("COM") || device.eq_ignore_ascii_case("LPT"))
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Byte range to preselect when renaming: the stem for files, everything for folders and dotfiles.
pub fn stem_range(name: &str, is_dir: bool) -> std::ops::Range<usize> {
    match name.rfind('.') {
        Some(dot) if dot > 0 && !is_dir => 0..dot,
        _ => 0..name.len(),
    }
}

/// (stem, extension without dot); the extension is empty for folders and dotfiles.
fn split_name(name: &str, is_dir: bool) -> (&str, &str) {
    let stem = stem_range(name, is_dir).end;
    (&name[..stem], name.get(stem + 1..).unwrap_or(""))
}

fn with_ext(stem: &str, ext: &str) -> String {
    if ext.is_empty() {
        stem.to_owned()
    } else {
        format!("{stem}.{ext}")
    }
}

/// First free name in Explorer style: "New folder", "New folder (2)", ... (extension kept). `exists` is case-insensitive.
pub fn unique_name(wanted: &str, is_dir: bool, exists: &dyn Fn(&str) -> bool) -> String {
    if !exists(wanted) {
        return wanted.to_owned();
    }
    let stem_end = stem_range(wanted, is_dir).end;
    let (stem, dot_ext) = wanted.split_at(stem_end);
    let mut n = 2u64;
    loop {
        let suffix = format!(" ({n}){dot_ext}");
        // Shorten the stem rather than produce a name that cannot be created.
        let mut stem = stem;
        while utf16_len(stem) + utf16_len(&suffix) > MAX_NAME && !stem.is_empty() {
            stem = &stem[..stem.floor_char_boundary(stem.len() - 1)];
        }
        let name = format!("{stem}{suffix}");
        if !exists(&name) {
            return name;
        }
        n += 1;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BulkRule {
    /// Explorer multi-rename: "base (1).ext", "base (2).ext"...
    Numbered { base: String },
    /// Tokens: {name} {ext} {n} {n:3} (zero-padded) {date} (yyyy-mm-dd, modified, local)
    ///
    /// `{name}` is the stem and `{ext}` has no dot. Without an `{ext}` token the original extension is appended, so a
    /// template cannot strip file types by accident.
    Template { template: String, start: u32 },
    /// Literal text; an empty `find` changes nothing.
    FindReplace {
        find: String,
        replace: String,
        case_sensitive: bool,
        include_ext: bool,
    },
    /// Changes the stem only; the extension keeps its case.
    Case { mode: CaseMode },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseMode {
    Lower,
    Upper,
    Title,
}

#[derive(Clone, Debug)]
pub struct BulkItem {
    pub path: PathBuf,
    pub is_dir: bool,
    /// FILETIME.
    pub modified: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkPreview {
    pub path: PathBuf,
    pub new_name: String,
    /// Invalid name, duplicate target within the batch, or collision with `existing`.
    pub problem: Option<String>,
}

/// Compute new names. `existing` tests whether a sibling *outside the batch* already uses that name in the item's folder.
pub fn plan_bulk(
    items: &[BulkItem],
    rule: &BulkRule,
    utc_offset_secs: i32,
    existing: &dyn Fn(&Path, &str) -> bool,
) -> Vec<BulkPreview> {
    let mut previews: Vec<BulkPreview> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let old = leaf(&item.path);
            // A lossy name cannot be carried over faithfully.
            let (new_name, problem) = match old.to_str() {
                Some(old) => (apply_rule(rule, old, item, index, utc_offset_secs), None),
                None => (
                    old.to_string_lossy().into_owned(),
                    Some(tr("The name contains invalid characters").to_owned()),
                ),
            };
            BulkPreview {
                path: item.path.clone(),
                new_name,
                problem,
            }
        })
        .collect();

    let slots: Vec<Slot> = previews.iter().map(Slot::of).collect();
    let mut wanted: HashMap<(&[Vec<u8>], &[u8]), usize> = HashMap::new();
    for slot in &slots {
        *wanted.entry(slot.target()).or_default() += 1;
    }
    let current: HashSet<_> = slots.iter().map(Slot::source).collect();
    for (preview, slot) in previews.iter_mut().zip(&slots) {
        if preview.problem.is_some() || slot.unchanged {
            continue;
        }
        let dir = preview.path.parent().unwrap_or(Path::new(""));
        preview.problem = if let Err(e) = validate_name(&preview.new_name) {
            Some(e.to_string())
        } else if wanted[&slot.target()] > 1 {
            Some(tr("Another selected item would get the same name").to_owned())
        } else if !current.contains(&slot.target()) && existing(dir, &preview.new_name) {
            Some(tr(EXISTS).to_owned())
        } else {
            None
        };
    }
    for index in blocked(&previews, &slots) {
        previews[index].problem = Some(tr(EXISTS).to_owned());
    }
    previews
}

const EXISTS: &str = msg("An item with this name already exists");

fn leaf(path: &Path) -> &std::ffi::OsStr {
    path.file_name().unwrap_or_default()
}

/// Folded folder, current name and new name of a batch member.
struct Slot {
    dir: Vec<Vec<u8>>,
    old: Vec<u8>,
    new: Vec<u8>,
    unchanged: bool,
}

impl Slot {
    fn of(preview: &BulkPreview) -> Self {
        let old = leaf(&preview.path);
        Self {
            dir: identity(preview.path.parent().unwrap_or(Path::new(""))),
            old: os_key(old),
            new: name_key(&preview.new_name).into_bytes(),
            unchanged: old.to_str() == Some(&preview.new_name),
        }
    }
    fn source(&self) -> (&[Vec<u8>], &[u8]) {
        (&self.dir, &self.old)
    }
    fn target(&self) -> (&[Vec<u8>], &[u8]) {
        (&self.dir, &self.new)
    }
}

/// Items without a problem of their own whose new name is held by a member that stays put. An item that turns out to be
/// blocked stays put as well, which may block the next one.
fn blocked(previews: &[BulkPreview], slots: &[Slot]) -> Vec<usize> {
    let mut wanted_by: HashMap<_, Vec<usize>> = HashMap::new();
    for (i, slot) in slots.iter().enumerate().filter(|(_, s)| !s.unchanged) {
        wanted_by.entry(slot.target()).or_default().push(i);
    }
    let mut stays: Vec<bool> = previews
        .iter()
        .zip(slots)
        .map(|(p, s)| p.problem.is_some() || s.unchanged)
        .collect();
    let mut queue: Vec<usize> = (0..slots.len()).filter(|&i| stays[i]).collect();
    let mut found = Vec::new();
    while let Some(stay) = queue.pop() {
        for &i in wanted_by.get(&slots[stay].source()).into_iter().flatten() {
            if !stays[i] {
                stays[i] = true;
                found.push(i);
                queue.push(i);
            }
        }
    }
    found
}

fn apply_rule(
    rule: &BulkRule,
    old: &str,
    item: &BulkItem,
    index: usize,
    utc_offset_secs: i32,
) -> String {
    let (stem, ext) = split_name(old, item.is_dir);
    match rule {
        BulkRule::Numbered { base } => {
            with_ext(format!("{} ({})", base.trim(), index + 1).trim_start(), ext)
        }
        BulkRule::Template { template, start } => {
            let date = if item.modified == 0 {
                String::new()
            } else {
                date::iso_date(item.modified, utc_offset_secs)
            };
            expand_template(template, stem, ext, u64::from(*start) + index as u64, &date)
        }
        BulkRule::FindReplace {
            find,
            replace,
            case_sensitive,
            include_ext,
        } => {
            if *include_ext {
                replace_all(old, find, replace, *case_sensitive)
            } else {
                with_ext(&replace_all(stem, find, replace, *case_sensitive), ext)
            }
        }
        BulkRule::Case { mode } => {
            let stem = match mode {
                CaseMode::Lower => stem.to_lowercase(),
                CaseMode::Upper => stem.to_uppercase(),
                CaseMode::Title => title_case(stem),
            };
            with_ext(&stem, ext)
        }
    }
}

/// Unknown or malformed tokens stay as typed.
fn expand_template(template: &str, stem: &str, ext: &str, n: u64, date: &str) -> String {
    let mut out = String::new();
    let mut has_ext = false;
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let token = rest.find('}').map(|close| &rest[1..close]);
        let width = |t: &str| {
            t.strip_prefix("n:")?
                .parse::<usize>()
                .ok()
                .filter(|w| (1..=20).contains(w))
        };
        match token {
            Some("name") => out.push_str(stem),
            Some("date") => out.push_str(date),
            Some("n") => out.push_str(&n.to_string()),
            Some("ext") => {
                has_ext = true;
                if ext.is_empty() && out.ends_with('.') {
                    out.pop();
                }
                out.push_str(ext);
            }
            Some(t) if width(t).is_some() => {
                out.push_str(&format!("{n:0w$}", w = width(t).unwrap_or(1)))
            }
            _ => {
                out.push('{');
                rest = &rest[1..];
                continue;
            }
        }
        rest = &rest[token.map_or(0, str::len) + 2..];
    }
    out.push_str(rest);
    if has_ext { out } else { with_ext(&out, ext) }
}

fn replace_all(text: &str, find: &str, replace: &str, case_sensitive: bool) -> String {
    if find.is_empty() {
        return text.to_owned();
    }
    if case_sensitive {
        return text.replace(find, replace);
    }
    let find: String = find.chars().map(fold_search).collect();
    let mut out = String::new();
    let mut rest = text;
    while let Some(hit) = crate::text::find_folded(rest, &find) {
        out.push_str(&rest[..hit.start]);
        out.push_str(replace);
        rest = &rest[hit.end..];
    }
    out + rest
}

/// "hELLO wORLD's end" -> "Hello World's End"
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_word = false;
    for c in text.chars() {
        if in_word {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        in_word = c.is_alphanumeric() || (in_word && matches!(c, '\'' | '’'));
    }
    out
}

/// Order renames so chains (a->b, b->c) and cycles (a<->b, via a temporary name) work without collisions.
/// Items whose name does not change are dropped. A case-only change (a -> A) is a plain rename.
///
/// Items with a `problem` are left out, and so is everything that would then collide with them. Contents of a folder are
/// renamed before the folder itself, so all paths are valid when their turn comes.
pub fn sequence(previews: &[BulkPreview]) -> Vec<(PathBuf, String)> {
    let slots: Vec<Slot> = previews.iter().map(Slot::of).collect();
    let mut skip = vec![false; previews.len()];
    for index in blocked(previews, &slots) {
        skip[index] = true;
    }
    let mut sources = HashSet::new();
    let mut targets = HashMap::new();
    let mut active = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let duplicate = !sources.insert(slot.source());
        if skip[i] || duplicate || slot.unchanged || previews[i].problem.is_some() {
            continue;
        }
        if targets.contains_key(&slot.target()) {
            // Only reachable when the caller ignored `plan_bulk`'s verdict: rename neither rather than guess.
            return Vec::new();
        }
        targets.insert(slot.target(), i);
        active.push(i);
    }

    // Deepest folders first; the stable sort keeps the visible order otherwise.
    active.sort_by_key(|&i| std::cmp::Reverse(slots[i].dir.len()));

    let holder: HashMap<_, usize> = active.iter().map(|&i| (slots[i].source(), i)).collect();
    let is_free = |i: usize, done: &[bool]| {
        holder
            .get(&slots[i].target())
            .is_none_or(|&h| h == i || done[h])
    };
    let mut done = vec![false; previews.len()];
    let mut steps = Vec::with_capacity(active.len());
    let depth_groups = active.chunk_by(|&a, &b| slots[a].dir.len() == slots[b].dir.len());
    for group in depth_groups {
        // A finished item frees its old name for the one waiting for it.
        let finish_chain =
            |start: usize, done: &mut Vec<bool>, steps: &mut Vec<(PathBuf, String)>| {
                let mut next = Some(start);
                while let Some(i) = next.filter(|&i| !done[i]) {
                    done[i] = true;
                    steps.push((previews[i].path.clone(), previews[i].new_name.clone()));
                    next = targets.get(&slots[i].source()).copied();
                }
            };
        for &i in group {
            if !done[i] && is_free(i, &done) {
                finish_chain(i, &mut done, &mut steps);
            }
        }
        // Only cycles are left: park one member, run the others, then bring it to its final name.
        for &i in group {
            if done[i] {
                continue;
            }
            let parked = temporary_name(&slots, steps.len());
            steps.push((previews[i].path.clone(), parked.clone()));
            done[i] = true;
            if let Some(&next) = targets.get(&slots[i].source()) {
                finish_chain(next, &mut done, &mut steps);
            }
            steps.push((
                previews[i].path.with_file_name(parked),
                previews[i].new_name.clone(),
            ));
        }
    }
    steps
}

/// A name no batch member has or wants. Other files are extremely unlikely to match; if one did, that rename would fail
/// without overwriting anything.
fn temporary_name(slots: &[Slot], step: usize) -> String {
    use std::hash::{BuildHasher, RandomState};
    let state = RandomState::new();
    (0u64..)
        .map(|attempt| format!("~rename-{:016x}.tmp", state.hash_one((step, attempt))))
        .find(|name| {
            let key: Vec<u8> = name.chars().map(fold_name).collect::<String>().into_bytes();
            !slots.iter().any(|s| s.old == key || s.new == key)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::filetime_from_unix;
    use crate::testutil::{self, Rng};

    #[test]
    fn names_are_validated() {
        for ok in [
            "a",
            "New folder",
            ".gitignore",
            "a.b.c",
            " lead",
            "COM",
            "COM10",
            "CONSOLE",
            "nul_",
            "LPTx",
            "ß",
            "日本",
        ] {
            assert_eq!(validate_name(ok), Ok(()), "{ok}");
        }
        for reserved in [
            "con",
            "PRN",
            "Aux.txt",
            "nul",
            "NUL.tar.gz",
            "COM0",
            "com1",
            "COM9.log",
            "LPT0",
            "lpt9",
            "COM¹",
            "LPT².x",
            "com³",
            "CONIN$",
            "conout$",
            "con .txt",
        ] {
            assert_eq!(
                validate_name(reserved),
                Err(NameError::Reserved),
                "{reserved}"
            );
        }
        for c in r#"\/:*?"<>|"#.chars().chain(['\0', '\t', '\u{1f}']) {
            assert_eq!(
                validate_name(&format!("a{c}b")),
                Err(NameError::IllegalChar(c))
            );
        }
        assert_eq!(validate_name(""), Err(NameError::Empty));
        for bad in [" ", ".", "..", "a.", "a ", "con."] {
            assert_eq!(
                validate_name(bad),
                Err(NameError::TrailingDotOrSpace),
                "{bad:?}"
            );
        }
        assert_eq!(validate_name(&"д".repeat(255)), Ok(()));
        assert_eq!(validate_name(&"д".repeat(256)), Err(NameError::TooLong));
        assert_eq!(validate_name(&"😀".repeat(127)), Ok(()));
        assert_eq!(validate_name(&"😀".repeat(128)), Err(NameError::TooLong));
        assert!(NameError::IllegalChar('?').to_string().contains('?'));
    }

    #[test]
    fn stems() {
        assert_eq!(stem_range("photo.jpg", false), 0..5);
        assert_eq!(stem_range("a.tar.gz", false), 0..5);
        assert_eq!(stem_range("photo.jpg", true), 0..9);
        assert_eq!(stem_range(".gitignore", false), 0..10);
        assert_eq!(stem_range("Makefile", false), 0..8);
        assert_eq!(stem_range("", false), 0..0);
    }

    #[test]
    fn unique_names() {
        let taken = |list: &'static [&'static str]| {
            move |n: &str| list.iter().any(|t| t.eq_ignore_ascii_case(n))
        };
        assert_eq!(unique_name("New folder", true, &taken(&[])), "New folder");
        assert_eq!(
            unique_name(
                "New folder",
                true,
                &taken(&["new folder", "New Folder (2)"])
            ),
            "New folder (3)"
        );
        assert_eq!(unique_name("a.txt", false, &taken(&["a.txt"])), "a (2).txt");
        assert_eq!(unique_name("v1.2", true, &taken(&["v1.2"])), "v1.2 (2)");
        assert_eq!(unique_name(".env", false, &taken(&[".env"])), ".env (2)");
        let long = "😀".repeat(125) + ".txt";
        let name = unique_name(&long, false, &|n| n == long);
        assert!(name.ends_with(" (2).txt"));
        assert_eq!(validate_name(&name), Ok(()));
    }

    fn item(path: &str) -> BulkItem {
        BulkItem {
            path: testutil::path(path),
            is_dir: false,
            modified: filetime_from_unix(1_709_164_799),
        }
    }
    fn plan(paths: &[&str], rule: &BulkRule) -> Vec<BulkPreview> {
        plan_bulk(
            &paths.iter().map(|p| item(p)).collect::<Vec<_>>(),
            rule,
            0,
            &|_, _| false,
        )
    }
    fn new_names(paths: &[&str], rule: &BulkRule) -> Vec<String> {
        plan(paths, rule).into_iter().map(|p| p.new_name).collect()
    }
    fn template(t: &str) -> BulkRule {
        BulkRule::Template {
            template: t.into(),
            start: 9,
        }
    }
    fn find(find: &str, replace: &str, case_sensitive: bool, include_ext: bool) -> BulkRule {
        BulkRule::FindReplace {
            find: find.into(),
            replace: replace.into(),
            case_sensitive,
            include_ext,
        }
    }

    #[test]
    fn rules() {
        let numbered = BulkRule::Numbered {
            base: " Trip ".into(),
        };
        assert_eq!(
            new_names(&[r"C:\a.jpg", r"C:\b", r"C:\.x"], &numbered),
            ["Trip (1).jpg", "Trip (2)", "Trip (3)"]
        );

        let files = [r"C:\a.jpg", r"C:\b"];
        assert_eq!(
            new_names(&files, &template("{date}_{name}_{n:3}.{ext}")),
            ["2024-02-28_a_009.jpg", "2024-02-28_b_010"]
        );
        assert_eq!(
            new_names(&files, &template("{n}-{name}")),
            ["9-a.jpg", "10-b"]
        );
        assert_eq!(
            new_names(&files, &template("{x}{n:0}{n:99}{{n}{")),
            ["{x}{n:0}{n:99}{9{.jpg", "{x}{n:0}{n:99}{10{"]
        );

        assert_eq!(
            new_names(&[r"C:\IMG_img.img"], &find("img", "x", false, false)),
            ["x_x.img"]
        );
        assert_eq!(
            new_names(&[r"C:\IMG_img.img"], &find("img", "x", true, true)),
            ["IMG_x.x"]
        );
        assert_eq!(
            new_names(&[r"C:\Тест ТЕСТ.txt"], &find("тест", "ok", false, false)),
            ["ok ok.txt"]
        );
        assert_eq!(
            new_names(&[r"C:\aaa"], &find("a", "aa", false, false)),
            ["aaaaaa"]
        );
        assert_eq!(
            new_names(&[r"C:\a.b"], &find("", "x", false, false)),
            ["a.b"]
        );

        let case = |mode| BulkRule::Case { mode };
        assert_eq!(
            new_names(&[r"C:\Ab ÇD.TxT"], &case(CaseMode::Lower)),
            ["ab çd.TxT"]
        );
        assert_eq!(
            new_names(&[r"C:\Ab çD.TxT"], &case(CaseMode::Upper)),
            ["AB ÇD.TxT"]
        );
        assert_eq!(
            new_names(
                &[r"C:\don't STOP_the-mUSIC 2nd.mp3"],
                &case(CaseMode::Title)
            ),
            ["Don't Stop_The-Music 2nd.mp3"]
        );
    }

    #[test]
    fn folder_names_have_no_extension() {
        let dir = BulkItem {
            is_dir: true,
            ..item(r"C:\v1.2")
        };
        let got = plan_bulk(
            &[dir],
            &BulkRule::Numbered { base: "x".into() },
            0,
            &|_, _| false,
        );
        assert_eq!(got[0].new_name, "x (1)");
    }

    fn problems(
        paths: &[&str],
        rule: &BulkRule,
        existing: &dyn Fn(&Path, &str) -> bool,
    ) -> Vec<bool> {
        let items: Vec<_> = paths.iter().map(|p| item(p)).collect();
        plan_bulk(&items, rule, 0, existing)
            .iter()
            .map(|p| p.problem.is_some())
            .collect()
    }

    #[test]
    fn problems_are_detected() {
        let none = |_: &Path, _: &str| false;
        assert_eq!(
            problems(
                &[r"C:\d\a1", r"C:\d\A2", r"C:\e\a3"],
                &find("1", "", false, true),
                &none
            ),
            [false; 3]
        );
        // Same target, different case, same folder in different spelling.
        let strip = |c: &str| find(c, "", false, true);
        assert_eq!(
            problems(&[r"C:\d\ax", r"c:\D\Ax_", r"C:\e\ax"], &strip("_"), &none),
            [false, true, false]
        );
        assert_eq!(
            problems(&[r"C:\d\x1", r"C:\d\X11", r"C:\e\x1"], &strip("1"), &none),
            [true, true, false]
        );
        // Files outside the batch.
        let taken = |dir: &Path, name: &str| {
            dir == testutil::path(r"C:\d") && name.eq_ignore_ascii_case("B")
        };
        assert_eq!(
            problems(
                &[r"C:\d\a", r"C:\e\a"],
                &find("a", "b", false, true),
                &taken
            ),
            [true, false]
        );
        // An untouched item never has a problem, not even when `existing` reports the item itself.
        assert_eq!(
            problems(&[r"C:\d\q"], &find("a", "b", false, true), &|_, _| true),
            [false]
        );
        // A case-only change is not a collision with itself.
        assert_eq!(
            problems(
                &[r"C:\d\abc"],
                &BulkRule::Case {
                    mode: CaseMode::Upper
                },
                &|_, _| true
            ),
            [false]
        );
        assert_eq!(
            problems(&[r"C:\d\a"], &find("a", "?", false, true), &none),
            [true]
        );
        assert_eq!(
            problems(&[r"C:\d\a"], &find("a", "", false, true), &none),
            [true]
        );
    }

    #[test]
    fn an_item_that_cannot_move_blocks_those_waiting_for_its_name() {
        // "nn11con" -> "n1con", whose current owner would become the reserved name "con".
        let got = problems(
            &[r"C:\d\nn11con", r"C:\d\n1con", r"C:\d\n1ok"],
            &find("n1", "", true, true),
            &|_, _| false,
        );
        assert_eq!(got, [true, true, false]);
        let chain = [
            preview("c", "d?", true),
            preview("b", "c", false),
            preview("a", "b", false),
            preview("z", "y", false),
        ];
        assert_eq!(
            sequence(&chain),
            [(testutil::path(r"C:\d\z"), "y".to_owned())]
        );
    }

    fn preview(old: &str, new: &str, bad: bool) -> BulkPreview {
        BulkPreview {
            path: testutil::path(r"C:\d").join(old),
            new_name: new.into(),
            problem: bad.then(|| "bad".into()),
        }
    }

    /// Case-insensitive folder contents: folded name -> (real name, original name). Panics on any collision.
    fn simulate(files: &[&str], steps: &[(PathBuf, String)]) -> HashMap<String, (String, String)> {
        let mut disk: HashMap<String, (String, String)> = files
            .iter()
            .map(|f| (name_key(f), (f.to_string(), f.to_string())))
            .collect();
        assert_eq!(disk.len(), files.len());
        for (from, to) in steps {
            let from = from.file_name().unwrap().to_str().unwrap();
            let (real, id) = disk
                .remove(&name_key(from))
                .unwrap_or_else(|| panic!("{from} does not exist"));
            assert_eq!(real, from);
            let old = disk.insert(name_key(to), (to.clone(), id));
            assert_eq!(old, None, "{to} was overwritten");
        }
        assert_eq!(disk.len(), files.len());
        disk
    }

    #[test]
    fn chains_cycles_and_case_changes() {
        let steps = sequence(&[
            preview("a", "b", false),
            preview("b", "c", false),
            preview("c", "d", false),
        ]);
        assert_eq!(
            steps.iter().map(|s| s.1.as_str()).collect::<Vec<_>>(),
            ["d", "c", "b"]
        );
        let steps = sequence(&[preview("a", "A", false), preview("same", "same", false)]);
        assert_eq!(steps, [(testutil::path(r"C:\d\a"), "A".to_owned())]);
        let steps = sequence(&[preview("a", "B", false), preview("b", "a", false)]);
        assert_eq!(steps.len(), 3);
        let disk = simulate(&["a", "b"], &steps);
        assert_eq!(disk["A"], ("a".into(), "b".into()));
        assert_eq!(disk["B"], ("B".into(), "a".into()));
        assert_eq!(sequence(&[]), []);
    }

    #[test]
    fn duplicate_input_never_overwrites() {
        assert_eq!(
            sequence(&[preview("a", "c", false), preview("b", "C", false)]),
            []
        );
        assert_eq!(
            sequence(&[preview("a", "c", false), preview("a", "c", false)]).len(),
            1
        );
    }

    #[test]
    fn contents_are_renamed_before_their_folder() {
        let at = |p: &str, new: &str| BulkPreview {
            path: testutil::path(p),
            new_name: new.into(),
            problem: None,
        };
        let steps = sequence(&[at(r"C:\d", "e"), at(r"C:\d\x\y", "z"), at(r"C:\d\x", "w")]);
        let order: Vec<_> = steps.iter().map(|s| s.1.as_str()).collect();
        assert_eq!(order, ["z", "w", "e"]);
    }

    #[test]
    fn random_batches_never_lose_a_file() {
        const NAMES: [&str; 12] = [
            "a", "b", "c", "d", "e", "f", "g", "h", "ж", "é", "k 1", "m.txt",
        ];
        let mut rng = Rng::new(7);
        for _ in 0..4000 {
            let mut names = NAMES;
            rng.shuffle(&mut names);
            let files = &names[..1 + rng.below(names.len())];
            let batch = 1 + rng.below(files.len());
            let mut targets = NAMES;
            rng.shuffle(&mut targets);
            let targets = targets.map(|t| {
                if rng.below(3) == 0 {
                    t.to_uppercase()
                } else {
                    t.to_owned()
                }
            });
            // Problems exactly as `plan_bulk` reports them: some at random, plus collisions with files outside the batch.
            let previews: Vec<_> = (0..batch)
                .map(|i| {
                    let outside = files[batch..]
                        .iter()
                        .any(|f| crate::text::same_name(f, &targets[i]));
                    preview(files[i], &targets[i], outside || rng.below(8) == 0)
                })
                .collect();
            let steps = sequence(&previews);
            let disk = simulate(files, &steps);
            let moved: HashSet<_> = steps.iter().map(|s| s.0.clone()).collect();
            for p in &previews {
                let old = p.path.file_name().unwrap().to_str().unwrap();
                let now = &disk.values().find(|(_, id)| id == old).unwrap().0;
                if moved.contains(&p.path) {
                    assert_eq!(now, &p.new_name);
                    assert!(p.problem.is_none());
                } else {
                    assert_eq!(now, old);
                }
            }
            if previews.iter().all(|p| p.problem.is_none()) {
                let done = |p: &BulkPreview| disk.values().any(|(name, _)| *name == p.new_name);
                assert!(
                    previews.iter().all(done),
                    "everything possible must be renamed"
                );
            }
        }
    }

    /// Whole pipeline on a virtual folder: plan, order, execute.
    #[test]
    fn random_plans_rename_everything_they_approve() {
        let mut rng = Rng::new(99);
        let mut approved = 0;
        for _ in 0..4000 {
            let mut names: Vec<String> = Vec::new();
            for _ in 0..1 + rng.below(8) {
                let name = rng.string(&['a', 'b', 'A', '1', 'ж'], 3) + rng.pick(&["", ".b", ".a1"]);
                if validate_name(&name).is_ok()
                    && !names.iter().any(|n| crate::text::same_name(n, &name))
                {
                    names.push(name);
                }
            }
            if names.is_empty() {
                continue;
            }
            let (batch, outside) = names.split_at(1 + rng.below(names.len()));
            let rule = match rng.below(4) {
                0 => find(
                    rng.pick(&["a", "1", "b", "ж"]),
                    rng.pick(&["", "b", "A", "a1"]),
                    rng.below(2) == 0,
                    rng.below(2) == 0,
                ),
                1 => BulkRule::Case {
                    mode: rng.pick(&[CaseMode::Lower, CaseMode::Upper, CaseMode::Title]),
                },
                2 => BulkRule::Template {
                    template: rng.pick(&["{n}", "a{n}.{ext}", "{name}"]).into(),
                    start: 0,
                },
                _ => BulkRule::Numbered { base: "a".into() },
            };
            let items: Vec<_> = batch.iter().map(|n| item(&format!(r"C:\d\{n}"))).collect();
            let existing =
                |_: &Path, name: &str| outside.iter().any(|o| crate::text::same_name(o, name));
            let previews = plan_bulk(&items, &rule, 0, &existing);
            let files: Vec<&str> = names.iter().map(String::as_str).collect();
            let disk = simulate(&files, &sequence(&previews));
            for (old, p) in batch.iter().zip(&previews) {
                let now = &disk.values().find(|(_, id)| id == old).unwrap().0;
                let expected = if p.problem.is_none() {
                    &p.new_name
                } else {
                    old
                };
                assert_eq!(now, expected, "{rule:?} on {batch:?} beside {outside:?}");
                approved += usize::from(p.problem.is_none() && p.new_name != *old);
            }
        }
        assert!(approved > 2000, "only {approved} renames");
    }
}
