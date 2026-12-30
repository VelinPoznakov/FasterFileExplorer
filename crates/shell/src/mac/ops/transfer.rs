//! Copying and moving into a folder.
//!
//! First everything is looked at and the user is asked about all collisions at once, then the work is done. Something new
//! gets its name only when it is complete; until then it has a temporary one. Only names are changed to move an item within
//! its volume. To another one, it is copied, and the original deleted once the copy is certain to be on the disk.
use super::copying::Buffer;
use super::disk::{CHANGED, Dir, Facts, Kind, Result, Time, Trouble, Volume};
use super::names::{NameSet, copy_name, free_name, temporary};
use super::tree::{
    self, Node, ONLY_IN_CLOUD, OTHER_DRIVE, Scan, children, is_finder_settings, is_only_in_cloud,
};
use super::{Engine, Moment, Replaced, Selected, copying, disk};
use fx_core::entry::is_package_name;
use fx_core::format;
use fx_core::ops::{Conflict, ConflictSide, OpRecord, Resolution};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const SAME_FILE: &str = "The source and the destination are the same file.";
const SAME_FOLDER: &str = "The source and the destination are the same folder.";
const NOT_SAFE: &str = "The item was copied, but it could not be made sure that the copy would survive a power failure. So the original was kept.";
const NOT_ALL: &str = "Not everything could be copied, so the original was kept.";

/// What to do about a name that is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// Ask the user. Two folders become one.
    Ask,
    /// "name (2)"
    Number,
    /// "name copy"
    Copy,
    Fail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Copy,
    /// Only names change.
    Near,
    /// To another volume.
    Far,
}

#[derive(Clone, Debug, Default)]
enum Act {
    /// Decided when its turn comes.
    #[default]
    Open,
    New(OsString, Taken),
    /// The user has agreed to lose this item.
    Replace(Facts),
    /// A folder whose contents go into this one.
    Merge(Facts),
    /// The Finder's notes about a folder that has some already. Those stay, and nobody is asked.
    Settings,
    /// The user was asked, as the question of this number.
    Asked(usize, Facts),
    Skip,
}

#[derive(Debug, Default)]
struct Plan {
    /// Name at the destination, if it is free.
    wanted: Option<OsString>,
    act: Act,
    /// The original as it was when it was copied.
    read: Option<Facts>,
    /// What has come into being at the destination.
    made: Option<(OsString, Facts)>,
    /// Nothing is left at the source.
    gone: bool,
    /// How often its name was taken after all.
    tries: u32,
}

type Item = Node<Plan>;

impl Item {
    fn wanted(&self) -> &OsStr {
        self.plan.wanted.as_deref().unwrap_or(&self.name)
    }
    fn is_package(&self) -> bool {
        self.facts.is_dir() && is_package_name(self.name.as_bytes())
    }
}

/// One of the items that the user has selected.
struct Top {
    from: Selected,
    item: Item,
    /// Something was put into place.
    changed: bool,
    /// Something of it could not be copied.
    failed: bool,
    /// Some of the original is gone.
    removed: bool,
}

/// The folder in which something arrives, and its path for messages and questions.
#[derive(Clone, Copy)]
struct Place<'a> {
    dir: &'a Dir,
    path: &'a Path,
    /// Inside of a folder that has a temporary name itself, so that nothing in it needs one.
    hidden: bool,
}

pub struct Transfer<'a> {
    pub(super) engine: &'a Engine,
    pub(super) mode: Mode,
    taken: Taken,
    dest: Rc<Dir>,
    /// As the user knows it.
    dest_path: &'a Path,
    pub(super) to: Volume,
    device: i32,
    pub(super) done: u64,
    total: u64,
    pub(super) buffer: Buffer,
    changed: bool,
    failed: bool,
    removed: bool,
    /// The current item's volume of origin has lasting numbers.
    lasting: bool,
    /// Not everything copied is certain to be on the disk.
    unsafe_copy: bool,
    pub(super) last_file: Option<File>,
    /// Originals of which one name has been deleted, with their time of change when copied and since then.
    touched: HashMap<(i32, u64), (Time, Time)>,
    /// First item whose additional data did not get along.
    pub(super) incomplete: Option<PathBuf>,
}

/// Name for each item: `None` keeps the one it has.
pub fn run(
    engine: &Engine,
    items: Vec<(Selected, Option<OsString>)>,
    dest: (&super::Folder, &Path),
    taken: Taken,
    mode: Mode,
) {
    let opened = dest.0.open().and_then(|dir| Ok((dir.volume()?, dir)));
    let (to, dir) = match opened {
        Ok(opened) => opened,
        Err(e) => return engine.shared.error(dest.1, &e.text()),
    };
    let mut transfer = Transfer {
        engine,
        mode,
        taken,
        dest: Rc::new(dir),
        dest_path: dest.1,
        to,
        device: dest.0.facts.device,
        done: 0,
        total: 0,
        buffer: Buffer::default(),
        changed: false,
        failed: false,
        removed: false,
        lasting: true,
        unsafe_copy: false,
        last_file: None,
        touched: HashMap::new(),
        incomplete: None,
    };
    let mut tops = Vec::new();
    for (from, wanted) in items {
        match transfer.look(from, wanted) {
            Ok(Some(top)) => tops.push(top),
            Ok(None) => {}
            Err(_) => return,
        }
    }
    if !transfer.to.attributes {
        tops.sort_by_key(|t| tree::is_attribute_name(&t.item.name));
        tops.iter_mut()
            .for_each(|t| tree::attribute_files_last(&mut t.item));
    }
    if transfer.decide(&mut tops).is_err() || !transfer.has_room(&tops) {
        return;
    }
    if engine.moment(Moment::Planned, OsStr::new("")).is_err() {
        return;
    }
    if mode == Mode::Near {
        transfer.total = tops.len() as u64;
    } else {
        transfer.total = tops.iter().map(|t| size(&t.item)).sum();
    }
    let done = transfer.work(&mut tops);
    if mode == Mode::Far && done.is_ok() {
        transfer.remove_originals(&mut tops);
    }
    transfer.report(tops);
}

/// Bytes to be copied.
fn size(item: &Item) -> u64 {
    match item.plan.act {
        Act::Skip | Act::Settings => 0,
        _ if item.facts.kind == Kind::File => item.facts.size,
        _ => item.children.iter().map(size).sum(),
    }
}

fn largest(item: &Item) -> (u64, &OsStr) {
    if matches!(item.plan.act, Act::Skip) {
        return (0, OsStr::new(""));
    }
    let own = (item.facts.kind == Kind::File).then_some((item.facts.size, item.name.as_os_str()));
    let inside = item.children.iter().map(largest);
    own.into_iter()
        .chain(inside)
        .max_by_key(|(size, _)| *size)
        .unwrap_or((0, OsStr::new("")))
}

fn side(path: PathBuf, name: &OsStr, facts: &Facts) -> ConflictSide {
    ConflictSide {
        path: path.join(name),
        is_dir: facts.is_dir(),
        size: if facts.is_dir() { 0 } else { facts.size },
        modified: facts.modified.ticks(),
    }
}

/// Pipes, sockets and devices have no contents that could be copied, and some files have theirs elsewhere.
fn refuse_to_copy(dir: &Dir, name: &OsStr, facts: &Facts) -> Option<Trouble> {
    if facts.kind == Kind::Special {
        return Some("This is not a file with contents. It cannot be copied.".into());
    }
    is_only_in_cloud(dir, name).then(|| ONLY_IN_CLOUD.into())
}

/// Before anything is copied, instead of finding out afterwards that the original cannot be deleted.
fn refuse_to_move(dir: &Dir, name: &OsStr, facts: &Facts) -> Option<Trouble> {
    refuse_to_copy(dir, name, facts).or_else(|| facts.is_locked().then(|| disk::LOCKED.into()))
}

impl Transfer<'_> {
    // ---- What there is ----

    /// `None`: not to be worked on, for a reason that has been reported.
    fn look(&mut self, from: Selected, wanted: Option<OsString>) -> Result<Option<Top>> {
        let shared = &self.engine.shared;
        let mut item = Item::new(from.name.clone(), from.facts);
        item.plan.wanted = wanted;
        let before = shared.error_count();
        if self.mode != Mode::Near {
            let Some(dir) = self.engine.open(&from) else {
                return Ok(None);
            };
            let refuse = if self.mode == Mode::Far {
                refuse_to_move
            } else {
                refuse_to_copy
            };
            if let Some(refusal) = refuse(&dir, &from.name, &from.facts) {
                shared.error(&from.path, &refusal.text());
                return Ok(None);
            }
            let scan = Scan {
                engine: self.engine,
                device: from.facts.device,
                skip_attribute_files: dir.volume().is_ok_and(|v| !v.attributes),
                refuse,
                listed: None,
            };
            scan.tree(&dir, &mut item, &from.path)?;
        }
        let failed = shared.error_count() > before;
        // It would have to stay in the end, so it is not copied in the first place.
        if failed && self.mode == Mode::Far {
            shared.error(&from.path, "Not everything in this folder can be moved to another drive, so all of it was left where it is.");
            return Ok(None);
        }
        // Nothing of the folder itself could be read.
        if failed && !item.complete && item.children.is_empty() {
            return Ok(None);
        }
        Ok(Some(Top {
            from,
            item,
            changed: false,
            failed,
            removed: false,
        }))
    }

    /// Finds all collisions, and has the user decide about them.
    fn decide(&mut self, tops: &mut [Top]) -> Result<()> {
        let mut questions = Vec::new();
        for top in tops.iter_mut() {
            if !self.engine.shared.checkpoint() {
                return Err(Trouble::Cancelled);
            }
            let before = self.engine.shared.error_count();
            let Some(dir) = self.engine.open(&top.from) else {
                top.item.plan.act = Act::Skip;
                continue;
            };
            let place = Place {
                dir: &self.dest,
                path: self.dest_path,
                hidden: false,
            };
            let taken = self.taken;
            self.compare(
                &dir,
                &mut top.item,
                &top.from.path,
                place,
                taken,
                &mut questions,
            );
            top.failed |= self.engine.shared.error_count() > before;
        }
        let answers = self
            .engine
            .shared
            .ask(questions)
            .ok_or(Trouble::Cancelled)?;
        let mut coming = NameSet::default();
        tops.iter().for_each(|t| coming.insert(t.item.wanted()));
        for top in tops {
            self.settle(&mut top.item, &self.dest, &mut coming, &answers);
        }
        Ok(())
    }

    fn compare(
        &self,
        source: &Dir,
        item: &mut Item,
        path: &Path,
        to: Place,
        taken: Taken,
        questions: &mut Vec<Conflict>,
    ) {
        let shared = &self.engine.shared;
        let wanted = item.wanted().to_owned();
        let there = match to.dir.look(&wanted) {
            Ok(there) if taken == Taken::Ask => there,
            // Everything else is found out when the name is given.
            Ok(_) => None,
            Err(e) => {
                shared.error(path, &e.text());
                item.plan.act = Act::Skip;
                return;
            }
        };
        let Some(there) = there else {
            item.plan.act = Act::New(wanted, taken);
            return;
        };
        if is_same(item, &there) {
            let text = if there.is_dir() {
                SAME_FOLDER
            } else {
                SAME_FILE
            };
            shared.error(path, text);
            item.plan.act = Act::Skip;
            return;
        }
        // One file to the user, whose parts belong together.
        let package = item.is_package() || there.is_dir() && is_package_name(wanted.as_bytes());
        if item.facts.is_dir() && there.is_dir() && !package {
            // What this volume can do, and when it has written everything, has not been asked.
            if there.device != self.device {
                shared.error(path, OTHER_DRIVE);
                item.plan.act = Act::Skip;
                return;
            }
            match self.compare_inside(source, item, path, (to, &wanted, &there), questions) {
                Ok(()) => item.plan.act = Act::Merge(there),
                Err(e) => {
                    shared.error(path, &e.text());
                    item.plan.act = Act::Skip;
                }
            }
            return;
        }
        if is_finder_settings(source, &item.name) && is_finder_settings(to.dir, &wanted) {
            item.plan.act = Act::Settings;
            return;
        }
        item.plan.act = Act::Asked(questions.len(), there);
        questions.push(Conflict {
            source: side(path.to_owned(), OsStr::new(""), &item.facts),
            target: side(to.path.to_owned(), &wanted, &there),
        });
    }

    fn compare_inside(
        &self,
        source: &Dir,
        item: &mut Item,
        path: &Path,
        (to, wanted, there): (Place, &OsStr, &Facts),
        questions: &mut Vec<Conflict>,
    ) -> Result<()> {
        let from = source.known_child(&item.name, &item.facts)?;
        let into = to.dir.known_child(wanted, there)?;
        if self.mode == Mode::Near {
            for name in children(&from, from.volume().is_ok_and(|v| !v.attributes))? {
                if let Some(facts) = from.look(&name)? {
                    item.children.push(Item::new(name, facts));
                }
            }
            item.complete = true;
        }
        let place = Place {
            dir: &into,
            path: &to.path.join(wanted),
            hidden: false,
        };
        for child in &mut item.children {
            let at = path.join(&child.name);
            self.compare(&from, child, &at, place, Taken::Ask, questions);
        }
        Ok(())
    }

    /// Turns the answers into names. `coming`: the names that are used up in this folder already.
    fn settle(&self, item: &mut Item, into: &Dir, coming: &mut NameSet, answers: &[Resolution]) {
        match &item.plan.act {
            Act::Asked(number, there) => {
                let answer = answers.get(*number).copied().unwrap_or(Resolution::Skip);
                item.plan.act = resolved(item, answer, there, into, coming);
            }
            Act::Merge(there) => {
                // If that fails, it does so again when its turn comes, and is reported then.
                let Ok(into) = into.known_child(item.wanted(), there) else {
                    return;
                };
                let mut coming = NameSet::default();
                item.children.iter().for_each(|c| coming.insert(c.wanted()));
                for child in &mut item.children {
                    self.settle(child, &into, &mut coming, answers);
                }
            }
            _ => {}
        }
    }

    /// Reports it if the destination is too small. Copies within an APFS volume take no space.
    fn has_room(&self, tops: &[Top]) -> bool {
        const FAT_LIMIT: u64 = u32::MAX as u64;
        if self.mode == Mode::Near || tops.is_empty() {
            return true;
        }
        let shared = &self.engine.shared;
        if self.to.file_system == "msdos"
            && let Some((_, name)) = tops
                .iter()
                .map(|t| largest(&t.item))
                .find(|(size, _)| *size > FAT_LIMIT)
        {
            let text = "The file is too large for the file system of the destination (FAT32, at most 4 GB).";
            shared.error(Path::new(name), text);
            return false;
        }
        let needed: u64 = tops
            .iter()
            .filter(|t| !(self.can_clone() && t.from.facts.device == self.device))
            .map(|t| size(&t.item))
            .sum();
        if needed <= self.to.free {
            return true;
        }
        // macOS makes room by deleting what it can get again.
        let free = self.to.free.max(super::room_for_the_user(self.dest_path));
        if needed <= free {
            return true;
        }
        let (needed, free) = (format::size(needed), format::size(free));
        shared.error(self.dest_path, &format!("There is not enough space on the destination disk: {needed} needed, {free} free. Nothing was copied."));
        false
    }

    pub(super) fn can_clone(&self) -> bool {
        self.mode == Mode::Copy && !self.engine.knobs.no_clones && self.to.file_system == "apfs"
    }

    // ---- The work ----

    fn work(&mut self, tops: &mut [Top]) -> Result<()> {
        let dest = self.dest.clone();
        let mut result = Ok(());
        for top in tops {
            if result.is_err() || !self.engine.shared.step(&top.from.path) {
                return Err(Trouble::Cancelled);
            }
            (self.changed, self.failed) = (false, top.failed);
            let path = &top.from.path;
            let Some(dir) = self.engine.open(&top.from) else {
                continue;
            };
            self.lasting = dir.volume().is_ok_and(|v| v.lasting_ids);
            let place = Place {
                dir: &dest,
                path: self.dest_path,
                hidden: false,
            };
            result = if self.mode == Mode::Near {
                self.done += 1;
                self.show(&top.item.name);
                self.move_near(&dir, &mut top.item, path, place)
            } else {
                self.copy(&dir, &mut top.item, path, place)
            };
            (top.changed, top.failed) = (self.changed, self.failed);
            if let Err(e) = &result
                && e.is_full()
            {
                let text = "The destination disk is full. Not everything was copied.";
                self.engine.shared.error(path, text);
            }
        }
        result
    }

    pub(super) fn show(&self, name: &OsStr) {
        let in_bytes = self.mode != Mode::Near;
        self.engine
            .shared
            .show(Some(name), self.done, self.total, in_bytes);
    }

    fn report_failure(&mut self, path: &Path, trouble: &Trouble) {
        self.failed = true;
        self.engine.shared.error(path, &trouble.text());
    }

    /// One item with everything in it. Failures are reported; `Err` ends the operation: cancelled, or the disk is full.
    fn copy(&mut self, from: &Dir, item: &mut Item, path: &Path, to: Place) -> Result<()> {
        if matches!(item.plan.act, Act::Skip | Act::Settings) {
            return Ok(());
        }
        if !self.engine.shared.checkpoint() {
            return Err(Trouble::Cancelled);
        }
        self.show(&item.name);
        if matches!(item.plan.act, Act::Open) {
            item.plan.act = Act::New(item.wanted().to_owned(), Taken::Ask);
        }
        let result = match (item.facts.kind, &item.plan.act) {
            (Kind::Dir, Act::Merge(there)) => {
                let there = *there;
                self.copy_into(from, item, path, to, &there)
            }
            (Kind::Dir, _) => self.copy_folder(from, item, path, to),
            (Kind::File, _) => self.copy_file(from, item, path, to),
            (Kind::Link, _) => self.copy_link(from, item, path, to),
            (Kind::Special, _) => {
                Err("This is not a file with contents. It cannot be copied.".into())
            }
        };
        match result {
            Err(e) if e != Trouble::Cancelled && !e.is_full() => {
                self.report_failure(path, &item.facts.explain(e));
                Ok(())
            }
            result => result,
        }
    }

    /// Whether everything in a folder is to be made under its final name at once.
    fn first_name(item: &Item, to: Place) -> (OsString, bool) {
        match &item.plan.act {
            Act::New(name, _) if to.hidden => (name.clone(), true),
            _ => (temporary("copy"), false),
        }
    }

    fn copy_file(&mut self, from: &Dir, item: &mut Item, path: &Path, to: Place) -> Result<()> {
        let source = from.read(&item.name)?;
        loop {
            let (name, direct) = Self::first_name(item, to);
            let (copy, read) = match self.fill(&source, to.dir, &name) {
                Err(Trouble::Exists) if direct => {
                    self.on_taken(item, path, to)?;
                    if matches!(item.plan.act, Act::Skip) {
                        return Ok(());
                    }
                    continue;
                }
                filled => filled?,
            };
            let written = disk::facts(&copy)?;
            let name = if direct {
                name
            } else {
                match self.give_name((to.dir, &name), &written, item, path, to) {
                    Ok(Some(name)) => name,
                    other => {
                        copying::discard(to.dir, &name, &copy);
                        return other.map(drop);
                    }
                }
            };
            // Last, because it can forbid whatever was done above.
            let _ = disk::copy_acl(&source, &copy);
            item.plan.made = Some((name, disk::facts(&copy)?));
            item.plan.read = Some(read);
            if self.mode == Mode::Far {
                self.last_file = Some(copy);
            }
            return self.engine.moment(Moment::Copied, &item.name);
        }
    }

    fn copy_link(&mut self, from: &Dir, item: &mut Item, path: &Path, to: Place) -> Result<()> {
        let read = from.stat(&item.name)?;
        if read.kind != Kind::Link {
            return Err(CHANGED.into());
        }
        let target = from.read_link(&item.name)?;
        loop {
            let (name, direct) = Self::first_name(item, to);
            match to.dir.make_link(&name, &target) {
                Err(Trouble::Exists) if direct => {
                    self.on_taken(item, path, to)?;
                    if matches!(item.plan.act, Act::Skip) {
                        return Ok(());
                    }
                    continue;
                }
                made => made?,
            }
            let copy = to.dir.item(&name)?;
            let kept = from
                .item(&item.name)
                .and_then(|source| self.copy_attributes(&source, &copy, &read, path));
            if let Err(e) = kept {
                copying::discard(to.dir, &name, &copy);
                return Err(e);
            }
            let name = if direct {
                name
            } else {
                match self.give_name((to.dir, &name), &disk::facts(&copy)?, item, path, to) {
                    Ok(Some(name)) => name,
                    other => {
                        copying::discard(to.dir, &name, &copy);
                        return other.map(drop);
                    }
                }
            };
            item.plan.made = Some((name, disk::facts(&copy)?));
            item.plan.read = Some(read);
            return Ok(());
        }
    }

    /// A folder that is new at the destination. It has a temporary name until everything is in it.
    fn copy_folder(&mut self, from: &Dir, item: &mut Item, path: &Path, to: Place) -> Result<()> {
        let source = from.known_child(&item.name, &item.facts)?;
        let (name, direct) = loop {
            let (name, direct) = Self::first_name(item, to);
            match to.dir.make_folder(&name, 0o700) {
                Err(Trouble::Exists) if direct => {
                    self.on_taken(item, path, to)?;
                    if matches!(item.plan.act, Act::Skip) {
                        return Ok(());
                    }
                }
                made => {
                    made?;
                    break (name, direct);
                }
            }
        };
        let copy = to.dir.child(&name)?;
        item.plan.made = Some((name.clone(), copy.facts()?));
        let result = self.fill_folder(&source, item, path, &copy, to);
        let new_name = match result {
            Ok(()) if direct => Some(name.clone()),
            Ok(()) => match self.give_name((to.dir, &name), &copy.facts()?, item, path, to) {
                Ok(name) => name,
                Err(e) => {
                    self.take_back(to, item);
                    return Err(e);
                }
            },
            Err(e) => {
                self.take_back(to, item);
                return Err(e);
            }
        };
        let Some(new_name) = new_name else {
            self.take_back(to, item);
            return Ok(());
        };
        if self.mode == Mode::Far {
            // A copy belongs to its new place; what is moved keeps its rules.
            let _ = disk::copy_acl(source.raw(), copy.raw());
        }
        item.plan.made = Some((new_name, copy.facts()?));
        item.plan.read = Some(item.facts);
        Ok(())
    }

    /// `Err`: cancelled, or the disk is full.
    fn fill_folder(
        &mut self,
        source: &Dir,
        item: &mut Item,
        path: &Path,
        copy: &Dir,
        to: Place,
    ) -> Result<()> {
        let place = Place {
            dir: copy,
            path: &to.path.join(item.wanted()),
            hidden: true,
        };
        for child in &mut item.children {
            self.copy(source, child, &path.join(&child.name), place)?;
        }
        // Afterwards: writing changes the time, and the rights may forbid it.
        match self.copy_attributes(source.raw(), copy.raw(), &item.facts, path) {
            Err(e) if e.is_full() => return Err(e),
            Err(e) => self.report_failure(path, &e),
            Ok(()) => {}
        }
        self.sync_folder(copy);
        Ok(())
    }

    /// What was made of an unfinished folder goes again; what others have put into it does not.
    fn take_back(&mut self, to: Place, item: &mut Item) {
        if !remove_copy(to.dir, item)
            && let Some((name, _)) = &item.plan.made
        {
            let (path, shown) = (to.path.join(name), name.to_string_lossy());
            let error = Trouble::Os(libc::ENOTEMPTY).text();
            self.engine.shared.error(
                &path,
                &format!(
                    "The item had to keep the temporary name \u{201c}{shown}\u{201d}: {error}"
                ),
            );
            self.engine.shared.unrecorded();
        }
        item.plan.made = None;
    }

    /// The contents of a folder, into one that is there already.
    fn copy_into(
        &mut self,
        from: &Dir,
        item: &mut Item,
        path: &Path,
        to: Place,
        there: &Facts,
    ) -> Result<()> {
        let source = from.known_child(&item.name, &item.facts)?;
        let name = item.wanted().to_owned();
        let into = to.dir.known_child(&name, there)?;
        // At once: the user may stop in the middle, and what has arrived until then has to be reported.
        item.plan.made = Some((name.clone(), *there));
        let place = Place {
            dir: &into,
            path: &to.path.join(&name),
            hidden: false,
        };
        for child in &mut item.children {
            self.copy(&source, child, &path.join(&child.name), place)?;
        }
        self.sync_folder(&into);
        item.plan.read = Some(item.facts);
        Ok(())
    }

    fn sync_folder(&mut self, dir: &Dir) {
        if self.mode == Mode::Far && dir.sync(false).is_err() {
            self.unsafe_copy = true;
        }
    }

    /// Moves something finished, or an original from the same volume, to its place. `None`: the user has decided against it.
    fn give_name(
        &mut self,
        (dir, name): (&Dir, &OsStr),
        facts: &Facts,
        item: &mut Item,
        path: &Path,
        to: Place,
    ) -> Result<Option<OsString>> {
        loop {
            self.engine.moment(Moment::Placing, &item.name)?;
            let placed = match &item.plan.act {
                Act::New(new, _) => {
                    match self
                        .engine
                        .place((dir, name), (to.dir, new), facts.is_dir())
                    {
                        Err(Trouble::Exists) => None,
                        placed => placed.map(|()| Some(new.clone()))?,
                    }
                }
                Act::Replace(there) => {
                    let new = item.wanted();
                    match self.engine.replace((dir, name), (to.dir, new), there)? {
                        Replaced::Done => Some(new.to_owned()),
                        Replaced::Changed => None,
                    }
                }
                _ => return Ok(None),
            };
            if placed.is_some() {
                self.changed = true;
                return Ok(placed);
            }
            self.on_taken(item, path, to)?;
        }
    }

    /// The destination is not as it was when the user was asked. Decides, or asks, once more.
    fn on_taken(&mut self, item: &mut Item, path: &Path, to: Place) -> Result<()> {
        /// Some servers refuse a name as taken and find nothing there.
        const MAX_TRIES: u32 = 100;
        if !self.engine.shared.checkpoint() {
            return Err(Trouble::Cancelled);
        }
        item.plan.tries += 1;
        if item.plan.tries > MAX_TRIES {
            return Err(Trouble::Exists);
        }
        let (name, taken) = match &item.plan.act {
            Act::New(name, taken) => (name.clone(), *taken),
            _ => (item.wanted().to_owned(), Taken::Ask),
        };
        let is_dir = item.facts.is_dir();
        let is_taken = |n: &OsStr| to.dir.is_taken(n);
        let new = match taken {
            Taken::Fail => return Err(Trouble::Exists),
            Taken::Number => free_name(item.wanted(), is_dir, &is_taken),
            Taken::Copy => copy_name(item.wanted(), is_dir, &is_taken),
            Taken::Ask => {
                let Some(there) = to.dir.look(&name)? else {
                    item.plan.act = Act::New(name, taken);
                    return Ok(());
                };
                if is_same(item, &there) {
                    return Err(SAME_FILE.into());
                }
                let conflict = Conflict {
                    source: side(path.to_owned(), OsStr::new(""), &item.facts),
                    target: side(to.path.to_owned(), &name, &there),
                };
                let answers = self.engine.shared.ask(vec![conflict]);
                let answer = answers.ok_or(Trouble::Cancelled)?;
                let answer = answer.first().copied().unwrap_or(Resolution::Skip);
                item.plan.act = resolved(item, answer, &there, to.dir, &mut NameSet::default());
                return Ok(());
            }
        };
        // Nothing free was found.
        if new == name {
            return Err(Trouble::Exists);
        }
        item.plan.act = Act::New(new, taken);
        Ok(())
    }

    /// An item from the same volume.
    fn move_near(&mut self, from: &Dir, item: &mut Item, path: &Path, to: Place) -> Result<()> {
        if !self.engine.shared.checkpoint() {
            return Err(Trouble::Cancelled);
        }
        let result = match item.plan.act.clone() {
            Act::Skip => Ok(()),
            Act::Merge(there) => self.move_into(from, item, path, to, &there),
            Act::Settings => self
                .engine
                .remove_exactly(from, &item.name, &item.facts, self.lasting)
                .map(|_| item.plan.gone = true),
            _ => {
                let (name, facts) = (item.name.clone(), item.facts);
                self.give_name((from, &name), &facts, item, path, to)
                    .map(|placed| {
                        if let Some(name) = placed {
                            item.plan.made = Some((name, facts));
                            item.plan.gone = true;
                        }
                    })
            }
        };
        match result {
            Err(Trouble::Cancelled) => Err(Trouble::Cancelled),
            Err(e) => {
                self.report_failure(path, &item.facts.explain(e));
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    fn move_into(
        &mut self,
        from: &Dir,
        item: &mut Item,
        path: &Path,
        to: Place,
        there: &Facts,
    ) -> Result<()> {
        let source = from.known_child(&item.name, &item.facts)?;
        let name = item.wanted().to_owned();
        let into = to.dir.known_child(&name, there)?;
        item.plan.made = Some((name.clone(), *there));
        let place = Place {
            dir: &into,
            path: &to.path.join(&name),
            hidden: false,
        };
        for child in &mut item.children {
            self.move_near(&source, child, &path.join(&child.name), place)?;
        }
        if item.children.iter().all(|c| c.plan.gone) {
            leave(from, item, &source, Some(&into))?;
            item.plan.gone = true;
            self.changed = true;
        }
        Ok(())
    }

    // ---- The end of a move to another volume ----

    /// Deletes the originals whose copies are complete and on the disk for certain.
    fn remove_originals(&mut self, tops: &mut [Top]) {
        let dest = self.dest.clone();
        let last = self.last_file.take();
        let certain = self
            .engine
            .moment(Moment::Syncing, OsStr::new(""))
            .and_then(|()| self.dest.sync(true))
            // Not every disk understands this request for folders.
            .and_then(|()| last.map_or(Ok(()), |file| disk::sync_file(&file, true)));
        let certain = certain.is_ok() && !self.unsafe_copy;
        for top in tops {
            let shared = &self.engine.shared;
            if top.item.plan.made.is_none() {
                continue;
            }
            if top.failed || !certain {
                shared.error(&top.from.path, if certain { NOT_ALL } else { NOT_SAFE });
                continue;
            }
            // Each item is either still there or completely moved.
            if !shared.step(&top.from.path) {
                return;
            }
            let Some(dir) = self.engine.open(&top.from) else {
                continue;
            };
            self.lasting = dir.volume().is_ok_and(|v| v.lasting_ids);
            self.removed = false;
            self.remove_original(&dir, &mut top.item, &top.from.path, &dest);
            top.removed = self.removed;
        }
    }

    fn remove_original(&mut self, from: &Dir, item: &mut Item, path: &Path, to: &Dir) {
        let result = self.try_to_remove(from, item, path, to);
        match result {
            Ok(gone) => {
                item.plan.gone = gone;
                self.removed |= gone;
            }
            Err(e) => {
                let e = item.facts.explain(e).text();
                self.engine.shared.error(
                    path,
                    &format!("The item was copied, but the original could not be deleted: {e}"),
                );
            }
        }
    }

    /// False: something of it was meant to stay, or has been reported.
    fn try_to_remove(
        &mut self,
        from: &Dir,
        item: &mut Item,
        path: &Path,
        to: &Dir,
    ) -> Result<bool> {
        self.engine.moment(Moment::Removing, &item.name)?;
        if matches!(item.plan.act, Act::Settings) {
            let (name, facts) = (&item.name, &item.facts);
            return self
                .engine
                .remove_exactly(from, name, facts, self.lasting)
                .map(|_| true);
        }
        let (Some(read), Some((name, made))) = (item.plan.read, item.plan.made.clone()) else {
            return Ok(false);
        };
        if !item.facts.is_dir() {
            let there = to.look(&name)?;
            if !there.is_some_and(|t| t.has_same_content(&made, self.to.lasting_ids)) {
                return Err("The copy has disappeared. The original was kept.".into());
            }
            let mut seen = read;
            if let Some((before, now)) = self.touched.get(&read.id())
                && *before == read.touched
            {
                seen.touched = *now;
            }
            let left = self
                .engine
                .remove_exactly(from, &item.name, &seen, self.lasting)?;
            if let Some(left) = left {
                self.touched.insert(read.id(), (read.touched, left.touched));
            }
            return Ok(true);
        }
        let source = from.known_child(&item.name, &item.facts)?;
        let copy = to.known_child(&name, &made)?;
        for child in &mut item.children {
            self.remove_original(&source, child, &path.join(&child.name), &copy);
        }
        if !item.complete || !item.children.iter().all(|c| c.plan.gone) {
            return Ok(false);
        }
        let merged = matches!(item.plan.act, Act::Merge(_)).then_some(&copy);
        leave(from, item, &source, merged)?;
        Ok(true)
    }

    // ---- What happened ----

    fn report(self, tops: Vec<Top>) {
        let shared = &self.engine.shared;
        for top in tops {
            let Some((name, _)) = &top.item.plan.made else {
                continue;
            };
            let merged = matches!(top.item.plan.act, Act::Merge(_));
            if merged && !top.changed && !top.removed {
                continue;
            }
            let replaced = merged || matches!(top.item.plan.act, Act::Replace(_));
            let gone = top.item.plan.gone;
            let (from, to) = (top.from.path, self.dest_path.join(name));
            shared.record(if gone || top.removed || self.mode == Mode::Near {
                OpRecord::Moved {
                    from,
                    to,
                    // What was only moved in part cannot be moved back.
                    replaced: replaced || !gone,
                }
            } else {
                OpRecord::Copied { from, to, replaced }
            });
        }
        if let Some(path) = &self.incomplete {
            let text = "The destination cannot store all of the additional data, such as tags. The contents are complete.";
            shared.error(path, text);
        }
    }
}

/// Whether an item and what has its name at the destination are one and the same.
fn is_same(item: &Item, there: &Facts) -> bool {
    // Empty files of FAT volumes all have the same number.
    item.facts.id() == there.id() && (there.is_dir() || there.links > 1 || there.size > 0)
}

fn resolved(
    item: &Item,
    answer: Resolution,
    there: &Facts,
    into: &Dir,
    coming: &mut NameSet,
) -> Act {
    match answer {
        Resolution::Replace if !item.facts.is_dir() && !there.is_dir() => Act::Replace(*there),
        Resolution::KeepBoth => {
            let taken = |n: &OsStr| coming.contains(n) || into.is_taken(n);
            let name = free_name(item.wanted(), item.facts.is_dir(), &taken);
            coming.insert(&name);
            Act::New(name, Taken::Number)
        }
        _ => Act::Skip,
    }
}

/// Deletes a folder whose contents have all been moved. `into`: the folder that was there before and has got them.
fn leave(from: &Dir, item: &Item, source: &Dir, into: Option<&Dir>) -> Result<()> {
    if let Some(into) = into
        && let Err(e) = copying::hand_over(source.raw(), into.raw())
    {
        let e = e.text();
        return Err(Trouble::Text(format!(
            "The folder's additional data could not be moved, so the folder was kept: {e}"
        )));
    }
    if from.stat(&item.name)?.id() != item.facts.id() {
        return Err(CHANGED.into());
    }
    // Fails if something new has been put into it.
    from.unlink(&item.name, true)
}

/// Whether nothing is left of an unfinished copy.
fn remove_copy(dir: &Dir, item: &Item) -> bool {
    let Some((name, made)) = &item.plan.made else {
        return true;
    };
    if !item.facts.is_dir() {
        return match dir.look(name) {
            Ok(Some(there)) if there.id() == made.id() => {
                if let Ok(file) = dir.item(name) {
                    disk::clear_acl(&file);
                }
                dir.unlink(name, false).is_ok()
            }
            Ok(None) => true,
            _ => false,
        };
    }
    let Ok(copy) = dir.known_child(name, made) else {
        return false;
    };
    // They may forbid to change the folder.
    disk::clear_acl(copy.raw());
    let _ = disk::set_mode(copy.raw(), 0o700);
    let mut empty = true;
    for child in &item.children {
        empty &= remove_copy(&copy, child);
    }
    empty && dir.unlink(name, true).is_ok()
}
