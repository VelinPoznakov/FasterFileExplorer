//! Bring a listing up to date while keeping the indices of surviving entries traceable.
use fx_core::Entry;
use fx_core::text::name_key;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// In a map from old to new indices: the item no longer exists.
pub const GONE: u32 = u32::MAX;

pub type Merged = Option<(Vec<Entry>, Vec<u32>)>;

/// Identity of a name within its folder.
pub fn key(name: &OsStr) -> OsString {
    match name.to_str() {
        Some(s) => name_key(s).into(),
        None => name.to_ascii_uppercase(),
    }
}

fn identity(e: &Entry) -> OsString {
    match &e.recycle {
        Some(r) => r.physical.clone().into_os_string(),
        None => key(e.os_name()),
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
    merge(
        old,
        &mut fresh,
        identity,
        |fresh, k| Some(fresh.remove(k)),
        |fresh, out| out.extend(order.iter().filter_map(|k| fresh.remove(k))),
    )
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

/// Search results: replace or remove the entries at the given paths; nothing is added.
pub fn paths(old: &[Entry], changes: Vec<(PathBuf, Option<Entry>)>) -> Merged {
    let mut changes: HashMap<OsString, Option<Entry>> = changes
        .into_iter()
        .map(|(p, e)| (key(p.as_os_str()), e))
        .collect();
    let dir = std::path::Path::new("");
    merge(
        old,
        &mut changes,
        |e| key(e.path(dir).as_os_str()),
        |changes, k| changes.remove(k),
        |_, _| {},
    )
}

/// An item that vanished under its old name and appeared under the new one is the same item.
pub fn follow_renames(
    old: &[Entry],
    new: &[Entry],
    map: &mut [u32],
    renames: &[(OsString, OsString)],
) {
    if renames.is_empty() || !map.contains(&GONE) {
        return;
    }
    let targets: HashMap<&OsString, &OsString> = renames.iter().map(|(a, b)| (a, b)).collect();
    // Entries that survived keep their place at the front; everything behind them is new.
    let first_new = map.iter().filter(|&&i| i != GONE).count();
    let added: HashMap<OsString, u32> = new
        .iter()
        .enumerate()
        .skip(first_new)
        .map(|(i, e)| (identity(e), i as u32))
        .collect();
    for (e, slot) in old.iter().zip(map).filter(|(_, slot)| **slot == GONE) {
        if let Some(&i) = targets.get(&identity(e)).and_then(|t| added.get(*t)) {
            *slot = i;
        }
    }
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

    fn k(name: &str) -> OsString {
        key(name.as_ref())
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
    fn single_names() {
        let old = [e("a", 1), e("B", 1), e("c", 1)];
        let state = [
            ("b", Some(e("b", 1))),
            ("a", None),
            ("x", Some(e("x", 9))),
            ("gone", None),
        ];
        let (v, map) = names(
            &old,
            state
                .into_iter()
                .map(|(k, v)| (key(k.as_ref()), v))
                .collect(),
        )
        .unwrap();
        assert_eq!(show(&v), list(&[("b", 1), ("c", 1), ("x", 9)]));
        assert_eq!(map, [GONE, 0, 1]);
        assert!(names(&old, [(k("a"), Some(e("a", 1)))].into()).is_none());
        assert!(names(&old, [(k("zzz"), None)].into()).is_none());
    }

    #[test]
    fn renamed_items_keep_their_identity() {
        let old = [e("a", 1), e("b", 1)];
        let (v, mut map) = names(&old, [(k("a"), None), (k("c"), Some(e("C", 1)))].into()).unwrap();
        assert_eq!(map, [GONE, 0]);
        follow_renames(&old, &v, &mut map, &[(k("a"), k("c")), (k("b"), k("c"))]);
        assert_eq!(map, [1, 0]);
    }

    #[test]
    fn search_results_follow_renames_and_deletions() {
        let mut old = [e("a", 1), e("b", 1)];
        for e in &mut old {
            e.parent = Some(std::path::Path::new(r"C:\x").into());
        }
        let mut renamed = e("z", 1);
        renamed.parent = old[0].parent.clone();
        let (v, map) = paths(
            &old,
            vec![
                (r"C:\X\A".into(), Some(renamed)),
                (r"C:\x\b".into(), None),
                (r"C:\x\q".into(), None),
            ],
        )
        .unwrap();
        assert_eq!(show(&v), list(&[("z", 1)]));
        assert_eq!(map, [0, GONE]);
    }
}
