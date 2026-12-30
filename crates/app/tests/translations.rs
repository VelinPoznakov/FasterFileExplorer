//! Reads the sources: every text on the screen must go through `fx_core::i18n`, and the tables must match the program.
use fx_core::i18n::{self, Record};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Names, formats and tokens that are the same in every language, or that nobody sees.
const SAME_EVERYWHERE: &[&str] = &[
    // Product, files, addresses.
    "Faster File Explorer",
    "FasterFileExplorer",
    "https://github.com/VelinPoznakov/FasterFileExplorer",
    "https://github.com/VelinPoznakov/FasterFileExplorer/blob/dev/THIRD-PARTY-LICENSES.md",
    "https://github.com/VelinPoznakov/FasterFileExplorer/releases",
    "https://velinpoznakov.github.io/FasterFileExplorer/#download",
    "APPDATA",
    "LOCALAPPDATA",
    "Library/Application Support",
    "HOME",
    "USERPROFILE",
    "WINDIR",
    "Fonts",
    "CARGO_PKG_VERSION",
    "shell:ControlPanelFolder",
    "shell:Home",
    "shell:MyComputerFolder",
    "shell:RecycleBinFolder",
    "shell:NetworkPlacesFolder",
    "control panel",
    "control panel\\",
    "UNC",
    "\\\\?\\UNC\\",
    "/Volumes",
    // Understood when typed, in any language.
    "Quick access",
    "ThisPC",
    "Computer",
    "My Computer",
    "RecycleBin",
    // English names of the places, by which the palette finds them as well.
    "Home",
    "This PC",
    "Network",
    "Recycle Bin",
    // The languages in themselves.
    "English",
    "Български",
    // Letters of the Attributes column.
    "RHSACE",
    // Drop targets of the sidebar that are not folders.
    "shell:bin\\Recycle Bin",
    "shell:pins\\Pinned folders",
    // Which partial operation is meant; the dialog has whole sentences for each.
    "Cut",
    "Delete",
    "Move",
];

/// Files without any text for the user.
const NO_TEXT: &[&str] = &[
    "natural.rs",
    "settings/shared.rs",
    "chrome/fonts",
    "chrome/icons.rs",
    "chrome/motion.rs",
    "native/delegate.rs",
    "pictures.rs",
    "window/painter.rs",
];

/// Not translated yet.
const PENDING: &[&str] = &[];

#[derive(Debug, Clone)]
struct Literal {
    text: String,
    file: String,
    line: usize,
    /// Function or macro whose direct argument it is, and which one.
    call: Option<(String, usize)>,
    /// All functions around it.
    around: Vec<String>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

fn unescape(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('u') => {
                let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                out.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
            }
            Some('\n') => while chars.next_if(|c| c.is_whitespace()).is_some() {},
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// All string literals outside comments and `#[cfg(test)]` modules.
fn literals(file: &str, source: &str) -> Vec<Literal> {
    let s: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    // Open brackets: name in front, number of commas so far.
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut word = String::new();
    let (mut i, mut line) = (0, 1);
    let mut skip_from: Option<usize> = None;
    let starts = |i: usize, what: &str| {
        what.chars()
            .enumerate()
            .all(|(n, c)| s.get(i + n) == Some(&c))
    };
    while i < s.len() {
        let c = s[i];
        if c == '\n' {
            line += 1;
        }
        if starts(i, "//") {
            while i < s.len() && s[i] != '\n' {
                i += 1;
            }
            continue;
        }
        let test = ["#[cfg(test)]", "#[cfg(all(test, windows))]"]
            .into_iter()
            .find(|t| starts(i, t));
        if let Some(attribute) = test
            && skip_from.is_none()
        {
            // The item behind it: up to the end of its block, or to the semicolon.
            skip_from = Some(stack.len());
            i += attribute.len();
            continue;
        }
        let raw = c == 'r'
            && (word.is_empty() || word == "b" || s[i - 1].is_whitespace())
            && matches!(s.get(i + 1), Some('"' | '#'));
        if c == '"' || raw {
            let hashes = if raw {
                s[i + 1..].iter().take_while(|c| **c == '#').count()
            } else {
                0
            };
            if raw && s.get(i + 1 + hashes) != Some(&'"') {
                i += 1;
                continue;
            }
            let begin = i + usize::from(raw) + hashes + 1;
            let mut end = begin;
            let first_line = line;
            loop {
                let c = s[end];
                if c == '\n' {
                    line += 1;
                }
                if c == '\\' && !raw {
                    line += usize::from(s[end + 1] == '\n');
                    end += 2;
                } else if c == '"' && (0..hashes).all(|n| s.get(end + 1 + n) == Some(&'#')) {
                    break;
                } else {
                    end += 1;
                }
            }
            let text: String = s[begin..end].iter().collect();
            if skip_from.is_none() {
                out.push(Literal {
                    text: if raw { text } else { unescape(&text) },
                    file: file.to_owned(),
                    line: first_line,
                    call: stack.last().filter(|(n, _)| !n.is_empty()).cloned(),
                    around: stack.iter().map(|(n, _)| n.clone()).collect(),
                });
            }
            i = end + 1 + hashes;
            word.clear();
            continue;
        }
        if c == '\'' {
            // A character, unless it is a lifetime.
            let len = match (s.get(i + 1), s.get(i + 2)) {
                (Some('\\'), _) => s[i + 2..]
                    .iter()
                    .skip(1)
                    .position(|c| *c == '\'')
                    .map(|p| p + 4),
                (_, Some('\'')) => Some(3),
                _ => None,
            };
            i += len.unwrap_or(1);
            continue;
        }
        match c {
            '(' | '[' | '{' => {
                stack.push((std::mem::take(&mut word), 0));
            }
            ')' | ']' | '}' => {
                stack.pop();
                if c == '}' && skip_from == Some(stack.len()) {
                    skip_from = None;
                }
                word.clear();
            }
            ';' => {
                if skip_from == Some(stack.len()) {
                    skip_from = None;
                }
                word.clear();
            }
            ',' => {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                word.clear();
            }
            c if c.is_alphanumeric() || c == '_' || c == '!' => {
                if i > 0 && s[i - 1].is_whitespace() {
                    word.clear();
                }
                word.push(c);
            }
            c if c.is_whitespace() => {}
            _ => word.clear(),
        }
        i += 1;
    }
    out
}

fn sources(krate: &str) -> Vec<Literal> {
    let dir = root().join(krate).join("src");
    let mut files = Vec::new();
    rust_files(&dir, &mut files);
    files.sort();
    let mut out = Vec::new();
    for p in files {
        let name = p
            .strip_prefix(&dir)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        // Test modules in files of their own.
        if ["tests", "races", "monkey", "i18n.rs", "testutil"]
            .iter()
            .any(|t| name.contains(t))
        {
            continue;
        }
        out.extend(literals(&name, &std::fs::read_to_string(&p).unwrap()));
    }
    out
}

/// (context, English) -> (English for one, place)
type Keys = HashMap<(String, String), (Option<String>, String)>;

fn keys(literals: &[Literal]) -> Keys {
    let mut out = Keys::new();
    for (n, l) in literals.iter().enumerate() {
        let place = format!("{}:{}", l.file, l.line);
        let mut add = |context: &str, one: Option<String>| {
            out.entry((context.to_owned(), l.text.clone()))
                .or_insert((one, place.clone()));
        };
        match l.call.as_ref().map(|(name, arg)| (name.as_str(), *arg)) {
            Some(("tr" | "trf" | "msg" | "in_english", 0)) => add("", None),
            Some(("trc", 0)) => add(&literals[n + 1].text, None),
            Some(("label_for", 1)) => add("", None),
            Some(("trn", 2) | ("label_for", 3)) => add("", Some(literals[n - 1].text.clone())),
            _ => {}
        }
    }
    out
}

fn is_combination(text: &str) -> bool {
    let part = |p: &str| {
        let p = p.trim();
        [
            "Ctrl",
            "Alt",
            "Shift",
            "Enter",
            "Delete",
            "Backspace",
            "Esc",
        ]
        .contains(&p.split('+').next().unwrap_or(""))
            || (p.len() <= 3 && p.starts_with('F') && p[1..].chars().all(|c| c.is_ascii_digit()))
    };
    text.split([',', '/'])
        .filter(|p| !p.trim().is_empty())
        .all(part)
}

/// Words, not an identifier, a pattern or a path.
fn looks_like_text(text: &str) -> bool {
    let mut plain = String::new();
    let mut depth = 0;
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            c if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let word = plain
        .split(|c: char| !c.is_alphabetic())
        .any(|w| w.chars().count() >= 2);
    word && (plain.trim().contains(' ') || plain.chars().any(char::is_uppercase))
}

#[test]
fn every_text_goes_through_the_translation() {
    let technical = [
        "tr",
        "trc",
        "trf",
        "trn",
        "msg",
        "in_english",
        "label_for",
        "unique",
        "id_salt",
        "with",
        "panic!",
        "expect",
        "eprintln!",
        "assert!",
        "assert_eq!",
        "unreachable!",
        "debug_assert!",
        "shortcut",
        "concat!",
    ];
    let mut bad = Vec::new();
    for l in sources("app").iter().chain(&sources("core")) {
        let listed = |list: &[&str]| list.iter().any(|f| l.file.starts_with(f));
        if listed(NO_TEXT)
            || listed(PENDING)
            || !looks_like_text(&l.text)
            || l.around.iter().any(|a| technical.contains(&a.as_str()))
            || SAME_EVERYWHERE.contains(&l.text.as_str())
            || is_combination(&l.text)
            // Tables of file name extensions and reserved names.
            || (l.file == "kind.rs" || l.file == "kinds.rs")
            || (l.file == "rename.rs" && l.text.chars().all(|c| c.is_ascii_uppercase() || c == '$'))
        {
            continue;
        }
        bad.push(format!("{}:{}: {:?}", l.file, l.line, l.text));
    }
    assert!(
        bad.is_empty(),
        "not translated (or add it to the list of exceptions):\n{}",
        bad.join("\n")
    );
}

#[test]
fn the_table_matches_the_program() {
    let records = i18n::parse(i18n::BULGARIAN).unwrap();
    let by_key: HashMap<(&str, &str), &Record> = records
        .iter()
        .map(|r| ((r.context.as_str(), r.english.as_str()), r))
        .collect();
    let mut all = sources("app");
    all.extend(sources("core"));
    all.extend(sources("update"));
    all.extend(sources("shell"));
    let keys = keys(&all);
    assert!(keys.len() > 400, "the scan finds only {} texts", keys.len());
    let mut bad = Vec::new();
    for ((context, english), (one, place)) in &keys {
        match by_key.get(&(context.as_str(), english.as_str())) {
            None => bad.push(format!(
                "missing in bg.txt: {english:?} {context:?} ({place})"
            )),
            Some(r) if r.english_one != *one => {
                bad.push(format!(
                    "other form for one: {english:?}: {one:?} ({place})"
                ));
            }
            Some(_) => {}
        }
    }
    // Messages of other crates, with {} or other names where the table has {name}.
    let shape = |t: &str| {
        let mut out = String::new();
        let mut rest = t;
        while let Some((before, after)) = rest.split_once('{') {
            out.push_str(before);
            out.push_str("{}");
            rest = after.split_once('}').map_or("", |(_, r)| r);
        }
        out + rest
    };
    let mut messages: HashSet<String> = HashSet::new();
    for krate in ["fs", "shell", "core", "update", "app"] {
        messages.extend(sources(krate).iter().map(|l| shape(&l.text)));
    }
    for r in &records {
        let used = keys.contains_key(&(r.context.clone(), r.english.clone()));
        if !used && !(r.message && messages.contains(&shape(&r.english))) {
            bad.push(format!("bg.txt line {}: not used: {:?}", r.line, r.english));
        }
    }
    bad.sort();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn the_scanner_reads_rust() {
    let source = r##"
        // "comment"
        fn a() { b("x", 'c', '"', tr("One \"two\"")); trn(n as u64, "1", "2", &[("n", &3)]); r#"raw"#; }
        #[cfg(test)]
        mod tests { fn t() { x("hidden"); } }
        const S: &'static str = msg("last");
    "##;
    let found = literals("f", source);
    let texts: Vec<&str> = found.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(texts, ["x", "One \"two\"", "1", "2", "n", "raw", "last"]);
    assert_eq!(found[1].call, Some(("tr".into(), 0)));
    assert_eq!(found[3].call, Some(("trn".into(), 2)));
    let keys = keys(&found);
    assert_eq!(
        keys[&(String::new(), "2".to_owned())].0.as_deref(),
        Some("1")
    );
}
