use crate::entry::Entry;
use crate::i18n::{msg, tr};
use crate::natural::{base_letter, write_key};
use crate::text::{contains_folded, search_key};
use crate::{date, format};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;

pub use crate::natural::natural_cmp;
pub use crate::wildcard::wildcard_match;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Column {
    Name,
    Modified,
    Type,
    Size,
    Created,
    /// Containing folder (search results) or original location (Recycle Bin).
    Folder,
    /// Recycle Bin only.
    Deleted,
    Attributes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSpec {
    pub column: Column,
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GroupBy {
    None,
    Name,
    Modified,
    Type,
    Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ViewMode {
    ExtraLarge,
    Large,
    Medium,
    Small,
    List,
    Details,
    Tiles,
    Content,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ViewSpec {
    pub sort: SortSpec,
    pub group: GroupBy,
    pub show_hidden: bool,
    /// Hidden+System items ("protected operating system files").
    pub show_system: bool,
    pub folders_first: bool,
    /// Instant filter for the current folder. Case-insensitive substring; `*`/`?` switch to wildcard match.
    pub filter: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSpan {
    pub label: String,
    /// Range into `ViewModel::order`.
    pub start: u32,
    pub len: u32,
}

/// Result of filtering + sorting + grouping: indices into the entry list.
#[derive(Clone, Debug, Default)]
pub struct ViewModel {
    pub order: Vec<u32>,
    /// Empty when ungrouped; otherwise contiguous spans covering all of `order`.
    pub groups: Vec<GroupSpan>,
}

/// Below this many entries threads cost more than they save.
const PARALLEL_MIN: usize = 8192;
const CHUNK: usize = 4096;

/// Build the visible order. `now` = FILETIME ticks, `utc_offset_secs` = local offset (for date groups:
/// Today / Yesterday / Earlier this week / Last week / Earlier this month / Last month / Earlier this year / A long time ago).
/// `type_name` maps an entry to its display type (used for Type sort/group; called at most once per distinct extension).
/// Must handle 200k entries in well under 100 ms in release (precompute keys, rayon par_sort for large inputs).
///
/// Ties are always broken by ascending name. When the list is grouped by the column it is sorted by, the groups follow the
/// sort direction; otherwise they keep their natural order (newest, smallest, A first). With `folders_first`, folders form
/// the first group when grouping by type or size.
pub fn build_view(
    entries: &[Entry],
    spec: &ViewSpec,
    now: u64,
    utc_offset_secs: i32,
    type_name: &(dyn Fn(&Entry) -> String + Sync),
) -> ViewModel {
    let visible = filter(entries, spec);
    let types = (spec.sort.column == Column::Type || spec.group == GroupBy::Type)
        .then(|| Ranking::of_types(entries, &visible, type_name));
    let column = SortColumn::new(entries, &visible, spec.sort.column, types.as_ref());
    let grouping = Grouping::new(
        entries,
        &visible,
        spec,
        now,
        utc_offset_secs,
        types.as_ref(),
    );

    let keys = |chunk_index: usize, chunk: &[u32]| {
        let mut chunk_keys = ChunkKeys {
            bytes: Vec::with_capacity(chunk.len() * 24),
            rows: Vec::with_capacity(chunk.len()),
        };
        for (offset, &index) in chunk.iter().enumerate() {
            let (entry, position) = (&entries[index as usize], chunk_index * CHUNK + offset);
            let group = grouping.as_ref().map_or(0, |g| g.rank(entry, position));
            let below_folders = spec.folders_first && !entry.is_dir();
            let primary = column.key(entry, position);
            write_key(&entry.name, &mut chunk_keys.bytes);
            chunk_keys.rows.push(KeyRow {
                band: group * 2 + u32::from(below_folders),
                primary: if spec.sort.descending {
                    !primary
                } else {
                    primary
                },
                end: chunk_keys.bytes.len(),
                index,
            });
        }
        chunk_keys
    };
    let parallel = visible.len() >= PARALLEL_MIN;
    let chunks: Vec<ChunkKeys> = if parallel {
        visible
            .par_chunks(CHUNK)
            .enumerate()
            .map(|(i, chunk)| keys(i, chunk))
            .collect()
    } else {
        visible
            .chunks(CHUNK)
            .enumerate()
            .map(|(i, chunk)| keys(i, chunk))
            .collect()
    };
    let mut rows: Vec<Row> = Vec::with_capacity(visible.len());
    rows.extend(chunks.iter().flat_map(ChunkKeys::rows));

    let reverse_names = spec.sort.column == Column::Name && spec.sort.descending;
    let compare = |a: &Row, b: &Row| {
        let by_name = || {
            let (x, y) = if reverse_names { (b, a) } else { (a, b) };
            x.prefix
                .cmp(&y.prefix)
                .then_with(|| x.name_key.cmp(y.name_key))
                .then_with(|| {
                    let (x, y) = (&entries[x.index as usize], &entries[y.index as usize]);
                    x.name
                        .cmp(&y.name)
                        .then_with(|| folder_of(x).cmp(folder_of(y)))
                })
        };
        (a.band, a.primary)
            .cmp(&(b.band, b.primary))
            .then_with(by_name)
            .then_with(|| a.index.cmp(&b.index))
    };
    if parallel {
        rows.par_sort_unstable_by(compare);
    } else {
        rows.sort_unstable_by(compare);
    }

    let groups = grouping.map(|g| g.spans(&rows)).unwrap_or_default();
    ViewModel {
        order: rows.iter().map(|r| r.index).collect(),
        groups,
    }
}

/// Everything needed to compare two rows without going back to the entries.
struct Row<'a> {
    /// Group and folders-first; never affected by the sort direction.
    band: u32,
    primary: u64,
    /// First bytes of `name_key`, which decide most comparisons without a memory access.
    prefix: u64,
    name_key: &'a [u8],
    index: u32,
}

struct KeyRow {
    band: u32,
    primary: u64,
    /// End of the name key in `ChunkKeys::bytes`; it starts where the previous one ends.
    end: usize,
    index: u32,
}

struct ChunkKeys {
    bytes: Vec<u8>,
    rows: Vec<KeyRow>,
}

impl ChunkKeys {
    fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        let mut start = 0;
        self.rows.iter().map(move |row| {
            let name_key = &self.bytes[start..row.end];
            start = row.end;
            let mut prefix = [0u8; 8];
            let len = name_key.len().min(8);
            prefix[..len].copy_from_slice(&name_key[..len]);
            Row {
                band: row.band,
                primary: row.primary,
                prefix: u64::from_be_bytes(prefix),
                name_key,
                index: row.index,
            }
        })
    }
}

fn filter(entries: &[Entry], spec: &ViewSpec) -> Vec<u32> {
    let is_wildcard = spec.filter.contains(['*', '?']);
    let needle = search_key(&spec.filter);
    let keep = |entry: &Entry| {
        (!entry.is_hidden() || spec.show_hidden && (spec.show_system || !entry.is_system()))
            && (needle.is_empty()
                || if is_wildcard {
                    wildcard_match(&needle, &entry.name)
                } else {
                    contains_folded(&entry.name, &needle)
                })
    };
    if entries.len() < PARALLEL_MIN {
        return (0u32..)
            .zip(entries)
            .filter(|(_, e)| keep(e))
            .map(|(i, _)| i)
            .collect();
    }
    let chunks: Vec<Vec<u32>> = entries
        .par_chunks(CHUNK)
        .enumerate()
        .map(|(c, chunk)| {
            ((c * CHUNK) as u32..)
                .zip(chunk)
                .filter(|(_, e)| keep(e))
                .map(|(i, _)| i)
                .collect()
        })
        .collect();
    chunks.concat()
}

/// Folder shown in the Folder column.
fn folder_of(entry: &Entry) -> &OsStr {
    match (&entry.recycle, &entry.parent) {
        (Some(recycle), _) => recycle.original_dir.as_os_str(),
        (None, Some(parent)) => parent.as_os_str(),
        (None, None) => OsStr::new(""),
    }
}

/// Ranks of a text property with few distinct values.
struct Ranking {
    /// Per visible position: index into `labels`.
    ranks: Vec<u32>,
    /// Distinct texts in natural order.
    labels: Vec<String>,
}

impl Ranking {
    /// `id_of` returns a small id per entry and pushes the text of every new id.
    fn new<'a>(
        entries: &'a [Entry],
        visible: &[u32],
        mut id_of: impl FnMut(&'a Entry, &mut Vec<String>) -> usize,
    ) -> Self {
        let mut texts = Vec::new();
        let ids: Vec<usize> = visible
            .iter()
            .map(|&i| id_of(&entries[i as usize], &mut texts))
            .collect();
        let mut labels = texts.clone();
        labels.sort_unstable_by(|a, b| natural_cmp(a, b));
        labels.dedup();
        let rank_of_id: Vec<u32> = texts
            .iter()
            .map(|t| {
                labels
                    .binary_search_by(|l| natural_cmp(l, t))
                    .unwrap_or_default() as u32
            })
            .collect();
        Self {
            ranks: ids.into_iter().map(|id| rank_of_id[id]).collect(),
            labels,
        }
    }

    /// One id per extension (ignoring case) and one for folders.
    fn of_types(
        entries: &[Entry],
        visible: &[u32],
        type_name: &(dyn Fn(&Entry) -> String + Sync),
    ) -> Self {
        let mut folder = None;
        // Spelling as found -> id; saves folding every single extension.
        let mut spellings: HashMap<&str, usize> = HashMap::new();
        let mut folded: HashMap<String, usize> = HashMap::new();
        Self::new(entries, visible, |entry, texts| {
            let mut new_id = || {
                texts.push(type_name(entry));
                texts.len() - 1
            };
            if entry.is_dir() {
                return *folder.get_or_insert_with(new_id);
            }
            *spellings.entry(entry.ext()).or_insert_with_key(|ext| {
                *folded.entry(search_key(ext)).or_insert_with(&mut new_id)
            })
        })
    }

    fn of_folders(entries: &[Entry], visible: &[u32]) -> Self {
        let mut ids: HashMap<&OsStr, usize> = HashMap::new();
        Self::new(entries, visible, |entry, texts| {
            *ids.entry(folder_of(entry)).or_insert_with_key(|folder| {
                texts.push(folder.to_string_lossy().into_owned());
                texts.len() - 1
            })
        })
    }

    fn of_attributes(entries: &[Entry], visible: &[u32]) -> Self {
        let mut ids: HashMap<u32, usize> = HashMap::new();
        Self::new(entries, visible, |entry, texts| {
            *ids.entry(entry.attrs).or_insert_with(|| {
                texts.push(format::attributes(entry.attrs));
                texts.len() - 1
            })
        })
    }
}

/// The sort column reduced to one integer per row.
enum SortColumn<'a> {
    Name,
    Modified,
    Created,
    Deleted,
    Size,
    Type(&'a Ranking),
    Text(Ranking),
}

impl<'a> SortColumn<'a> {
    fn new(entries: &[Entry], visible: &[u32], column: Column, types: Option<&'a Ranking>) -> Self {
        match (column, types) {
            (Column::Type, Some(types)) => Self::Type(types),
            (Column::Name | Column::Type, _) => Self::Name,
            (Column::Modified, _) => Self::Modified,
            (Column::Created, _) => Self::Created,
            (Column::Deleted, _) => Self::Deleted,
            (Column::Size, _) => Self::Size,
            (Column::Folder, _) => Self::Text(Ranking::of_folders(entries, visible)),
            (Column::Attributes, _) => Self::Text(Ranking::of_attributes(entries, visible)),
        }
    }

    fn key(&self, entry: &Entry, position: usize) -> u64 {
        match self {
            Self::Name => 0,
            Self::Modified => entry.modified,
            Self::Created => entry.created,
            Self::Deleted => entry.recycle.as_ref().map_or(0, |r| r.deleted),
            Self::Size => entry.size,
            Self::Type(ranking) => u64::from(ranking.ranks[position]),
            Self::Text(ranking) => u64::from(ranking.ranks[position]),
        }
    }
}

const NAME_GROUPS: [&str; 8] = [
    "0 – 9",
    "A – H",
    "I – P",
    "Q – Z",
    "А – И",
    "Й – Р",
    "С – Я",
    msg("Other"),
];

const DATE_GROUPS: [&str; 10] = [
    msg("In the future"),
    msg("Today"),
    msg("Yesterday"),
    msg("Earlier this week"),
    msg("Last week"),
    msg("Earlier this month"),
    msg("Last month"),
    msg("Earlier this year"),
    msg("A long time ago"),
    msg("Unspecified"),
];
const DATE_UNSPECIFIED: usize = 9;

const SIZE_GROUPS: [&str; 8] = [
    msg("Folders"),
    msg("Empty (0 KB)"),
    msg("Tiny (0 – 16 KB)"),
    msg("Small (16 KB – 1 MB)"),
    msg("Medium (1 – 128 MB)"),
    msg("Large (128 MB – 1 GB)"),
    msg("Huge (1 – 4 GB)"),
    msg("Gigantic (> 4 GB)"),
];

enum GroupKey<'a> {
    Name,
    /// First tick of each of the first eight `DATE_GROUPS`, descending.
    Modified([u64; 8]),
    Size,
    Type(&'a Ranking),
}

impl GroupKey<'_> {
    /// Index of the entry's group label.
    fn label(&self, entry: &Entry, position: usize) -> usize {
        match self {
            Self::Name => match entry.name.chars().next().map(base_letter) {
                Some('0'..='9') => 0,
                Some('A'..='H') => 1,
                Some('I'..='P') => 2,
                Some('Q'..='Z') => 3,
                Some('А'..='И') => 4,
                Some('Й'..='Р') => 5,
                Some('С'..='Я') => 6,
                _ => 7,
            },
            Self::Modified(_) if entry.modified == 0 => DATE_UNSPECIFIED,
            Self::Modified(starts) => starts
                .iter()
                .position(|&s| entry.modified >= s)
                .unwrap_or(starts.len()),
            Self::Size if entry.is_dir() => 0,
            Self::Size => match entry.size {
                0 => 1,
                1..=0x4000 => 2,
                0x4001..=0x10_0000 => 3,
                0x10_0001..=0x800_0000 => 4,
                0x800_0001..=0x4000_0000 => 5,
                0x4000_0001..=0x1_0000_0000 => 6,
                _ => 7,
            },
            Self::Type(ranking) => ranking.ranks[position] as usize,
        }
    }
}

fn date_group_starts(now: u64, utc_offset_secs: i32) -> [u64; 8] {
    let today = date::local_day(now, utc_offset_secs);
    let monday = today - i64::from(date::weekday(today));
    let (year, month, _) = date::date_from_day(today);
    let last_month = if month == 1 {
        (year - 1, 12)
    } else {
        (year, month - 1)
    };
    [
        today + 1,
        today,
        today - 1,
        monday,
        monday - 7,
        date::day_from_date(year, month, 1),
        date::day_from_date(last_month.0, last_month.1, 1),
        date::day_from_date(year, 1, 1),
    ]
    .map(|day| date::day_start(day, utc_offset_secs))
}

struct Grouping<'a> {
    key: GroupKey<'a>,
    labels: Vec<&'a str>,
    /// Label indices in display order.
    sequence: Vec<usize>,
    /// Inverse of `sequence`.
    place: Vec<u32>,
}

impl<'a> Grouping<'a> {
    fn new(
        entries: &[Entry],
        visible: &[u32],
        spec: &ViewSpec,
        now: u64,
        utc_offset_secs: i32,
        types: Option<&'a Ranking>,
    ) -> Option<Self> {
        let SortSpec { column, descending } = spec.sort;
        let (key, labels, reverse) = match (spec.group, types) {
            (GroupBy::Name, _) => (
                GroupKey::Name,
                NAME_GROUPS.map(tr).to_vec(),
                column == Column::Name && descending,
            ),
            (GroupBy::Modified, _) => {
                let starts = date_group_starts(now, utc_offset_secs);
                (
                    GroupKey::Modified(starts),
                    DATE_GROUPS.map(tr).to_vec(),
                    column == Column::Modified && !descending,
                )
            }
            (GroupBy::Size, _) => (
                GroupKey::Size,
                SIZE_GROUPS.map(tr).to_vec(),
                column == Column::Size && descending,
            ),
            (GroupBy::Type, Some(types)) => {
                let labels = types.labels.iter().map(String::as_str).collect();
                (
                    GroupKey::Type(types),
                    labels,
                    column == Column::Type && descending,
                )
            }
            (GroupBy::None, _) | (GroupBy::Type, None) => return None,
        };

        let mut sequence: Vec<usize> = (0..labels.len()).collect();
        if reverse {
            sequence.reverse();
        }
        let first = match &key {
            GroupKey::Size if spec.folders_first => Some(0),
            GroupKey::Type(types) if spec.folders_first => visible
                .iter()
                .position(|&i| entries[i as usize].is_dir())
                .map(|p| types.ranks[p] as usize),
            _ => None,
        };
        let last = matches!(key, GroupKey::Modified(_)).then_some(DATE_UNSPECIFIED);
        // `false` sorts before `true`; the sort is stable.
        sequence.sort_by_key(|&label| (Some(label) != first, Some(label) == last));

        let mut place = vec![0; labels.len()];
        for (rank, &label) in (0u32..).zip(&sequence) {
            place[label] = rank;
        }
        Some(Self {
            key,
            labels,
            sequence,
            place,
        })
    }

    /// Position of the entry's group in display order.
    fn rank(&self, entry: &Entry, position: usize) -> u32 {
        self.place[self.key.label(entry, position)]
    }

    fn spans(&self, rows: &[Row]) -> Vec<GroupSpan> {
        let mut start = 0;
        rows.chunk_by(|a, b| a.band / 2 == b.band / 2)
            .map(|group| {
                let label = self.labels[self.sequence[group[0].band as usize / 2]].to_owned();
                let span = GroupSpan {
                    label,
                    start,
                    len: group.len() as u32,
                };
                start += span.len;
                span
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::*;
    use crate::format::filetime_from_unix;
    use crate::testutil::Rng;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::time::Instant;

    const DAY: u64 = date::TICKS_PER_DAY;

    fn entry(name: &str, attrs: u32, size: u64, modified: u64) -> Entry {
        Entry::new(name.as_ref(), attrs, size, modified, 0)
    }
    fn file(name: &str) -> Entry {
        entry(name, 0, 0, 0)
    }
    fn dir(name: &str) -> Entry {
        entry(name, ATTR_DIRECTORY, 0, 0)
    }
    fn spec(column: Column, descending: bool, group: GroupBy) -> ViewSpec {
        ViewSpec {
            sort: SortSpec { column, descending },
            group,
            show_hidden: false,
            show_system: false,
            folders_first: true,
            filter: String::new(),
        }
    }
    fn type_name(e: &Entry) -> String {
        if e.is_dir() {
            "File folder".into()
        } else {
            format!("{} File", e.ext().to_uppercase())
        }
    }
    fn build(entries: &[Entry], spec: &ViewSpec) -> ViewModel {
        build_view(entries, spec, 0, 0, &type_name)
    }
    fn names<'a>(entries: &'a [Entry], view: &ViewModel) -> Vec<&'a str> {
        view.order
            .iter()
            .map(|&i| &*entries[i as usize].name)
            .collect()
    }
    /// ["label: a b", ...]
    fn grouped(entries: &[Entry], view: &ViewModel) -> Vec<String> {
        let all = names(entries, view);
        let mut next = 0;
        let lines = view
            .groups
            .iter()
            .map(|g| {
                assert_eq!(g.start, next, "spans must be contiguous");
                assert!(g.len > 0);
                next += g.len;
                format!(
                    "{}: {}",
                    g.label,
                    all[g.start as usize..next as usize].join(" ")
                )
            })
            .collect();
        assert_eq!(next as usize, all.len(), "spans must cover everything");
        lines
    }

    #[test]
    fn sorts_by_name_with_folders_first() {
        let e = [file("b10"), dir("z"), file("B2"), dir("a"), file("a")];
        assert_eq!(
            names(&e, &build(&e, &spec(Column::Name, false, GroupBy::None))),
            ["a", "z", "a", "B2", "b10"]
        );
        assert_eq!(
            names(&e, &build(&e, &spec(Column::Name, true, GroupBy::None))),
            ["z", "a", "b10", "B2", "a"]
        );
        let mixed = ViewSpec {
            folders_first: false,
            ..spec(Column::Name, false, GroupBy::None)
        };
        assert_eq!(build(&e, &mixed).order, [3, 4, 2, 0, 1]);
        assert!(build(&[], &mixed).order.is_empty());
    }

    #[test]
    fn sorts_by_other_columns_with_names_ascending_on_ties() {
        let mut e = [
            entry("b.txt", 1, 5, 30),
            entry("a.zip", 2 << 4, 5, 10),
            entry("c.TXT", 1, 1, 20),
            dir("d2"),
            dir("d1"),
        ];
        e[0].created = 7;
        let order = |column, descending| build(&e, &spec(column, descending, GroupBy::None)).order;
        assert_eq!(order(Column::Size, false), [4, 3, 2, 1, 0]);
        assert_eq!(order(Column::Size, true), [4, 3, 1, 0, 2]);
        assert_eq!(order(Column::Modified, true), [4, 3, 0, 2, 1]);
        assert_eq!(order(Column::Created, true), [4, 3, 0, 1, 2]);
        assert_eq!(order(Column::Type, false), [4, 3, 0, 2, 1]);
        assert_eq!(order(Column::Type, true), [4, 3, 1, 0, 2]);
        assert_eq!(order(Column::Attributes, false), [4, 3, 1, 0, 2]);
    }

    #[test]
    fn sorts_by_folder_and_deletion_date() {
        let result = |name: &str, folder: &str| Entry {
            parent: Some(Path::new(folder).into()),
            ..file(name)
        };
        let e = [
            result("a", r"C:\x10"),
            result("b", r"C:\x9"),
            result("a", r"C:\x9"),
            result("a", r"C:\x1"),
        ];
        assert_eq!(
            build(&e, &spec(Column::Folder, false, GroupBy::None)).order,
            [3, 2, 1, 0]
        );
        assert_eq!(
            build(&e, &spec(Column::Name, false, GroupBy::None)).order,
            [3, 0, 2, 1],
            "same names: by folder"
        );
        let recycled = |name: &str, folder: &str, deleted| {
            let info = RecycleInfo {
                physical: name.into(),
                original_dir: folder.into(),
                deleted,
            };
            Entry {
                recycle: Some(Box::new(info)),
                ..file(name)
            }
        };
        let e = [
            recycled("a", r"D:\", 5),
            recycled("b", r"C:\", 9),
            recycled("c", r"C:\", 1),
        ];
        assert_eq!(
            build(&e, &spec(Column::Deleted, true, GroupBy::None)).order,
            [1, 0, 2]
        );
        assert_eq!(
            build(&e, &spec(Column::Folder, false, GroupBy::None)).order,
            [1, 2, 0]
        );
    }

    #[test]
    fn hidden_system_and_filter() {
        let e = [
            file("plain"),
            entry("hidden", ATTR_HIDDEN, 0, 0),
            entry("protected", ATTR_HIDDEN | ATTR_SYSTEM, 0, 0),
            entry("system", ATTR_SYSTEM, 0, 0),
        ];
        let shown = |show_hidden, show_system, filter: &str| {
            let s = ViewSpec {
                show_hidden,
                show_system,
                filter: filter.into(),
                ..spec(Column::Name, false, GroupBy::None)
            };
            names(&e, &build(&e, &s))
        };
        assert_eq!(shown(false, false, ""), ["plain", "system"]);
        assert_eq!(shown(false, true, ""), ["plain", "system"]);
        assert_eq!(shown(true, false, ""), ["hidden", "plain", "system"]);
        assert_eq!(
            shown(true, true, ""),
            ["hidden", "plain", "protected", "system"]
        );
        assert_eq!(shown(true, true, "TE"), ["protected", "system"]);
        assert_eq!(shown(true, true, "*TE"), Vec::<&str>::new());
        assert_eq!(shown(true, true, "S*TE?"), ["system"]);
        assert_eq!(shown(true, true, "*.*").len(), 4);
    }

    #[test]
    fn groups_by_name() {
        let e = [
            "zeta",
            "9",
            "Élan",
            "борис",
            "_x",
            "Ёлка",
            "яна",
            "ivan",
            "10",
            "alpha",
        ]
        .map(file);
        let view = build(&e, &spec(Column::Name, false, GroupBy::Name));
        let expected = [
            "0 – 9: 9 10",
            "A – H: alpha Élan",
            "I – P: ivan",
            "Q – Z: zeta",
            "А – И: борис Ёлка",
            "С – Я: яна",
            "Other: _x",
        ];
        assert_eq!(grouped(&e, &view), expected);
        let view = build(&e, &spec(Column::Name, true, GroupBy::Name));
        assert_eq!(grouped(&e, &view)[0], "Other: _x");
        assert_eq!(grouped(&e, &view)[6], "0 – 9: 10 9");
    }

    #[test]
    fn groups_by_size_and_type() {
        let e = [
            entry("tiny.txt", 0, 0x4000, 0),
            entry("empty.zip", 0, 0, 0),
            entry("small.txt", 0, 0x4001, 0),
            dir("folder"),
            entry("huge.zip", 0, 1 << 32, 0),
            entry("giant", 0, (1 << 32) + 1, 0),
        ];
        let sizes = |s: &ViewSpec| grouped(&e, &build(&e, s));
        let ascending = sizes(&spec(Column::Name, true, GroupBy::Size));
        assert_eq!(
            ascending,
            [
                "Folders: folder",
                "Empty (0 KB): empty.zip",
                "Tiny (0 – 16 KB): tiny.txt",
                "Small (16 KB – 1 MB): small.txt",
                "Huge (1 – 4 GB): huge.zip",
                "Gigantic (> 4 GB): giant",
            ]
        );
        let descending = sizes(&spec(Column::Size, true, GroupBy::Size));
        assert_eq!(
            descending[..2],
            ["Folders: folder", "Gigantic (> 4 GB): giant"]
        );
        let mixed = ViewSpec {
            folders_first: false,
            ..spec(Column::Size, true, GroupBy::Size)
        };
        assert_eq!(
            sizes(&mixed).last().map(String::as_str),
            Some("Folders: folder")
        );

        let types = |s: &ViewSpec| grouped(&e, &build(&e, s));
        let expected = [
            "File folder: folder",
            " File: giant",
            "TXT File: small.txt tiny.txt",
            "ZIP File: empty.zip huge.zip",
        ];
        assert_eq!(types(&spec(Column::Name, false, GroupBy::Type)), expected);
        let mixed = ViewSpec {
            folders_first: false,
            ..spec(Column::Type, true, GroupBy::Type)
        };
        assert_eq!(
            types(&mixed),
            [
                "ZIP File: empty.zip huge.zip",
                "TXT File: small.txt tiny.txt",
                expected[0],
                expected[1]
            ]
        );
    }

    /// Group label of a file modified at local `date`, seen from local `now` (both y, m, d, h).
    fn date_label(now: (i32, u32, u32, u64), date: (i32, u32, u32, u64), offset: i32) -> String {
        let ticks = |(y, m, d, h): (i32, u32, u32, u64)| {
            date::day_start(date::day_from_date(y, m, d), offset) + h * 3600 * date::TICKS_PER_SEC
        };
        let e = [entry("x", 0, 0, ticks(date))];
        let view = build_view(
            &e,
            &spec(Column::Name, false, GroupBy::Modified),
            ticks(now),
            offset,
            &type_name,
        );
        view.groups[0].label.clone()
    }

    #[test]
    fn date_groups_follow_the_local_calendar() {
        // Thursday, 2024-03-14.
        let now = (2024, 3, 14, 1);
        for offset in [0, 7200, -18_000, 20_700] {
            for (date, label) in [
                ((2024, 3, 15, 0), "In the future"),
                ((2024, 3, 14, 23), "Today"),
                ((2024, 3, 14, 0), "Today"),
                ((2024, 3, 13, 23), "Yesterday"),
                ((2024, 3, 13, 0), "Yesterday"),
                ((2024, 3, 12, 23), "Earlier this week"),
                ((2024, 3, 11, 0), "Earlier this week"),
                ((2024, 3, 10, 23), "Last week"),
                ((2024, 3, 4, 0), "Last week"),
                ((2024, 3, 3, 23), "Earlier this month"),
                ((2024, 3, 1, 0), "Earlier this month"),
                ((2024, 2, 29, 23), "Last month"),
                ((2024, 2, 1, 0), "Last month"),
                ((2024, 1, 31, 23), "Earlier this year"),
                ((2024, 1, 1, 0), "Earlier this year"),
                ((2023, 12, 31, 23), "A long time ago"),
            ] {
                assert_eq!(date_label(now, date, offset), label, "{date:?} at {offset}");
            }
        }
    }

    #[test]
    fn date_groups_at_awkward_moments() {
        // Monday: yesterday already belongs to last week, but is still "Yesterday".
        assert_eq!(
            date_label((2024, 3, 11, 9), (2024, 3, 10, 9), 0),
            "Yesterday"
        );
        assert_eq!(
            date_label((2024, 3, 11, 9), (2024, 3, 9, 9), 0),
            "Last week"
        );
        // Early January.
        assert_eq!(
            date_label((2025, 1, 2, 9), (2024, 12, 31, 9), 0),
            "Earlier this week"
        );
        assert_eq!(
            date_label((2025, 1, 2, 9), (2024, 12, 24, 9), 0),
            "Last week"
        );
        assert_eq!(
            date_label((2025, 1, 2, 9), (2024, 12, 1, 9), 0),
            "Last month"
        );
        assert_eq!(
            date_label((2025, 1, 2, 9), (2024, 11, 30, 9), 0),
            "A long time ago"
        );
    }

    #[test]
    fn date_group_order_follows_the_sort() {
        let now = filetime_from_unix(1_710_403_200); // 2024-03-14 08:00 UTC
        let e = [
            entry("old", 0, 0, DAY),
            entry("none", 0, 0, 0),
            entry("new", 0, 0, now),
            entry("y", 0, 0, now - DAY),
        ];
        let labels = |column, descending| {
            let view = build_view(
                &e,
                &spec(column, descending, GroupBy::Modified),
                now,
                0,
                &type_name,
            );
            grouped(&e, &view)
        };
        let newest_first = [
            "Today: new",
            "Yesterday: y",
            "A long time ago: old",
            "Unspecified: none",
        ];
        assert_eq!(labels(Column::Name, false), newest_first);
        assert_eq!(labels(Column::Modified, true), newest_first);
        let oldest_first = [
            "A long time ago: old",
            "Yesterday: y",
            "Today: new",
            "Unspecified: none",
        ];
        assert_eq!(labels(Column::Modified, false), oldest_first);
    }

    #[test]
    fn type_name_is_called_once_per_extension() {
        let mut e: Vec<Entry> = (0..20_000)
            .map(|i| {
                file(&format!(
                    "{i}.{}",
                    ["txt", "TXT", "Txt", "rs", "жЖ", "ЖЖ"][i % 6]
                ))
            })
            .collect();
        e.extend([dir("a.txt"), dir("b"), file("none"), file(".dot")]);
        let calls = AtomicUsize::new(0);
        let counting = |entry: &Entry| {
            calls.fetch_add(1, Relaxed);
            type_name(entry)
        };
        build_view(
            &e,
            &spec(Column::Type, false, GroupBy::Type),
            0,
            0,
            &counting,
        );
        assert_eq!(calls.load(Relaxed), 5, "txt, rs, жж, folder, no extension");
        build_view(
            &e,
            &spec(Column::Size, false, GroupBy::Size),
            0,
            0,
            &counting,
        );
        assert_eq!(calls.load(Relaxed), 5);
    }

    fn random_entries(count: usize) -> Vec<Entry> {
        let mut rng = Rng::new(9);
        let words = ["IMG_", "report ", "Отчет ", "node", "a", "Résumé-", "DSC0"];
        let exts = ["jpg", "TXT", "txt", "rs", "", "tar.gz"];
        (0..count)
            .map(|_| {
                let attrs = if rng.below(10) == 0 {
                    ATTR_DIRECTORY
                } else {
                    rng.pick(&[0, 1, ATTR_HIDDEN, 32])
                };
                let name = format!(
                    "{}{}.{}",
                    rng.pick(&words),
                    rng.below(count),
                    rng.pick(&exts)
                );
                entry(
                    &name,
                    attrs,
                    rng.next() % 5000,
                    rng.next() % (400_000 * DAY),
                )
            })
            .collect()
    }

    /// The optimised path against a straightforward comparison, on both sides of the parallel threshold.
    #[test]
    fn agrees_with_a_simple_sort() {
        for count in [500, PARALLEL_MIN + 5000] {
            let e = random_entries(count);
            for (column, descending) in [
                (Column::Name, false),
                (Column::Name, true),
                (Column::Size, true),
                (Column::Modified, false),
            ] {
                let view = build(&e, &spec(column, descending, GroupBy::None));
                let mut expected: Vec<u32> = (0..count as u32)
                    .filter(|&i| !e[i as usize].is_hidden())
                    .collect();
                expected.sort_by(|&a, &b| {
                    let (x, y) = (&e[a as usize], &e[b as usize]);
                    let names = natural_cmp(&x.name, &y.name);
                    let main = match column {
                        Column::Size => x.size.cmp(&y.size),
                        Column::Modified => x.modified.cmp(&y.modified),
                        _ => names,
                    };
                    let main = if descending { main.reverse() } else { main };
                    y.is_dir().cmp(&x.is_dir()).then(main).then(names)
                });
                assert!(view.order == expected, "{column:?} {descending} {count}");
            }
        }
    }

    #[test]
    #[ignore = "timing; run in release with --nocapture"]
    fn timing_200k() {
        let e = random_entries(200_000);
        let sequential: Vec<Entry> = (0..200_000)
            .map(|i| file(&format!("file_with_a_common_prefix_{i}.dat")))
            .collect();
        let now = filetime_from_unix(1_710_403_200);
        for (what, entries, s) in [
            ("name", &e, spec(Column::Name, false, GroupBy::None)),
            (
                "name, common prefix",
                &sequential,
                spec(Column::Name, false, GroupBy::None),
            ),
            ("size desc", &e, spec(Column::Size, true, GroupBy::None)),
            ("type", &e, spec(Column::Type, false, GroupBy::None)),
            (
                "modified, grouped",
                &e,
                spec(Column::Modified, true, GroupBy::Modified),
            ),
            (
                "name, filter",
                &e,
                ViewSpec {
                    filter: "12".into(),
                    ..spec(Column::Name, false, GroupBy::None)
                },
            ),
        ] {
            let mut times: Vec<f64> = (0..11)
                .map(|_| {
                    let start = Instant::now();
                    std::hint::black_box(build_view(entries, &s, now, 7200, &type_name));
                    start.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            times.sort_by(f64::total_cmp);
            println!(
                "{what:>20}: median {:.1} ms, worst {:.1} ms",
                times[5], times[10]
            );
            assert!(times[5] < 100.0, "{what}");
        }
    }
}
