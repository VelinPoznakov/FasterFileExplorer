//! Bring a listing up to date while keeping the indices of surviving entries traceable.
use fx_core::Entry;
use fx_core::text::name_key;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// In a map from old to new indices: the item no longer exists.
pub const GONE: u32 = u32::MAX;

pub type Merged = Option<(Vec<Entry>, Vec<u32>)>;

/// The same for all names that Windows usually takes for one ("a.txt", "A.TXT"). Folders can be set to tell them apart,
/// so this only helps to find something, and never decides that two entries are the same one.
pub fn key(name: &OsStr) -> OsString {
    match name.to_str() {
        Some(s) => name_key(s).into(),
        None => name.to_ascii_uppercase(),
    }
}

/// The exact name on disk.
fn identity(e: &Entry) -> OsString {
    match &e.recycle {
        Some(r) => r.physical.clone().into_os_string(),
        None => e.os_name().to_owned(),
    }
}

fn same(a: &Entry, b: &Entry) -> bool {
    a.name == b.name
        && a.raw_name == b.raw_name
        && (a.size, a.modified, a.created, a.attrs, a.reparse_tag)
            == (b.size, b.modified, b.created, b.attrs, b.reparse_tag)
}

/// Replace a whole listing. `None` when nothing changed.
pub fn all(old: &[Entry], new: Vec<Entry>) -> Merged {
    let mut fresh: HashMap<OsString, Entry> = HashMap::with_capacity(new.len());
    let mut order = Vec::with_capacity(new.len());
    for e in new {
        let k = identity(&e);
        if fresh.insert(k.clone(), e).is_none() {
            order.push(k);
        }
    }
    respell(old, &mut fresh);
    merge(
        old,
        &mut fresh,
        identity,
        |fresh, k| Some(fresh.remove(k)),
        |fresh, out| out.extend(order.iter().filter_map(|k| fresh.remove(k))),
    )
}

/// An entry whose name has only changed its case is still the same one, provided there is no doubt which one it is: file
/// the new entry under the old name.
fn respell(old: &[Entry], fresh: &mut HashMap<OsString, Entry>) {
    let lone: Vec<&Entry> = old
        .iter()
        .filter(|e| e.recycle.is_none() && !fresh.contains_key(&identity(e)))
        .collect();
    if lone.is_empty() {
        return;
    }
    let known: HashSet<OsString> = old.iter().map(identity).collect();
    // `None`: more than one.
    let mut added: HashMap<OsString, Option<OsString>> = HashMap::new();
    for name in fresh.keys().filter(|k| !known.contains(*k)) {
        added
            .entry(key(name))
            .and_modify(|n| *n = None)
            .or_insert_with(|| Some(name.clone()));
    }
    for e in lone {
        if let Some(Some(name)) = added.remove(&key(e.os_name()))
            && let Some(entry) = fresh.remove(&name)
        {
            fresh.insert(identity(e), entry);
        }
    }
}

/// Apply the current state of some names; `None` = that name does not exist any more.
pub fn names(old: &[Entry], state: HashMap<OsString, Option<Entry>>) -> Merged {
    let mut added: Vec<OsString> = state
        .iter()
        .filter(|(_, e)| e.is_some())
        .map(|(k, _)| k.clone())
        .collect();
    added.sort_unstable();
    // An outer `None` = this name was already handed out; further entries with the same name are leftovers.
    let mut state: HashMap<OsString, Option<Option<Entry>>> =
        state.into_iter().map(|(k, e)| (k, Some(e))).collect();
    merge(
        old,
        &mut state,
        identity,
        |state, k| state.get_mut(k).map(|e| e.take().flatten()),
        |state, out| {
            out.extend(
                added
                    .iter()
                    .filter_map(|k| state.remove(k).flatten().flatten()),
            )
        },
    )
}

/// Replace all search results. They come from many folders, so the whole path tells them apart.
pub fn results(old: &[Entry], new: Vec<Entry>) -> Merged {
    let place = |e: &Entry| e.path(std::path::Path::new("")).into_os_string();
    let order: Vec<OsString> = new.iter().map(place).collect();
    let mut fresh: HashMap<OsString, Entry> = order.iter().cloned().zip(new).collect();
    merge(
        old,
        &mut fresh,
        place,
        |fresh, k| Some(fresh.remove(k)),
        |fresh, out| out.extend(order.iter().filter_map(|k| fresh.remove(k))),
    )
}

/// Search results: replace or remove the entries at the given paths; nothing is added. A path may be spelled differently
/// from the entry's if there is only one that can be meant.
pub fn paths(old: &[Entry], changes: Vec<(PathBuf, Option<Entry>)>) -> Merged {
    let dir = std::path::Path::new("");
    let place = |e: &Entry| e.path(dir).into_os_string();
    let mut alike: HashMap<OsString, Option<OsString>> = HashMap::new();
    let mut exact: HashSet<OsString> = HashSet::with_capacity(old.len());
    for e in old {
        let path = place(e);
        alike
            .entry(key(&path))
            .and_modify(|p| *p = None)
            .or_insert_with(|| Some(path.clone()));
        exact.insert(path);
    }
    let mut changes: HashMap<OsString, Option<Entry>> = changes
        .into_iter()
        .map(|(p, e)| {
            let p = p.into_os_string();
            let other = if exact.contains(&p) {
                None
            } else {
                alike.get(&key(&p)).cloned().flatten()
            };
            (other.unwrap_or(p), e)
        })
        .collect();
    merge(
        old,
        &mut changes,
        place,
        |changes, k| changes.remove(k),
        |_, _| {},
    )
}

/// `lookup`: `None` = leave the entry alone, `Some(None)` = remove, `Some(Some(e))` = replace. `rest` appends new entries.
fn merge<S>(
    old: &[Entry],
    source: &mut S,
    id: impl Fn(&Entry) -> OsString,
    lookup: impl Fn(&mut S, &OsString) -> Option<Option<Entry>>,
    rest: impl FnOnce(&mut S, &mut Vec<Entry>),
) -> Merged {
    let mut changed = false;
    let mut out = Vec::with_capacity(old.len());
    let mut map = Vec::with_capacity(old.len());
    for e in old {
        let e = match lookup(source, &id(e)) {
            None => e.clone(),
            Some(None) => {
                changed = true;
                map.push(GONE);
                continue;
            }
            Some(Some(new)) => {
                changed |= !same(e, &new);
                new
            }
        };
        map.push(out.len() as u32);
        out.push(e);
    }
    let before = out.len();
    rest(source, &mut out);
    changed |= out.len() != before;
    changed.then_some((out, map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_with_the_same_name_in_different_folders() {
        let at = |dir: &str| Entry {
            parent: Some(std::path::Path::new(dir).into()),
            ..e("x", 1)
        };
        let old = [at("a"), at("b"), at("c")];
        let (now, map) = results(&old, vec![at("d"), at("c"), at("a")]).unwrap();
        let dirs: Vec<_> = now.iter().map(|e| e.parent.clone().unwrap()).collect();
        assert_eq!(
            dirs,
            ["a", "c", "d"].map(|d| std::path::Path::new(d).into())
        );
        assert_eq!(map, [0, GONE, 1]);
        assert!(results(&now, now.clone()).is_none());
    }

    fn k(name: &str) -> OsString {
        name.into()
    }
    fn e(name: &str, size: u64) -> Entry {
        Entry::new(OsStr::new(name), 0, size, 1, 1)
    }
    fn show(v: &[Entry]) -> Vec<(String, u64)> {
        v.iter().map(|e| (e.name.to_string(), e.size)).collect()
    }
    fn list(v: &[(&str, u64)]) -> Vec<(String, u64)> {
        v.iter().map(|(n, s)| (n.to_string(), *s)).collect()
    }

    #[test]
    fn full_merge_keeps_order_and_maps_indices() {
        let old = [e("a", 1), e("b", 1), e("c", 1)];
        let (v, map) = all(&old, vec![e("d", 1), e("C", 1), e("a", 2)]).unwrap();
        assert_eq!(show(&v), list(&[("a", 2), ("C", 1), ("d", 1)]));
        assert_eq!(map, [0, GONE, 1]);
        assert!(
            all(&old, vec![e("c", 1), e("b", 1), e("a", 1)]).is_none(),
            "order on disk is irrelevant"
        );
    }

    #[test]
    fn names_that_differ_in_case_are_different_items() {
        let both = || vec![e("a.txt", 1), e("A.txt", 2)];
        let mut new = both();
        new.push(e("new", 1));
        let (v, map) = all(&both(), new).unwrap();
        assert_eq!(show(&v), list(&[("a.txt", 1), ("A.txt", 2), ("new", 1)]));
        assert_eq!(map, [0, 1]);
        // One of them disappears: it is that one.
        let (v, map) = all(&both(), vec![e("A.txt", 2)]).unwrap();
        assert_eq!((show(&v), map), (list(&[("A.txt", 2)]), vec![GONE, 0]));
        let (v, map) = names(&both(), [(k("a.txt"), None)].into()).unwrap();
        assert_eq!((show(&v), map), (list(&[("A.txt", 2)]), vec![GONE, 0]));
        let mut found = both();
        for e in &mut found {
            e.parent = Some(std::path::Path::new("x").into());
        }
        let (v, _) = paths(
            &found,
            vec![(std::path::Path::new("x").join("A.txt"), None)],
        )
        .unwrap();
        assert_eq!(show(&v), list(&[("a.txt", 1)]));
    }

    #[test]
    fn single_names() {
        let old = [e("a", 1), e("B", 1), e("c", 1)];
        let state = [
            ("B", Some(e("B", 1))),
            ("a", None),
            ("x", Some(e("x", 9))),
            ("gone", None),
        ];
        let (v, map) = names(
            &old,
            state.into_iter().map(|(name, v)| (k(name), v)).collect(),
        )
        .unwrap();
        assert_eq!(show(&v), list(&[("B", 1), ("c", 1), ("x", 9)]));
        assert_eq!(map, [GONE, 0, 1]);
        assert!(names(&old, [(k("a"), Some(e("a", 1)))].into()).is_none());
        assert!(names(&old, [(k("zzz"), None)].into()).is_none());
    }

    #[test]
    fn search_results_follow_renames_and_deletions() {
        let mut old = [e("a", 1), e("b", 1)];
        for e in &mut old {
            e.parent = Some(std::path::Path::new("x").into());
        }
        let at = |folder: &str, name: &str| std::path::Path::new(folder).join(name);
        let mut renamed = e("z", 1);
        renamed.parent = old[0].parent.clone();
        let (v, map) = paths(
            &old,
            vec![
                (at("X", "A"), Some(renamed)),
                (at("x", "b"), None),
                (at("x", "q"), None),
            ],
        )
        .unwrap();
        assert_eq!(show(&v), list(&[("z", 1)]));
        assert_eq!(map, [0, GONE]);
    }
}
