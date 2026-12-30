//! Moves within a volume: only names change, so nothing is copied and nothing can be lost halfway.
use super::copying::{Item, Taken};
use super::crew::Crew;
use super::disk::{self, Trouble};
use super::held::{self, Facts, Id, Pinned};
use super::names::{NameSet, free_name, taken_in};
use super::sink::Shared;
use super::{Engine, How, Leftover, NOT_FOUND, Shown, real};

use fx_core::ops::{Conflict, ConflictSide, OpRecord, Resolution};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A folder things are moved out of, and the one they go into. Both paths are free of links.
struct Place {
    from: PathBuf,
    from_id: Id,
    to: PathBuf,
    to_id: Id,
    /// Path of `from` as the user knows it.
    shown: PathBuf,
    /// `to` grants other rights than `from`.
    other_rights: bool,
    /// What there is in `to`, if there are many items to go there.
    names: Option<Arc<NameSet>>,
    /// The selected item, if `from` is that or a folder inside it, whose contents go into an existing folder.
    merged: Option<usize>,
}

/// One change of place.
struct Step {
    place: usize,
    /// Name at the old place, and the item found there.
    old_name: OsString,
    facts: Facts,
    name: OsString,
    root: usize,
    /// The file in the way as it was shown to the user, who has agreed to replace it. Before `gather`: the last time.
    shown: Option<Facts>,
    replace: bool,
    /// How often its name was taken by something that then could not be found.
    tries: u8,
}

struct Root {
    source: PathBuf,
    name: OsString,
    /// Its contents go into an existing folder.
    merged: bool,
    replaced: AtomicBool,
    /// Something has been moved.
    touched: AtomicBool,
}

pub struct Moving<'a> {
    shared: &'a Shared,
    dest_dir: &'a Path,
    dest: Shown,
    roots: Vec<Root>,
    /// Merged ones: each after the one it is in.
    places: Vec<Place>,
    steps: Vec<Step>,
    collisions: Vec<(usize, Conflict)>,
}

impl<'a> Moving<'a> {
    /// `items` must have different names (except with `NewName`), exist, and not contain the destination.
    pub fn run(engine: &'a Engine, items: Vec<Item>, dest_dir: &'a Path, taken: Taken) {
        let shared = &*engine.shared;
        // Without links in it, a path cannot be made to lead elsewhere while the folders on it are held.
        let dest = real(dest_dir);
        let dest_id = match held::facts(&dest, true) {
            Ok(facts) => facts.id,
            Err(e) => return shared.error(dest_dir, &e.text()),
        };
        let mut this = Self {
            shared,
            dest_dir,
            dest: Shown {
                real: dest.clone(),
                given: dest_dir.to_owned(),
            },
            roots: Vec::new(),
            places: Vec::new(),
            steps: Vec::new(),
            collisions: Vec::new(),
        };
        let mut names = NameSet::default();
        // Once for all the folders the items come from.
        let there = held::Listing::names(&dest, items.len()).map(Arc::new);
        let mut parents: HashMap<PathBuf, usize> = HashMap::new();
        for Item {
            source,
            mut name,
            seen,
        } in items
        {
            let (Some(given), Some(leaf)) = (source.parent(), source.file_name()) else {
                continue;
            };
            let place = match parents.get(given) {
                Some(&place) => place,
                None => {
                    let from = real(given);
                    let from_id = match held::facts(&from, true) {
                        Ok(facts) => facts.id,
                        Err(e) => {
                            shared.error(&source, &e.text());
                            continue;
                        }
                    };
                    let place = this.add_place(
                        (from, from_id),
                        (dest.clone(), dest_id),
                        given.to_owned(),
                        None,
                        there.clone(),
                    );
                    parents.insert(given.to_owned(), place);
                    place
                }
            };
            let look = || held::facts(&this.places[place].from.join(leaf), false);
            let Ok(facts) = seen.map_or_else(look, Ok) else {
                shared.error(&source, NOT_FOUND);
                continue;
            };
            if taken == Taken::NewName {
                let on_disk = taken_in(&dest);
                let listed = this.places[place].names.as_ref();
                name = free_name(&name, facts.is_dir(), &|n| {
                    names.contains(n)
                        || ((facts.is_dir() || listed.is_none_or(|l| l.contains(n))) && on_disk(n))
                });
                names.insert(&name);
            }
            let root = this.roots.len();
            this.roots.push(Root {
                source: source.clone(),
                name: name.clone(),
                merged: false,
                replaced: AtomicBool::new(false),
                touched: AtomicBool::new(false),
            });
            let leaf = leaf.to_owned();
            this.gather(Step {
                place,
                old_name: leaf,
                facts,
                name,
                root,
                shown: None,
                replace: false,
                tries: 0,
            });
        }
        let denied = this.work();
        engine.by_shell(How::Move, denied, dest_dir, taken == Taken::NewName);
    }

    fn add_place(
        &mut self,
        (from, from_id): (PathBuf, Id),
        (to, to_id): (PathBuf, Id),
        shown: PathBuf,
        merged: Option<usize>,
        names: Option<Arc<NameSet>>,
    ) -> usize {
        let other_rights = match (disk::passed_on(&from), disk::passed_on(&to)) {
            (Some(old), Some(new)) => old != new,
            _ => true,
        };
        self.places.push(Place {
            from,
            from_id,
            to,
            to_id,
            shown,
            other_rights,
            names,
            merged,
        });
        self.places.len() - 1
    }

    /// Adds the steps for one item: usually a single one, but a folder meeting a folder is taken apart.
    fn gather(&mut self, step: Step) {
        let mut open = vec![step];
        while let Some(mut step) = open.pop() {
            if self.shared.control().is_cancelled() {
                return;
            }
            let place = &self.places[step.place];
            let (from, to) = (place.from.join(&step.old_name), place.to.join(&step.name));
            let known = place.shown.join(&step.old_name);
            let before = step.shown.take();
            step.replace = false;
            // The second time the listing has proved wrong already.
            if step.tries == 0
                && place
                    .names
                    .as_ref()
                    .is_some_and(|n| !n.contains(&step.name))
            {
                self.steps.push(step);
                continue;
            }
            let there = match held::occupant(&to) {
                Ok(Some(mut there)) => {
                    held::asked_again(&mut there, before.as_ref());
                    there
                }
                Ok(None) if step.tries == 0 || held::try_again(&mut step.tries) => {
                    self.steps.push(step);
                    continue;
                }
                Ok(None) => {
                    self.shared.error(&known, super::EXISTS);
                    continue;
                }
                Err(e) => {
                    self.shared.error(&known, &e.text());
                    continue;
                }
            };
            step.tries = 0;
            let into = held::facts(&to, true).ok().filter(Facts::is_dir);
            let is_real_folder = step.facts.is_dir() && !step.facts.is_link;
            let Some(into) = into.filter(|_| is_real_folder) else {
                // The user decides by size and time, so these have to be right.
                if let Ok(now) = held::facts(&from, false)
                    && now.id == step.facts.id
                {
                    step.facts = now;
                }
                let source = ConflictSide {
                    path: known,
                    is_dir: step.facts.is_dir(),
                    size: step.facts.size,
                    modified: step.facts.modified,
                };
                let target = ConflictSide {
                    path: self.dest.path(&to),
                    is_dir: there.is_dir(),
                    size: there.size,
                    modified: there.modified,
                };
                step.shown = Some(there);
                self.collisions
                    .push((self.steps.len(), Conflict { source, target }));
                self.steps.push(step);
                continue;
            };
            if into.id.is_same(&step.facts.id) {
                self.shared.error(
                    &known,
                    "The source and the destination are the same folder.",
                );
                continue;
            }
            let read = held::pin(&from, Some(&step.facts.id), false)
                .and_then(|pinned| pinned.entries(&from));
            match read {
                Ok(children) => {
                    if place.merged.is_none() {
                        self.roots[step.root].merged = true;
                    }
                    let merged = Some(step.root);
                    let to = real(&to);
                    let names = held::Listing::names(&to, children.len()).map(Arc::new);
                    let place =
                        self.add_place((from, step.facts.id), (to, into.id), known, merged, names);
                    for child in children {
                        open.push(Step {
                            place,
                            old_name: child.name.clone(),
                            facts: child.facts,
                            name: child.name,
                            root: step.root,
                            shown: None,
                            replace: false,
                            tries: 0,
                        });
                    }
                }
                Err(e) => self.shared.error(&known, &e.text()),
            }
        }
    }

    /// Has the user decide about collisions; skipped steps are taken out of `waiting`. False = cancelled.
    fn settle(&mut self, waiting: &mut Vec<usize>) -> bool {
        let (steps, conflicts): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.collisions).into_iter().unzip();
        if conflicts.is_empty() {
            return true;
        }
        let Some(answers) = self.shared.ask(conflicts) else {
            return false;
        };
        // By folder rather than by place, because items from different places go into the same one.
        let mut coming: HashMap<PathBuf, NameSet> = HashMap::new();
        for step in &self.steps {
            coming
                .entry(self.places[step.place].to.clone())
                .or_default()
                .insert(&step.name);
        }
        for (i, answer) in steps.into_iter().zip(answers) {
            let step = &mut self.steps[i];
            match answer {
                Resolution::Replace if !step.facts.is_dir() => step.replace = true,
                Resolution::KeepBoth => {
                    let folder = &self.places[step.place].to;
                    let coming = coming.entry(folder.clone()).or_default();
                    let on_disk = taken_in(folder);
                    let taken = |n: &OsStr| coming.contains(n) || on_disk(n);
                    step.name = free_name(&step.name, step.facts.is_dir(), &taken);
                    coming.insert(&step.name);
                    if self.places[step.place].merged.is_none() {
                        self.roots[step.root].name.clone_from(&step.name);
                    }
                }
                _ => waiting.retain(|w| *w != i),
            }
        }
        true
    }

    /// Returns what needs more rights than we have, and folders in use.
    fn work(mut self) -> Vec<Leftover> {
        let shared = self.shared;
        let mut waiting: Vec<usize> = (0..self.steps.len()).collect();
        let mut denied = Vec::new();
        let go = shared.checkpoint() && self.settle(&mut waiting);
        let crew = Crew::new(shared, waiting.len() as u64, false);
        let mut unfinished = !go;
        while go && !waiting.is_empty() {
            let failed = Mutex::new(Vec::new());
            let done = Mutex::new(0);
            // The two folders being worked in, held as long as steps for them follow.
            let held = Mutex::new(None);
            // One after the other: several threads renaming within the same folders only get in each other's way (measured
            // with 1000 files: 0.8 ms each with one thread, 6 ms with four).
            crew.each(1, waiting.len(), |n| {
                let i = waiting[n];
                let step = &self.steps[i];
                crew.starting(&step.name);
                match self
                    .hold(step.place, &mut held.lock())
                    .and_then(|()| self.take(step))
                {
                    Ok(()) => {
                        let root = &self.roots[step.root];
                        root.touched.store(true, Ordering::Relaxed);
                        root.replaced.fetch_or(step.replace, Ordering::Relaxed);
                        crew.add(1);
                    }
                    Err(trouble) => failed.lock().push((i, trouble)),
                }
                *done.lock() += 1;
            });
            unfinished = done.into_inner() < waiting.len();
            let mut failed = failed.into_inner();
            failed.sort_unstable_by_key(|f| f.0);
            waiting.clear();
            for (i, trouble) in failed {
                match trouble {
                    Trouble::Reported => {}
                    // Taken or changed in the meantime. Looked at anew: two folders may have to be merged now.
                    Trouble::Exists if !unfinished => {
                        let step = &self.steps[i];
                        let place = &self.places[step.place];
                        match held::facts(&place.from.join(&step.old_name), false) {
                            Ok(facts) => {
                                let first = self.steps.len();
                                let (old_name, name) = (step.old_name.clone(), step.name.clone());
                                let (place, root, tries) =
                                    (step.place, step.root, step.tries.max(1));
                                let shown = step.shown;
                                self.gather(Step {
                                    place,
                                    old_name,
                                    facts,
                                    name,
                                    root,
                                    shown,
                                    replace: false,
                                    tries,
                                });
                                // Then it has not been looked at.
                                unfinished |= shared.control().is_cancelled();
                                waiting.extend(first..self.steps.len());
                            }
                            Err(e) => shared.error(&self.known(&self.steps[i]), &e.text()),
                        }
                    }
                    Trouble::Exists => {}
                    Trouble::Denied => denied.push(i),
                    other => shared.error(&self.known(&self.steps[i]), &other.text()),
                }
            }
            if unfinished {
                break;
            }
            if !self.settle(&mut waiting) {
                unfinished = true;
            }
            if unfinished {
                break;
            }
        }
        if unfinished {
            shared.set_cancelled();
        } else {
            self.remove_merged();
        }
        self.record();
        super::notify_folder(self.dest_dir);
        for place in self.places.iter().filter(|p| p.merged.is_none()) {
            super::notify_folder(&place.shown);
        }
        if shared.cancelled() {
            Vec::new()
        } else {
            self.leftovers(&denied)
        }
    }

    fn known(&self, step: &Step) -> PathBuf {
        self.places[step.place].shown.join(&step.old_name)
    }

    fn hold(
        &self,
        place: usize,
        held: &mut Option<(usize, Option<(Pinned, Pinned)>)>,
    ) -> Result<(), Trouble> {
        if let Some((current, pinned)) = held
            && *current == place
        {
            return if pinned.is_some() {
                Ok(())
            } else {
                Err(Trouble::Reported)
            };
        }
        // Released first: a folder may be on its way out of one of these.
        *held = Some((place, None));
        let folders = &self.places[place];
        let both = (|| {
            Ok((
                held::pin_target(&folders.from, &folders.from_id)?,
                held::pin_target(&folders.to, &folders.to_id)?,
            ))
        })();
        match both {
            Ok(both) => {
                *held = Some((place, Some(both)));
                Ok(())
            }
            Err(e) => Err(Trouble::Other(Trouble::text(&e))),
        }
    }

    fn take(&self, step: &Step) -> Result<(), Trouble> {
        let place = &self.places[step.place];
        let (from, to) = (place.from.join(&step.old_name), place.to.join(&step.name));
        let shown = step.shown.as_ref().filter(|_| step.replace);
        if place.other_rights && !step.facts.is_dir() && !step.facts.is_link {
            return held::relocate_adopting(&from, &step.facts.id, &to, shown);
        }
        let rights = (place.other_rights && !step.facts.is_link)
            .then(|| disk::Rights::of(&from).ok())
            .flatten();
        held::relocate(&from, &step.facts.id, &to, shown)?;
        if let Some(rights) = rights {
            // The item is where it belongs; like Explorer, do not make a fuss if only this fails.
            let _ = disk::adopt_rights(&to, &rights);
        }
        Ok(())
    }

    /// Source folders whose contents have found their place elsewhere. Innermost first; those that still contain something
    /// refuse to go, which is what we want.
    fn remove_merged(&self) {
        for (place, root) in self
            .places
            .iter()
            .rev()
            .filter_map(|p| Some((p, &self.roots[p.merged?])))
        {
            if self.shared.control().is_cancelled() {
                self.shared.set_cancelled();
                break;
            }
            let carry = || {
                let _from = held::pin(&place.from, Some(&place.from_id), false)?;
                if disk::named_streams(&place.from)?.is_empty() {
                    return Ok(());
                }
                let _to = held::pin_target(&place.to, &place.to_id)?;
                root.touched.store(true, Ordering::Relaxed);
                disk::carry_streams(&place.from, &place.to)
            };
            if let Err(e) = carry() {
                let text = format!(
                    "The folder's additional data could not be moved, so the folder was kept: {}",
                    Trouble::text(&e)
                );
                self.shared.error(&place.shown, &text);
                continue;
            }
            // An empty folder has no contents to move, but is gone all the same.
            if held::delete(&place.from, &place.from_id).is_ok() {
                root.touched.store(true, Ordering::Relaxed);
            }
        }
    }

    fn record(&self) {
        for root in self
            .roots
            .iter()
            .filter(|r| r.touched.load(Ordering::Relaxed))
        {
            self.shared.record(OpRecord::Moved {
                from: root.source.clone(),
                to: self.dest_dir.join(&root.name),
                replaced: root.merged || root.replaced.load(Ordering::Relaxed),
            });
        }
    }

    fn leftovers(&self, denied: &[usize]) -> Vec<Leftover> {
        let left = denied.iter().map(|&i| {
            let step = &self.steps[i];
            let place = &self.places[step.place];
            Leftover {
                source: self.known(step),
                folder: place.to.clone(),
                name: step.name.clone(),
                selected: place.merged.is_none(),
            }
        });
        left.collect()
    }
}
