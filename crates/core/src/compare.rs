//! What is different between two folders, and what has to be done to make one of them like the other. Reading them is the
//! task of `fx_fs::compare`.
//!
//! In doubt an item counts as not compared, and then nothing is ever done with it: a folder that could not be read must not
//! look like an empty one, or everything in the other one would look superfluous.
use crate::location;
use crate::natural;
use crate::ops::{Contents, Replace, Seen, Surplus, SyncPlan};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::ops::Range;
use std::path::{Path, PathBuf};

const SECOND: u64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    pub fn other(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    /// Stands for something elsewhere. Never followed.
    Link,
}

/// An item on one of the two sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub kind: Kind,
    /// Its contents are only in the cloud.
    pub online: bool,
    pub size: u64,
    /// FILETIME ticks.
    pub modified: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Newer {
    Left,
    Right,
    /// The dates are the same, or it is not certain.
    Neither,
}

/// Why an item could not be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    Link,
    Unreadable,
    /// Several items in one folder have names that are the same on most drives.
    Alike,
    /// The contents were asked for, and are only in the cloud.
    Online,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    OnlyLeft,
    OnlyRight,
    /// A folder on both sides. What is in it are items of their own.
    Both,
    Same,
    Different(Newer),
    /// A file on one side, a folder on the other.
    Clash,
    Unknown(Why),
}

impl State {
    pub fn is_only(self, side: Side) -> bool {
        self == if side == Side::Left {
            Self::OnlyLeft
        } else {
            Self::OnlyRight
        }
    }
    fn is_one_sided(self) -> bool {
        matches!(self, Self::OnlyLeft | Self::OnlyRight)
    }
}

/// Whether an item only holds what the drive cannot store for another one next to it. The system takes it along with that one.
pub fn is_part(name: &OsStr, exists: &dyn Fn(&OsStr) -> bool) -> bool {
    cfg!(target_os = "macos")
        && name
            .to_str()
            .and_then(|n| n.strip_prefix("._"))
            .is_some_and(|owner| exists(OsStr::new(owner)))
}

/// Whether a file is only one of those with which the engine finds out if one folder is inside another one. It should have
/// removed it. Somebody's file with such a name would not be empty.
pub fn is_mark(name: &OsStr, size: u64) -> bool {
    let number = || {
        let name = name.to_str()?.strip_suffix(".tmp")?;
        name.strip_prefix("~copy-")
            .or_else(|| name.strip_prefix(".~compare-"))
    };
    let is_hex = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_hexdigit());
    size == 0 && number().is_some_and(|n| n.contains('-') && n.split('-').all(is_hex))
}

/// How exactly the drives of both folders can store a date.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    tolerance: u64,
    /// FAT stores the time on the clock on the wall, which jumps by an hour twice a year and when somebody travels.
    on_the_wall: bool,
    /// It is known that this is so, and not only possible.
    is_fat: bool,
}

impl Clock {
    /// From the names of the file systems.
    pub fn of(left: &str, right: &str) -> Self {
        let one = |name: &str| match name.to_ascii_lowercase().as_str() {
            "fat" | "fat12" | "fat16" | "fat32" | "msdos" => (2 * SECOND, true, true),
            "exfat" => (2 * SECOND, false, false),
            "hfs" => (SECOND - 1, false, false),
            // Not known, so it may be any of them. macOS does not tell what a server has.
            "" | "smbfs" | "afpfs" | "nfs" | "webdav" => (2 * SECOND, true, false),
            _ => (0, false, false),
        };
        let (a, b) = (one(left), one(right));
        Self {
            tolerance: a.0.max(b.0),
            on_the_wall: a.1 || b.1,
            is_fat: a.2 || b.2,
        }
    }

    fn is_same(self, left: u64, right: u64) -> bool {
        let apart = left.abs_diff(right);
        apart <= self.tolerance || (self.is_fat && apart.abs_diff(HOUR) <= self.tolerance)
    }

    /// Whether the difference may only come from the clock, so that the older date may be that of the newer file.
    fn is_uncertain(self, left: u64, right: u64) -> bool {
        /// Time zones differ by a multiple of this.
        const STEP: u64 = HOUR / 4;
        let apart = left.abs_diff(right);
        let from_step = (apart % STEP).min(STEP - apart % STEP);
        apart <= self.tolerance
            || self.on_the_wall
                && (apart <= HOUR + self.tolerance
                    || apart <= 14 * HOUR + self.tolerance && from_step <= self.tolerance)
    }

    /// `Neither` also if it is not certain.
    pub fn newer(self, left: u64, right: u64) -> Newer {
        if left == 0 || right == 0 || self.is_uncertain(left, right) {
            Newer::Neither
        } else if left > right {
            Newer::Left
        } else {
            Newer::Right
        }
    }

    pub fn state(self, left: Option<&Found>, right: Option<&Found>) -> State {
        let kinds = (left.map(|f| f.kind), right.map(|f| f.kind));
        match (left, right) {
            _ if [kinds.0, kinds.1].contains(&Some(Kind::Link)) => State::Unknown(Why::Link),
            (Some(a), Some(b)) if a.kind == b.kind => {
                if a.kind == Kind::Folder {
                    return State::Both;
                }
                // A date that is not known says nothing about whether the files are the same.
                let known = a.modified == b.modified || (a.modified != 0 && b.modified != 0);
                if known && a.size == b.size && self.is_same(a.modified, b.modified) {
                    State::Same
                } else {
                    State::Different(self.newer(a.modified, b.modified))
                }
            }
            (Some(_), Some(_)) => State::Clash,
            (Some(_), None) => State::OnlyLeft,
            (None, _) => State::OnlyRight,
        }
    }
}

const HOUR: u64 = 3600 * SECOND;

/// Not in a folder of the comparison, but directly in the folders that are compared.
pub const TOP: u32 = u32::MAX;

#[derive(Clone, Debug)]
pub struct Item {
    /// The folder it is in, or `TOP`.
    parent: u32,
    /// As on the left, or on the right if it is only there.
    name: Box<OsStr>,
    /// On the right, if it is spelled differently there.
    right_name: Option<Box<OsStr>>,
    pub left: Option<Found>,
    pub right: Option<Found>,
    pub state: State,
    inside: Range<u32>,
}

impl Item {
    pub fn is_folder(&self) -> bool {
        let is_folder = |f: &Option<Found>| f.is_none_or(|f| f.kind == Kind::Folder);
        is_folder(&self.left) && is_folder(&self.right)
    }
    pub fn name_on(&self, side: Side) -> &OsStr {
        match (&self.right_name, side) {
            (Some(name), Side::Right) => name,
            _ => &self.name,
        }
    }
    pub fn on(&self, side: Side) -> Option<&Found> {
        match side {
            Side::Left => self.left.as_ref(),
            Side::Right => self.right.as_ref(),
        }
    }
}

/// The items of one folder on both sides, matched by name and in the order of names.
pub fn pair(
    left: Vec<(OsString, Found)>,
    right: Vec<(OsString, Found)>,
    clock: Clock,
) -> Vec<Item> {
    type One = (Vec<u8>, OsString, Found);
    let with_keys = |list: Vec<(OsString, Found)>| {
        let mut list: Vec<One> = list
            .into_iter()
            .map(|(name, found)| (location::name_identity(&name), name, found))
            .collect();
        list.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        list.into_iter().peekable()
    };
    let (mut left, mut right) = (with_keys(left), with_keys(right));
    let mut items = Vec::with_capacity(left.len().max(right.len()));
    let mut add = |a: Option<One>, b: Option<One>, alike: bool| {
        let (left, right) = (a.as_ref().map(|a| a.2), b.as_ref().map(|b| b.2));
        let state = match clock.state(left.as_ref(), right.as_ref()) {
            _ if alike => State::Unknown(Why::Alike),
            state => state,
        };
        let right_name = b
            .as_ref()
            .filter(|b| a.as_ref().is_some_and(|a| a.1 != b.1));
        let right_name = right_name.map(|b| b.1.clone().into_boxed_os_str());
        let Some((_, name, _)) = a.or(b) else { return };
        items.push(Item {
            parent: TOP,
            name: name.into_boxed_os_str(),
            right_name,
            left,
            right,
            state,
            inside: 0..0,
        });
    };
    loop {
        let key = match (left.peek(), right.peek()) {
            (Some(a), Some(b)) => a.0.clone().min(b.0.clone()),
            (Some(one), None) | (None, Some(one)) => one.0.clone(),
            (None, None) => break,
        };
        let take = |list: &mut std::iter::Peekable<std::vec::IntoIter<One>>| {
            let mut same = Vec::new();
            while let Some(one) = list.next_if(|one| one.0 == key) {
                same.push(one);
            }
            same
        };
        let (mut a, mut b) = (take(&mut left), take(&mut right));
        if a.len() <= 1 && b.len() <= 1 {
            add(a.pop(), b.pop(), false);
            continue;
        }
        // In a folder where case matters. Only what is written in the same way belongs together for certain.
        for one in a {
            match b.iter().position(|other| other.1 == one.1) {
                Some(at) => add(Some(one), Some(b.remove(at)), false),
                None => add(Some(one), None, true),
            }
        }
        b.into_iter().for_each(|one| add(None, Some(one), true));
    }
    items
        .sort_by(|a, b| natural::natural_cmp(&a.name.to_string_lossy(), &b.name.to_string_lossy()));
    items
}

/// The items of a comparison that is still going on. Those of one folder are next to each other, after the folder itself.
#[derive(Debug, Default)]
pub struct Tree {
    items: Vec<Item>,
    top: Range<u32>,
}

impl Tree {
    /// Returns the number of the first one; the others follow.
    pub fn add(&mut self, parent: u32, mut items: Vec<Item>) -> u32 {
        for item in &mut items {
            item.parent = parent;
        }
        let first = self.items.len() as u32;
        self.items.append(&mut items);
        let all = first..self.items.len() as u32;
        match self.items.get_mut(parent as usize) {
            Some(folder) => folder.inside = all,
            None => self.top = all,
        }
        first
    }
    pub fn set(&mut self, item: u32, state: State) {
        self.items[item as usize].state = state;
    }
    pub fn items(&self) -> &[Item] {
        &self.items
    }
    /// The names of an item and of the folders around it, outermost first.
    pub fn names(&self, item: u32, side: Side) -> impl Iterator<Item = &OsStr> {
        names(&self.items, item, side).into_iter()
    }
}

fn names(items: &[Item], item: u32, side: Side) -> Vec<&OsStr> {
    let around = |item: &&Item| items.get(item.parent as usize);
    let mut names: Vec<_> = std::iter::successors(items.get(item as usize), around)
        .map(|item| item.name_on(side))
        .collect();
    names.reverse();
    names
}

/// What the rows of a comparison are filtered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    OnlyLeft,
    OnlyRight,
    Different,
    Same,
    /// Nothing is done with these.
    NotCompared,
}

impl Group {
    pub const ALL: [Self; 5] = [
        Self::OnlyLeft,
        Self::OnlyRight,
        Self::Different,
        Self::Same,
        Self::NotCompared,
    ];

    fn of(state: State) -> Option<Self> {
        Some(match state {
            State::OnlyLeft => Self::OnlyLeft,
            State::OnlyRight => Self::OnlyRight,
            State::Different(_) | State::Clash => Self::Different,
            State::Same => Self::Same,
            State::Unknown(_) => Self::NotCompared,
            State::Both => return None,
        })
    }
}

/// What a folder that is only on one side contains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tally {
    contents: Contents,
    /// Something in it could not be compared.
    partial: bool,
    /// Something in it is only in the cloud.
    online: bool,
}

/// A number of rows, and what they stand for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Amount {
    pub rows: u64,
    pub files: u64,
    pub folders: u64,
    /// Of files that are different: the size of the larger one.
    pub bytes: u64,
}

impl Amount {
    fn add(&mut self, contents: &Contents) {
        self.rows += 1;
        self.files += contents.files;
        self.folders += contents.folders;
        self.bytes = self.bytes.saturating_add(contents.bytes);
    }
}

/// Everything about two folders.
#[derive(Debug)]
pub struct Comparison {
    pub left: PathBuf,
    pub right: PathBuf,
    items: Vec<Item>,
    /// By item, for folders that are only on one side.
    tallies: HashMap<u32, Tally>,
    /// Items to be shown, in the order of a tree. A folder that is only on one side stands for everything in it, except for
    /// what could not be compared.
    rows: Vec<u32>,
    amounts: [Amount; Group::ALL.len()],
}

impl Comparison {
    pub fn new(left: PathBuf, right: PathBuf, tree: Tree) -> Self {
        let Tree { items, top } = tree;
        let mut this = Self {
            left,
            right,
            items,
            tallies: HashMap::new(),
            rows: Vec::new(),
            amounts: Default::default(),
        };
        // What is in a folder comes after it, so in this order every folder is complete when its turn comes.
        for (n, item) in this.items.iter().enumerate().rev() {
            if item.state.is_one_sided() && item.is_folder() {
                this.tallies.entry(n as u32).or_default().contents.folders += 1;
            }
            let is_inside = this
                .item(item.parent)
                .is_some_and(|p| p.state.is_one_sided());
            if !is_inside {
                continue;
            }
            let own = match item.state {
                State::Unknown(_) => Tally {
                    partial: true,
                    ..Tally::default()
                },
                _ => this.tally(n as u32),
            };
            let all = this.tallies.entry(item.parent).or_default();
            all.partial |= own.partial;
            all.online |= own.online;
            all.contents.files += own.contents.files;
            all.contents.folders += own.contents.folders;
            all.contents.bytes = all.contents.bytes.saturating_add(own.contents.bytes);
            all.contents.newest = all.contents.newest.max(own.contents.newest);
        }
        let mut open: Vec<u32> = top.rev().collect();
        while let Some(n) = open.pop() {
            let item = &this.items[n as usize];
            open.extend(item.inside.clone().rev());
            let is_inside = this
                .item(item.parent)
                .is_some_and(|p| p.state.is_one_sided());
            let Some(group) = Group::of(item.state) else {
                continue;
            };
            if is_inside && group != Group::NotCompared {
                continue;
            }
            this.rows.push(n);
            let contents = this.tally(n).contents;
            this.amounts[group as usize].add(&contents);
        }
        this
    }

    fn item(&self, n: u32) -> Option<&Item> {
        self.items.get(n as usize)
    }

    pub fn get(&self, n: u32) -> &Item {
        &self.items[n as usize]
    }

    pub fn rows(&self) -> &[u32] {
        &self.rows
    }

    pub fn amount(&self, group: Group) -> Amount {
        self.amounts[group as usize]
    }

    pub fn group(&self, n: u32) -> Option<Group> {
        Group::of(self.get(n).state)
    }

    /// Whether anything can be done with a row.
    pub fn can_sync(&self, n: u32) -> bool {
        let state = self.get(n).state;
        state.is_one_sided() || matches!(state, State::Different(_))
    }

    /// What there is in a folder that is only on one side, or the file itself.
    pub fn contents(&self, n: u32) -> Contents {
        self.tally(n).contents
    }

    /// Whether something in a folder that is only on one side could not be compared.
    pub fn is_partial(&self, n: u32) -> bool {
        self.tally(n).partial
    }

    fn tally(&self, n: u32) -> Tally {
        if let Some(tally) = self.tallies.get(&n) {
            return *tally;
        }
        let item = self.get(n);
        let files = [item.left, item.right].into_iter().flatten();
        let files = files.filter(|f| f.kind == Kind::File);
        let online = files.clone().any(|f| f.online);
        let contents = files.fold(Contents::default(), |all, f| Contents {
            files: 1,
            folders: 0,
            bytes: all.bytes.max(f.size),
            newest: all.newest.max(f.modified),
        });
        Tally {
            contents,
            partial: false,
            online,
        }
    }

    fn root(&self, side: Side) -> &Path {
        match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        }
    }

    /// Below the folders that are compared.
    pub fn relative(&self, n: u32, side: Side) -> PathBuf {
        names(&self.items, n, side).iter().collect()
    }

    /// Where an item is, or would be.
    pub fn path(&self, n: u32, side: Side) -> PathBuf {
        self.root(side).join(self.relative(n, side))
    }

    fn folder_of(&self, n: u32, side: Side) -> PathBuf {
        match self.item(self.get(n).parent) {
            Some(_) => self.path(self.get(n).parent, side),
            None => self.root(side).to_owned(),
        }
    }

    fn seen(&self, n: u32, side: Side) -> Option<Seen> {
        let found = self.get(n).on(side)?;
        Some(Seen {
            path: self.path(n, side),
            size: found.size,
            modified: found.modified,
        })
    }

    /// What is to be done with the rows for which `is_wanted` says so.
    pub fn plan(&self, how: How, is_wanted: impl Fn(u32) -> bool) -> Plan {
        let from = how.to.other();
        let mut plan = Plan {
            sync: SyncPlan {
                source: self.root(from).to_owned(),
                target: self.root(how.to).to_owned(),
                ..SyncPlan::default()
            },
            ..Plan::default()
        };
        // By folder on the side where things come from.
        let mut places: HashMap<u32, usize> = HashMap::new();
        let mut surplus = Vec::new();
        let (mut old_bytes, mut surplus_bytes) = (0u64, 0u64);
        for &n in &self.rows {
            let state = self.get(n).state;
            if !self.can_sync(n) {
                plan.not_compared += u64::from(state != State::Same);
                continue;
            }
            if !is_wanted(n) {
                continue;
            }
            if state.is_only(from) {
                self.copy(n, how.to, &mut places, &mut plan);
                plan.copied.add(&self.contents(n));
            } else if state.is_only(how.to) {
                let tally = self.tally(n);
                if tally.online {
                    plan.online += u64::from(how.mirror);
                } else if tally.partial {
                    plan.kept += u64::from(how.mirror);
                } else {
                    surplus_bytes = surplus_bytes.saturating_add(tally.contents.bytes);
                    surplus.push(n);
                }
            } else if let State::Different(newer) = state {
                if self.get(n).on(how.to).is_some_and(|f| f.online) {
                    plan.online += 1;
                    continue;
                }
                let is_older = match from {
                    Side::Left => newer == Newer::Left,
                    Side::Right => newer == Newer::Right,
                };
                if !is_older {
                    plan.newer += 1;
                    if !how.newer {
                        continue;
                    }
                }
                if let (Some(source), Some(target)) = (self.seen(n, from), self.seen(n, how.to)) {
                    plan.replaced.add(&Contents {
                        files: 1,
                        bytes: source.size,
                        ..Contents::default()
                    });
                    old_bytes = old_bytes.saturating_add(target.size);
                    plan.sync.replace.push(Replace {
                        source,
                        target,
                        dest_dir: self.folder_of(n, how.to),
                    });
                }
            }
        }
        plan.sync.keep_old = how.bin > 0;
        // Undoing moves the new versions there before the old ones come back.
        let replaced_bytes = old_bytes.saturating_add(plan.replaced.bytes);
        plan.fits_bin = plan.sync.keep_old && replaced_bytes <= how.bin;
        plan.can_mirror = plan.fits_bin && replaced_bytes.saturating_add(surplus_bytes) <= how.bin;
        if how.mirror && plan.can_mirror {
            for n in surplus {
                plan.sync.recycle.push(Surplus {
                    path: self.path(n, how.to),
                    is_folder: self.get(n).is_folder(),
                    contents: self.contents(n),
                    missing: self.path(n, from),
                });
                plan.recycled.add(&self.contents(n));
                plan.recycled_rows.push(n);
            }
        }
        plan.sync.bytes = plan.copied.bytes.saturating_add(plan.replaced.bytes);
        plan
    }

    /// Something that is only on the other side. Whatever could not be compared is left out.
    fn copy(&self, n: u32, to: Side, places: &mut HashMap<u32, usize>, plan: &mut Plan) {
        let mut open = vec![n];
        while let Some(n) = open.pop() {
            let item = self.get(n);
            if !item.state.is_one_sided() {
                continue;
            }
            if self.is_partial(n) {
                plan.sync.folders.push(self.path(n, to));
                open.extend(item.inside.clone().rev());
                continue;
            }
            let copies = &mut plan.sync.copies;
            let place = *places.entry(item.parent).or_insert_with(|| {
                copies.push((self.folder_of(n, to), Vec::new()));
                copies.len() - 1
            });
            copies[place].1.push(self.path(n, to.other()));
        }
    }
}

/// How two folders are to be made more alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct How {
    /// The side that is changed. The other one never is.
    pub to: Side,
    /// Also replace files that are not certainly older than what comes in their place.
    pub newer: bool,
    /// Also move to the Recycle Bin what is only on that side.
    pub mirror: bool,
    /// How many bytes the Recycle Bin on that side takes without dropping anything. 0: there is none.
    pub bin: u64,
}

/// What is going to happen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub sync: SyncPlan,
    pub copied: Amount,
    pub replaced: Amount,
    pub recycled: Amount,
    pub recycled_rows: Vec<u32>,
    /// Files that are newer than what is to come in their place, or maybe so, whether that happens or not.
    pub newer: u64,
    /// Left alone because it is only in the cloud: it cannot be brought back from the Recycle Bin.
    pub online: u64,
    /// The Recycle Bin has room for the replaced files, also when all of this is undone.
    pub fits_bin: bool,
    /// And for everything that is superfluous as well.
    pub can_mirror: bool,
    /// Rows with which nothing can be done.
    pub not_compared: u64,
    /// Folders that stay although they are superfluous, because something in them could not be compared.
    pub kept: u64,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.copied.rows + self.replaced.rows + self.recycled.rows == 0
    }
}

#[cfg(test)]
mod tests;
