//! Coloured tags of files and folders. They are kept in a file of our own next to the settings, by path; the items themselves
//! are never touched. Several windows (processes) share the file: each writes what it has changed into the file as it is
//! then, and never its whole list over what others have done.
use crate::i18n::{msg, tr_msg};
use crate::location::Location;
use crate::ops::OpRecord;
use crate::query::Query;
use crate::settings::{parse, read, take_turn, with_suffix, write};
use crate::text::{fold_search, search_key};
use crate::undo::flat_key;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// So many items can have tags. The whole list is in memory and in one file.
pub const MAX_TAGGED: usize = 50_000;
const MAX_NAME: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tag {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Grey,
}

impl Tag {
    pub const ALL: [Self; 7] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Purple,
        Self::Grey,
    ];

    /// In the file and in searches; always the same.
    pub fn id(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Grey => "grey",
        }
    }
    /// English name, to be translated.
    fn english(self) -> &'static str {
        match self {
            Self::Red => msg("Red"),
            Self::Orange => msg("Orange"),
            Self::Yellow => msg("Yellow"),
            Self::Green => msg("Green"),
            Self::Blue => msg("Blue"),
            Self::Purple => msg("Purple"),
            Self::Grey => msg("Grey"),
        }
    }
    fn of_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.id() == id)
    }
    /// The colour as somebody may type it, whatever the language of the program is.
    pub fn of_word(word: &str) -> Option<Self> {
        let word = search_key(word.trim());
        Some(match word.as_str() {
            "gray" => Self::Grey,
            "червен" | "червена" | "червено" => Self::Red,
            "оранжев" | "оранжева" | "оранжево" => Self::Orange,
            "жълт" | "жълта" | "жълто" => Self::Yellow,
            "зелен" | "зелена" | "зелено" => Self::Green,
            "син" | "синя" | "синьо" => Self::Blue,
            "лилав" | "лилава" | "лилаво" => Self::Purple,
            "сив" | "сива" | "сиво" => Self::Grey,
            id => return Self::of_id(id),
        })
    }
    /// Shows everything that has this tag.
    pub fn location(self) -> Location {
        Location::Search {
            root: None,
            query: format!("tag:{}", self.id()),
        }
    }
    /// The tag whose list this is.
    pub fn of_location(loc: &Location) -> Option<Self> {
        match loc {
            Location::Search { root: None, query } => Self::of_id(query.strip_prefix("tag:")?),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TagSet(u8);

impl TagSet {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(0x7F);
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn len(self) -> usize {
        self.0.count_ones() as usize
    }
    pub fn contains(self, tag: Tag) -> bool {
        self.0 & Self::from(tag).0 != 0
    }
    pub fn overlaps(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    pub fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
    pub fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
    pub fn iter(self) -> impl Iterator<Item = Tag> {
        Tag::ALL.into_iter().filter(move |t| self.contains(*t))
    }
}

impl From<Tag> for TagSet {
    fn from(tag: Tag) -> Self {
        Self(1 << tag as u8)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    path: PathBuf,
    tags: TagSet,
    /// Lies in the Recycle Bin: only kept so that the tags come back with the item.
    recycled: bool,
}

/// One step, as it is carried out here and once more on the content of the file.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Set {
        paths: Vec<PathBuf>,
        add: TagSet,
        remove: TagSet,
    },
    Move {
        from: PathBuf,
        to: PathBuf,
        /// Something was there and is replaced or merged. Then part of the source may have stayed behind as well.
        replaced: bool,
        recycled: bool,
        /// Places and tags as far as this window knows them, in case another one has taken the items for missing ones
        /// during the move.
        known: Vec<(PathBuf, TagSet)>,
    },
    /// The items at these places are no longer there.
    Forget(Vec<PathBuf>),
    /// Nor is anything below it.
    ForgetAll(PathBuf),
    /// An empty one stands for the colour.
    Name(Tag, String),
}

#[derive(Clone, Debug, Default)]
pub struct Tags {
    names: [String; 7],
    items: BTreeMap<Vec<u8>, Item>,
    /// Fields that a newer version has written.
    other: Map<String, Value>,
    version: u64,
    /// Once somebody has asked.
    in_use: OnceLock<TagSet>,
}

/// What is in the file.
#[derive(Debug)]
pub enum Stored {
    Tags(Box<Tags>),
    Missing,
    /// Could not be understood and was kept under this name.
    Damaged(PathBuf),
}

fn next_version() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

fn tidy_name(name: &str) -> String {
    let line = name.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(MAX_NAME).collect()
}

impl Tags {
    /// Different whenever something else is to be shown. Never the same for two different contents.
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_same(&self, other: &Self) -> bool {
        self.names == other.names && self.items == other.items
    }

    /// Name on screen.
    pub fn name(&self, tag: Tag) -> String {
        match &self.names[tag as usize] {
            own if !own.is_empty() => own.clone(),
            _ => tr_msg(tag.english()).into_owned(),
        }
    }
    /// The tag that somebody means with this word: a colour or the name it was given.
    pub fn find(&self, word: &str) -> Option<Tag> {
        let word = word.trim();
        let same = |name: &str| {
            let (a, b) = (name.chars().map(fold_search), word.chars().map(fold_search));
            !name.is_empty() && a.eq(b)
        };
        // The fixed names first: other parts of the program rely on them.
        Tag::of_id(&word.to_ascii_lowercase())
            .or_else(|| {
                Tag::ALL
                    .into_iter()
                    .find(|t| same(&self.names[*t as usize]))
            })
            .or_else(|| Tag::of_word(word))
    }
    pub fn parse_query(&self, input: &str, now: u64, utc_offset_secs: i32) -> Query {
        Query::parse_with(input, now, utc_offset_secs, &|word| self.find(word))
    }

    pub fn of(&self, path: &Path) -> TagSet {
        if self.items.is_empty() {
            return TagSet::NONE;
        }
        let item = self.items.get(&flat_key(path));
        item.map_or(TagSet::NONE, |i| i.tags)
    }
    /// The tags that some item has.
    pub fn in_use(&self) -> TagSet {
        *self.in_use.get_or_init(|| {
            let shown = self.items.values().filter(|i| !i.recycled);
            shown.fold(TagSet::NONE, |all, i| all.or(i.tags))
        })
    }
    /// Paths and tags of everything below `root` (or everywhere) that is not in the Recycle Bin.
    pub fn list(&self, root: Option<&Path>) -> impl Iterator<Item = (&Path, TagSet)> {
        let root = root.map(flat_key).unwrap_or_default();
        self.below(&root)
            .filter(move |(key, item)| !item.recycled && **key != root)
            .map(|(_, item)| (item.path.as_path(), item.tags))
    }
    /// The items with tags among this one and everything below it, wherever they are.
    pub fn at_and_below(&self, path: &Path) -> impl Iterator<Item = &Path> {
        self.below(&flat_key(path)).map(|(_, i)| i.path.as_path())
    }
    /// Places in the Recycle Bin.
    pub fn recycled(&self) -> impl Iterator<Item = &Path> {
        let items = self.items.values().filter(|i| i.recycled);
        items.map(|i| i.path.as_path())
    }

    /// The item with this key and all below it.
    fn below<'a>(&'a self, key: &[u8]) -> impl Iterator<Item = (&'a Vec<u8>, &'a Item)> + use<'a> {
        let start = key.to_vec();
        let from = (Bound::Included(start.clone()), Bound::Unbounded);
        let range = self.items.range::<Vec<u8>, _>(from);
        range.take_while(move |(k, _)| k.starts_with(&start))
    }
    fn take_below(&mut self, key: &[u8]) -> Vec<(Vec<u8>, Item)> {
        let keys: Vec<Vec<u8>> = self.below(key).map(|(k, _)| k.clone()).collect();
        let take = |k: Vec<u8>| Some((k.clone(), self.items.remove(&k)?));
        keys.into_iter().filter_map(take).collect()
    }

    /// Adding `add` to these items would go beyond the limit.
    pub fn is_full_for(&self, paths: &[PathBuf]) -> bool {
        self.items.len() + paths.len() > MAX_TAGGED && {
            let new = paths
                .iter()
                .filter(|p| !self.items.contains_key(&flat_key(p)));
            self.items.len() + new.count() > MAX_TAGGED
        }
    }

    pub fn apply(&mut self, change: &Change) {
        self.version = next_version();
        self.in_use = OnceLock::new();
        match change {
            Change::Set { paths, add, remove } => {
                for path in paths {
                    self.set(path, *add, *remove);
                }
            }
            Change::Move {
                from,
                to,
                replaced,
                recycled,
                known,
            } => self.relocate(from, to, *replaced, *recycled, known),
            Change::Forget(paths) => {
                for path in paths {
                    self.items.remove(&flat_key(path));
                }
            }
            Change::ForgetAll(path) => drop(self.take_below(&flat_key(path))),
            Change::Name(tag, name) => self.names[*tag as usize] = tidy_name(name),
        }
    }

    fn set(&mut self, path: &Path, add: TagSet, remove: TagSet) {
        // The file can hold only valid Unicode.
        if path.to_str().is_none() {
            return;
        }
        let key = flat_key(path);
        let old = self.items.get(&key).map_or(TagSet::NONE, |i| i.tags);
        let tags = old.without(remove).or(add);
        if tags.is_empty() {
            self.items.remove(&key);
        } else {
            let item = Item {
                path: path.to_path_buf(),
                tags,
                recycled: false,
            };
            self.items.insert(key, item);
        }
    }

    fn relocate(
        &mut self,
        from: &Path,
        to: &Path,
        replaced: bool,
        recycled: bool,
        known: &[(PathBuf, TagSet)],
    ) {
        let (from_key, to_key) = (flat_key(from), flat_key(to));
        let moved = if replaced {
            let all = self.below(&from_key);
            all.map(|(k, i)| (k.clone(), i.clone())).collect()
        } else {
            let moved = self.take_below(&from_key);
            // Left over from something that another program has removed.
            self.take_below(&to_key);
            moved
        };
        for (key, item) in moved {
            let rest = &key[from_key.len()..];
            let mut key = to_key.clone();
            key.extend_from_slice(rest);
            let tags = self.items.get(&key).map_or(TagSet::NONE, |i| i.tags);
            let item = Item {
                path: moved_path(&item.path, to, rest),
                tags: item.tags.or(tags),
                recycled,
            };
            if item.path.to_str().is_some() {
                self.items.insert(key, item);
            }
        }
        for (path, tags) in known {
            self.items.entry(flat_key(path)).or_insert_with(|| Item {
                path: path.clone(),
                tags: *tags,
                recycled,
            });
        }
    }

    /// Let the tags follow what an operation of ours has done. Returns the steps, and the places where part of a merged or
    /// replaced item may be left. `all`: also steps for items that have no tags as far as this window knows.
    pub fn follow<'a>(
        &mut self,
        records: &'a [OpRecord],
        all: bool,
    ) -> (Vec<Change>, Vec<PathBuf>) {
        let (mut steps, mut unsure) = (Vec::new(), Vec::new());
        // Usually everything comes from one folder and nothing in it has a tag: then one look is enough.
        let mut clean: [Option<&'a Path>; 2] = [None; 2];
        // Making folders equal puts the old version into the Recycle Bin and then a copy in its place, which keeps the tags
        // as it does when it is replaced directly.
        let mut old_versions: HashMap<&'a Path, TagSet> = HashMap::new();
        for record in records {
            if self.items.is_empty() && !all {
                break;
            }
            let mut tagged =
                |path: &'a Path, side| all || is_tagged(&self.items, &mut clean, path, side);
            let change = match record {
                OpRecord::Created { path }
                | OpRecord::Copied {
                    to: path,
                    replaced: false,
                    ..
                }
                | OpRecord::DeletedForever { path } => {
                    tagged(path, 0).then(|| Change::ForgetAll(path.clone()))
                }
                OpRecord::Copied { .. } => None,
                OpRecord::Moved { from, to, replaced } => {
                    let any = tagged(from, 0) || !replaced && tagged(to, 1);
                    any.then(|| self.step(from, to, *replaced, false))
                }
                OpRecord::Renamed { from, to } | OpRecord::Restored { physical: from, to } => {
                    let any = tagged(from, 0) || tagged(to, 1);
                    any.then(|| self.step(from, to, false, false))
                }
                OpRecord::Recycled { original, physical } => {
                    let any = tagged(original, 0) || tagged(physical, 1);
                    any.then(|| self.step(original, physical, false, true))
                }
            };
            if let OpRecord::Recycled { original, .. } = record {
                let tags = self.of(original);
                if !tags.is_empty() {
                    old_versions.insert(original, tags);
                }
            }
            if let OpRecord::Copied { to, .. } = record
                && let Some(add) = old_versions.remove(to.as_path())
            {
                let set = Change::Set {
                    paths: vec![to.clone()],
                    add,
                    remove: TagSet::NONE,
                };
                self.apply(&set);
                clean = [None; 2];
                steps.push(set);
                continue;
            }
            let Some(change) = change else { continue };
            if let OpRecord::Moved {
                from,
                replaced: true,
                ..
            } = record
            {
                unsure.push(from.clone());
            }
            self.apply(&change);
            clean = [None; 2];
            steps.push(change);
        }
        (steps, unsure)
    }

    fn step(&self, from: &Path, to: &Path, replaced: bool, recycled: bool) -> Change {
        let key = flat_key(from);
        let known = self.below(&key).map(|(k, item)| {
            let path = moved_path(&item.path, to, &k[key.len()..]);
            (path, item.tags)
        });
        Change::Move {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
            replaced,
            recycled,
            known: known.filter(|(p, _)| p.to_str().is_some()).collect(),
        }
    }

    fn from_fields(mut fields: Map<String, Value>) -> Self {
        let mut tags = Self {
            version: next_version(),
            ..Self::default()
        };
        if let Some(Value::Object(names)) = fields.remove("names") {
            for tag in Tag::ALL {
                if let Some(name) = names.get(tag.id()).and_then(Value::as_str) {
                    tags.names[tag as usize] = tidy_name(name);
                }
            }
        }
        if let Some(Value::Array(items)) = fields.remove("items") {
            for item in &items {
                let path = item.get("path").and_then(Value::as_str);
                let ids = item.get("tags").and_then(Value::as_array);
                let (Some(path), Some(ids)) = (path.filter(|p| !p.is_empty()), ids) else {
                    continue;
                };
                let set = ids
                    .iter()
                    .filter_map(|id| Tag::of_id(id.as_str()?))
                    .fold(TagSet::NONE, |all, t| all.or(t.into()));
                if !set.is_empty() {
                    let item = Item {
                        path: path.into(),
                        tags: set,
                        recycled: item.get("recycled") == Some(&Value::Bool(true)),
                    };
                    tags.items.insert(flat_key(&item.path), item);
                }
            }
        }
        tags.other = fields;
        tags
    }

    fn to_json(&self) -> io::Result<Vec<u8>> {
        let mut out = self.other.clone();
        let names = Tag::ALL
            .into_iter()
            .map(|t| (t, &self.names[t as usize]))
            .filter(|(_, name)| !name.is_empty());
        let names: Map<String, Value> = names
            .map(|(t, name)| (t.id().to_owned(), name.as_str().into()))
            .collect();
        let items = self.items.values().filter_map(|i| {
            let ids: Vec<&str> = i.tags.iter().map(Tag::id).collect();
            let mut item = json!({ "path": i.path.to_str()?, "tags": ids });
            if i.recycled {
                item["recycled"] = true.into();
            }
            Some(item)
        });
        out.insert("items".into(), items.collect());
        out.insert("names".into(), names.into());
        Ok(serde_json::to_vec_pretty(&out)?)
    }

    /// Fails while the file cannot be read, for example because another program has locked it.
    pub fn load(file: &Path) -> io::Result<Stored> {
        let Some(bytes) = read(file)? else {
            return Ok(Stored::Missing);
        };
        Ok(match parse(&bytes) {
            Some(fields) => Stored::Tags(Box::new(Self::from_fields(fields))),
            None => Stored::Damaged(set_aside(file)?),
        })
    }

    /// Bring `changes` into the file, whatever other windows have written there meanwhile. If there is no usable file, all
    /// that this window knows is written; `self` has the changes already. Returns the new content. A file that can't be
    /// read stays as it is.
    pub fn save(&self, file: &Path, changes: &[Change]) -> io::Result<(Self, Option<PathBuf>)> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Somebody who has no tags gets no file.
        let nothing = self.is_empty() && self.names.iter().all(String::is_empty);
        if nothing && read(file)?.is_none() {
            return Ok((self.clone(), None));
        }
        let _turn = take_turn(file);
        let (now, damaged) = match Self::load(file)? {
            Stored::Tags(before) => {
                let mut now = Self::clone(&before);
                changes.iter().for_each(|c| now.apply(c));
                if now.is_same(&before) {
                    return Ok((now, None));
                }
                (now, None)
            }
            Stored::Missing => (self.clone(), None),
            Stored::Damaged(kept) => (self.clone(), Some(kept)),
        };
        write(file, &now.to_json()?)?;
        Ok((now, damaged))
    }
}

/// `clean`: folders (for the first and the second path of a record) in which nothing has a tag.
fn is_tagged<'a>(
    items: &BTreeMap<Vec<u8>, Item>,
    clean: &mut [Option<&'a Path>; 2],
    path: &'a Path,
    side: usize,
) -> bool {
    let any = |path: &Path| {
        let key = flat_key(path);
        let from = (Bound::Included(&key), Bound::Unbounded);
        let next = items.range::<Vec<u8>, _>(from).next();
        next.is_some_and(|(k, _)| k.starts_with(&key))
    };
    let Some(dir) = path.parent() else {
        return any(path);
    };
    if clean[side].is_some_and(|c| c.as_os_str() == dir.as_os_str()) {
        return false;
    }
    if any(dir) {
        return any(path);
    }
    clean[side] = Some(dir);
    false
}

/// `rest`: key of the item within the one that was moved to `to`.
fn moved_path(old: &Path, to: &Path, rest: &[u8]) -> PathBuf {
    let depth = rest.iter().filter(|b| **b == 0).count();
    let names: Vec<_> = old.components().rev().take(depth).collect();
    let mut path = to.to_path_buf();
    path.extend(names.into_iter().rev());
    path
}

/// Give a damaged file another name, but not that of an earlier one.
fn set_aside(file: &Path) -> io::Result<PathBuf> {
    let free = (1..100)
        .map(|n| match n {
            1 => with_suffix(file, ".bad"),
            n => with_suffix(file, &format!(".bad{n}")),
        })
        .find(|p| !p.exists())
        .unwrap_or_else(|| with_suffix(file, ".bad"));
    std::fs::rename(file, &free)?;
    Ok(free)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PathBuf {
        let path = if cfg!(windows) {
            format!("C:{}", path.replace('/', "\\"))
        } else {
            path.to_owned()
        };
        path.into()
    }
    fn set(tags: &[Tag]) -> TagSet {
        tags.iter().fold(TagSet::NONE, |all, t| all.or((*t).into()))
    }
    fn add(path: &str, tag: Tag) -> Change {
        Change::Set {
            paths: vec![p(path)],
            add: tag.into(),
            remove: TagSet::NONE,
        }
    }
    fn tagged(items: &[(&str, Tag)]) -> Tags {
        let mut tags = Tags::default();
        for (path, tag) in items {
            tags.apply(&add(path, *tag));
        }
        tags
    }
    fn list(tags: &Tags) -> Vec<(PathBuf, TagSet)> {
        tags.list(None).map(|(p, t)| (p.to_path_buf(), t)).collect()
    }
    fn stored(file: &Path) -> Tags {
        match Tags::load(file).unwrap() {
            Stored::Tags(tags) => *tags,
            other => panic!("{other:?}"),
        }
    }
    fn moved(from: &str, to: &str, replaced: bool) -> OpRecord {
        OpRecord::Moved {
            from: p(from),
            to: p(to),
            replaced,
        }
    }

    #[test]
    fn set_and_remove() {
        let mut tags = tagged(&[("/a/x", Tag::Red), ("/a/x", Tag::Blue), ("/b", Tag::Grey)]);
        assert_eq!(tags.of(&p("/a/x")), set(&[Tag::Red, Tag::Blue]));
        assert_eq!(tags.of(&p("/a")), TagSet::NONE);
        assert_eq!(tags.in_use(), set(&[Tag::Red, Tag::Blue, Tag::Grey]));
        let version = tags.version();
        tags.apply(&Change::Set {
            paths: vec![p("/a/x"), p("/b")],
            add: Tag::Green.into(),
            remove: TagSet::ALL,
        });
        assert_ne!(tags.version(), version);
        assert_eq!(tags.in_use(), set(&[Tag::Green]));
        tags.apply(&Change::Set {
            paths: vec![p("/a/x"), p("/b")],
            add: TagSet::NONE,
            remove: Tag::Green.into(),
        });
        assert!(tags.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn spelling_of_the_path_does_not_matter() {
        let tags = tagged(&[("/Docs/Report.TXT", Tag::Red)]);
        assert_eq!(tags.of(Path::new("c:\\docs\\report.txt")), set(&[Tag::Red]));
    }

    #[test]
    fn list_below_a_folder() {
        let tags = tagged(&[
            ("/a", Tag::Red),
            ("/a/x", Tag::Red),
            ("/a/b/y", Tag::Blue),
            ("/ab", Tag::Red),
        ]);
        let below: Vec<_> = tags.list(Some(&p("/a"))).map(|(p, _)| p).collect();
        assert_eq!(below, [p("/a/b/y"), p("/a/x")]);
        assert_eq!(tags.list(None).count(), 4);
    }

    #[test]
    fn what_is_inside_follows_a_renamed_folder() {
        let mut tags = tagged(&[
            ("/a/Old", Tag::Red),
            ("/a/Old/Deep/File.txt", Tag::Blue),
            ("/a/Older", Tag::Green),
        ]);
        let record = OpRecord::Renamed {
            from: p("/a/Old"),
            to: p("/a/New"),
        };
        let (steps, unsure) = tags.follow(&[record], false);
        assert_eq!((steps.len(), unsure.len()), (1, 0));
        let mut now = list(&tags);
        now.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected = [
            (p("/a/New"), set(&[Tag::Red])),
            (p("/a/New/Deep/File.txt"), set(&[Tag::Blue])),
            (p("/a/Older"), set(&[Tag::Green])),
        ];
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(now, expected);
    }

    #[test]
    fn only_the_spelling_of_a_name_changes() {
        let mut tags = tagged(&[("/a/x", Tag::Red), ("/a/x/y", Tag::Blue)]);
        let (from, to) = (p("/a/x"), p("/a/X"));
        tags.follow(&[OpRecord::Renamed { from, to }], false);
        let mut now: Vec<_> = list(&tags).into_iter().map(|(p, _)| p).collect();
        now.sort();
        assert_eq!(now, [p("/a/X"), p("/a/X/y")]);
    }

    #[test]
    fn swapped_names() {
        let mut tags = tagged(&[("/a", Tag::Red), ("/b", Tag::Blue)]);
        let step = |from: &str, to: &str| OpRecord::Renamed {
            from: p(from),
            to: p(to),
        };
        tags.follow(
            &[step("/a", "/tmp"), step("/b", "/a"), step("/tmp", "/b")],
            false,
        );
        assert_eq!(tags.of(&p("/a")), set(&[Tag::Blue]));
        assert_eq!(tags.of(&p("/b")), set(&[Tag::Red]));
        assert_eq!(tags.len(), 2);
    }

    #[test]
    fn a_new_version_keeps_the_tags_when_the_old_one_is_recycled() {
        let mut tags = tagged(&[("/b/x", Tag::Red), ("/a/x", Tag::Blue), ("/a/z", Tag::Blue)]);
        let recycled = |name: &str| OpRecord::Recycled {
            original: p("/b").join(name),
            physical: p("/bin").join(name),
        };
        let copied = |name: &str| OpRecord::Copied {
            from: p("/a").join(name),
            to: p("/b").join(name),
            replaced: false,
        };
        let records = [
            recycled("x"),
            recycled("y"),
            copied("x"),
            copied("y"),
            copied("z"),
        ];
        let (steps, unsure) = tags.follow(&records, false);
        assert!(unsure.is_empty());
        assert_eq!(tags.of(&p("/b/x")), set(&[Tag::Red]));
        assert!(tags.of(&p("/b/y")).is_empty() && tags.of(&p("/b/z")).is_empty());
        // The same happens to the content of the file.
        let mut file = tagged(&[("/b/x", Tag::Red), ("/a/x", Tag::Blue), ("/a/z", Tag::Blue)]);
        steps.iter().for_each(|s| file.apply(s));
        assert!(file.is_same(&tags));
        // Undone: the copy goes, and the old version comes back.
        tags.follow(
            &[
                OpRecord::Recycled {
                    original: p("/b/x"),
                    physical: p("/bin/copy"),
                },
                OpRecord::Restored {
                    physical: p("/bin/x"),
                    to: p("/b/x"),
                },
            ],
            false,
        );
        assert_eq!(tags.of(&p("/b/x")), set(&[Tag::Red]));
    }

    #[test]
    fn recycled_items_keep_their_tags_out_of_sight() {
        let mut tags = tagged(&[("/a/x", Tag::Red), ("/a/x/y", Tag::Blue)]);
        let (original, physical) = (p("/a/x"), p("/bin/R1"));
        tags.follow(
            &[OpRecord::Recycled {
                original: original.clone(),
                physical: physical.clone(),
            }],
            false,
        );
        assert!(list(&tags).is_empty() && tags.in_use().is_empty());
        assert_eq!(tags.recycled().count(), 2);
        let mut gone = tags.clone();
        tags.follow(
            &[OpRecord::Restored {
                physical: physical.clone(),
                to: original,
            }],
            false,
        );
        assert_eq!(tags.of(&p("/a/x")), set(&[Tag::Red]));
        assert_eq!(tags.of(&p("/a/x/y")), set(&[Tag::Blue]));
        assert_eq!((list(&tags).len(), tags.recycled().count()), (2, 0));
        gone.follow(&[OpRecord::DeletedForever { path: physical }], false);
        assert!(gone.is_empty());
    }

    #[test]
    fn copies_get_no_tags() {
        let mut tags = tagged(&[("/a/x", Tag::Red), ("/b/x", Tag::Blue)]);
        let copied = |replaced| OpRecord::Copied {
            from: p("/a/x"),
            to: p("/b/x"),
            replaced,
        };
        assert_eq!(tags.follow(&[copied(true)], false).0, []);
        assert_eq!(tags.of(&p("/b/x")), set(&[Tag::Blue]));
        // Another program has removed the item that had this tag.
        tags.follow(&[copied(false)], false);
        assert_eq!(tags.of(&p("/b/x")), TagSet::NONE);
        assert_eq!(tags.of(&p("/a/x")), set(&[Tag::Red]));
    }

    #[test]
    fn merged_folders() {
        let mut tags = tagged(&[
            ("/a/d", Tag::Red),
            ("/a/d/1", Tag::Red),
            ("/b/d/1", Tag::Blue),
            ("/b/d/2", Tag::Green),
        ]);
        let (_, unsure) = tags.follow(&[moved("/a/d", "/b/d", true)], false);
        // Some of it may have been skipped, so only a look at the drive can tell.
        assert_eq!(unsure, [p("/a/d")]);
        assert_eq!(tags.of(&p("/a/d/1")), set(&[Tag::Red]));
        assert_eq!(tags.of(&p("/b/d")), set(&[Tag::Red]));
        assert_eq!(tags.of(&p("/b/d/1")), set(&[Tag::Red, Tag::Blue]));
        assert_eq!(tags.of(&p("/b/d/2")), set(&[Tag::Green]));
    }

    #[test]
    fn many_records_without_tags_cost_no_steps() {
        let mut tags = tagged(&[("/other/x", Tag::Red), ("/a/500", Tag::Blue)]);
        let records: Vec<_> = (0..1000)
            .map(|i| moved(&format!("/a/{i}"), &format!("/b/{i}"), false))
            .collect();
        let (steps, _) = tags.follow(&records, false);
        assert_eq!(steps.len(), 1);
        assert_eq!(tags.of(&p("/b/500")), set(&[Tag::Blue]));
    }

    #[test]
    fn names() {
        let mut tags = Tags::default();
        assert_eq!(tags.name(Tag::Red), "Red");
        tags.apply(&Change::Name(Tag::Red, "  Very\n urgent ".into()));
        tags.apply(&Change::Name(Tag::Blue, "Спешно".into()));
        tags.apply(&Change::Name(Tag::Green, "Red".into()));
        assert_eq!(tags.name(Tag::Red), "Very urgent");
        assert_eq!(tags.find("very URGENT"), Some(Tag::Red));
        assert_eq!(tags.find("спешно"), Some(Tag::Blue));
        // The colours always work, whatever the names are.
        for tag in Tag::ALL {
            assert_eq!(tags.find(tag.id()), Some(tag));
        }
        assert_eq!(tags.find("синьо"), Some(Tag::Blue));
        assert_eq!(tags.find("nothing"), None);
        tags.apply(&Change::Name(Tag::Red, " ".into()));
        assert_eq!(tags.name(Tag::Red), "Red");
        tags.apply(&Change::Name(Tag::Red, "x".repeat(500)));
        assert_eq!(tags.name(Tag::Red).len(), MAX_NAME);
    }

    #[test]
    fn locations_of_the_tags() {
        for tag in Tag::ALL {
            let loc = tag.location();
            assert_eq!(Tag::of_location(&loc), Some(tag));
            let Location::Search { query, .. } = loc else {
                panic!()
            };
            assert_eq!(Query::parse(&query, 0, 0).tags, [set(&[tag])]);
        }
        assert_eq!(Tag::of_location(&Location::Home), None);
    }

    #[test]
    fn round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join("tags.json");
        assert!(matches!(Tags::load(&file).unwrap(), Stored::Missing));
        let mut tags = tagged(&[
            ("/a/папка \"1\"", Tag::Red),
            ("/a/папка \"1\"", Tag::Grey),
            ("/b", Tag::Blue),
        ]);
        tags.apply(&Change::Name(Tag::Blue, "Работа".into()));
        tags.follow(
            &[OpRecord::Recycled {
                original: p("/b"),
                physical: p("/bin/b"),
            }],
            false,
        );
        let (saved, damaged) = tags.save(&file, &[]).unwrap();
        assert!(saved.is_same(&tags) && damaged.is_none());
        assert!(stored(&file).is_same(&tags));
        assert_eq!(
            std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[test]
    fn two_windows_write() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        let start = tagged(&[("/both", Tag::Red), ("/dir/x", Tag::Green)]);
        start.save(&file, &[]).unwrap();
        let (mut one, mut two) = (stored(&file), stored(&file));
        let mine = [
            add("/one", Tag::Blue),
            Change::Name(Tag::Red, "First".into()),
        ];
        let theirs = [
            Change::Set {
                paths: vec![p("/both")],
                add: TagSet::NONE,
                remove: Tag::Red.into(),
            },
            add("/two", Tag::Grey),
        ];
        mine.iter().for_each(|c| one.apply(c));
        theirs.iter().for_each(|c| two.apply(c));
        one.save(&file, &mine).unwrap();
        let (two, _) = two.save(&file, &theirs).unwrap();
        assert_eq!(two.of(&p("/one")), set(&[Tag::Blue]));
        assert_eq!(two.of(&p("/two")), set(&[Tag::Grey]));
        assert_eq!(two.of(&p("/both")), TagSet::NONE);
        assert_eq!(two.name(Tag::Red), "First");
        assert!(stored(&file).is_same(&two));

        // The first one, which does not know that yet, moves a folder.
        let (steps, _) = one.follow(&[moved("/dir", "/new", false)], false);
        one.save(&file, &steps).unwrap();
        let now = stored(&file);
        assert_eq!(now.of(&p("/new/x")), set(&[Tag::Green]));
        assert_eq!(now.of(&p("/two")), set(&[Tag::Grey]));
        assert_eq!(now.len(), 3);
    }

    #[test]
    fn many_windows_at_once_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        std::thread::scope(|s| {
            for window in 0..4 {
                let file = &file;
                s.spawn(move || {
                    let mut tags = Tags::default();
                    for i in 0..10 {
                        let change = add(&format!("/{window}/{i}"), Tag::Red);
                        tags.apply(&change);
                        tags = tags.save(file, &[change]).unwrap().0;
                    }
                });
            }
        });
        assert_eq!(stored(&file).len(), 40);
    }

    #[test]
    fn a_move_is_not_forgotten_because_another_window_missed_the_item() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        let mut one = tagged(&[("/a", Tag::Red)]);
        one.save(&file, &[]).unwrap();
        let other = stored(&file);
        other.save(&file, &[Change::Forget(vec![p("/a")])]).unwrap();
        let (steps, _) = one.follow(&[moved("/a", "/b", false)], false);
        let (now, _) = one.save(&file, &steps).unwrap();
        assert_eq!(now.of(&p("/b")), set(&[Tag::Red]));
    }

    #[test]
    fn a_window_moves_what_only_another_one_knows_to_have_a_tag() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        let mut mine = Tags::default();
        let records = [moved("/a", "/b", false)];
        let (steps, _) = mine.follow(&records, true);
        mine.save(&file, &steps).unwrap();
        assert!(!file.exists(), "nobody has any tags");
        tagged(&[("/a", Tag::Red)]).save(&file, &[]).unwrap();
        let (now, _) = mine.save(&file, &steps).unwrap();
        assert_eq!(now.of(&p("/b")), set(&[Tag::Red]));
        assert!(stored(&file).is_same(&now) && now.len() == 1);
    }

    #[test]
    fn a_damaged_file_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        for (n, text) in ["{ \"items\": [", "[]", ""].into_iter().enumerate() {
            std::fs::write(&file, text).unwrap();
            let tags = tagged(&[("/a", Tag::Red)]);
            let (now, kept) = tags.save(&file, &[add("/a", Tag::Red)]).unwrap();
            assert!(now.is_same(&tags) && stored(&file).is_same(&tags));
            // Earlier ones are not overwritten.
            assert_eq!(std::fs::read_to_string(kept.unwrap()).unwrap(), text);
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), n + 2);
        }
        std::fs::write(&file, "nonsense").unwrap();
        let Stored::Damaged(kept) = Tags::load(&file).unwrap() else {
            panic!()
        };
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "nonsense");
        assert!(!file.exists());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        // A folder in its place stands for everything that can't be read.
        std::fs::create_dir(&file).unwrap();
        let tags = tagged(&[("/a", Tag::Red)]);
        assert!(Tags::load(&file).is_err());
        assert!(tags.save(&file, &[add("/a", Tag::Red)]).is_err());
        assert!(file.is_dir());
    }

    #[test]
    fn damaged_items_do_not_harm_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tags.json");
        let good = serde_json::to_string(&p("/good")).unwrap();
        let text = format!(
            r#"{{"names": {{"red": 5, "blue": "B", "pink": "P"}}, "future": [1],
            "items": [7, {{}}, {{"path": "", "tags": ["red"]}}, {{"path": "x", "tags": "red"}},
            {{"path": "y", "tags": ["pink"]}}, {{"path": {good}, "tags": ["red", "pink", 3, "blue"]}}]}}"#
        );
        std::fs::write(&file, text).unwrap();
        let tags = stored(&file);
        assert_eq!(list(&tags), [(p("/good"), set(&[Tag::Red, Tag::Blue]))]);
        assert_eq!(tags.name(Tag::Blue), "B");
        // What a newer version has written stays.
        tags.save(&file, &[add("/new", Tag::Red)]).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("future"));
    }

    #[test]
    fn no_room() {
        let mut tags = Tags::default();
        let paths: Vec<_> = (0..MAX_TAGGED).map(|i| p(&format!("/{i}"))).collect();
        assert!(!tags.is_full_for(&paths));
        tags.apply(&Change::Set {
            paths: paths.clone(),
            add: Tag::Red.into(),
            remove: TagSet::NONE,
        });
        assert!(!tags.is_full_for(&paths[..10]));
        assert!(tags.is_full_for(&[p("/new")]));
    }
}
