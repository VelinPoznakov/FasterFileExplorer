//! Decides, before anything is written, which item of an archive goes where. Nothing in here touches the disk.
use super::index::{Budget, Item, MAX_DEPTH, SEPARATORS, normalize};
#[cfg(target_os = "macos")]
use fx_core::rename::NameError;
use fx_core::rename::unique_name;
#[cfg(windows)]
use fx_core::rename::validate_name as check_name;
use fx_core::text::name_key;
use std::collections::{HashMap, HashSet};

pub(super) struct Dir {
    /// Index into `Plan::dirs`; `None` = the destination folder. Parents come before their children.
    pub parent: Option<usize>,
    pub name: String,
    /// Of the whole path within the destination.
    path_len: usize,
    /// The archive item it was made from, unless it is only implied by its content.
    pub item: Option<usize>,
}

pub(super) struct File {
    pub parent: Option<usize>,
    pub name: String,
    pub item: usize,
}

#[derive(Default)]
pub(super) struct Plan {
    pub dirs: Vec<Dir>,
    pub files: Vec<File>,
    /// (name in the archive, message)
    pub errors: Vec<(String, String)>,
    pub bytes: u64,
    /// The plan is not complete, as it would need too much memory.
    pub too_large: bool,
    /// Items of the archive that hold the attributes of another one: that one -> this one.
    #[cfg(target_os = "macos")]
    pub companions: HashMap<usize, usize>,
}

/// Whether an item can have this name here. Whatever else a file system does not accept, it says itself.
#[cfg(target_os = "macos")]
fn check_name(name: &str) -> Result<(), NameError> {
    if name.contains('\0') {
        return Err(NameError::IllegalChar('\0'));
    }
    Ok(())
}

fn is_absolute(name: &str) -> bool {
    // On Windows a colon also stands in front of the name of an alternate stream. Elsewhere it is an ordinary character,
    // except in a path from Windows.
    let drive = if cfg!(windows) {
        name.contains(':')
    } else {
        matches!(name.as_bytes(), [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic())
    };
    drive || name.starts_with(['/', '\\'])
}

/// Equal for names that are the same to the file system: neither case nor, on macOS, the way in which letters with marks
/// are stored makes a difference.
pub(super) fn key(name: &str) -> String {
    #[cfg(target_os = "macos")]
    if let Some(name) = crate::mac::composed(name) {
        return name_key(&name);
    }
    name_key(name)
}

/// "." or "./": the folder that was packed, as "tar -C folder ." writes it. It says nothing that is needed.
fn is_top(item: &Item) -> bool {
    item.is_dir && !item.is_symlink && item.path.is_empty() && item.name.starts_with('.')
}

/// Why this item must not be extracted, if so. Checks the complete decoded name.
fn refuse(item: &Item) -> Option<String> {
    if item.is_symlink {
        return Some("Skipped: symbolic links are not extracted".into());
    }
    if item.is_deletion {
        return Some("Skipped: the archive only says that this item is to be deleted".into());
    }
    if item.encrypted {
        return Some("The item is password-protected".into());
    }
    if is_absolute(&item.name) {
        return Some("Refused: the name is an absolute path".into());
    }
    if item.path.is_empty() {
        return Some("Refused: the item has no name".into());
    }
    for (depth, part) in item.path.split('/').enumerate() {
        if part == ".." {
            return Some("Refused: the path leads out of the destination folder".into());
        }
        if depth >= MAX_DEPTH {
            return Some("Refused: too many nested folders".into());
        }
        if let Err(e) = check_name(part) {
            return Some(format!("Refused: \"{part}\" is not a valid name. {e}"));
        }
    }
    None
}

/// `existing`: `key`s of the names already present in the destination folder. `in_any_order`: whether the content of an item
/// can be read when it is needed. Otherwise all companions remain files of their own.
#[cfg_attr(windows, allow(unused_variables))]
pub(super) fn plan(
    items: &[Item],
    wanted: Option<&[String]>,
    existing: HashSet<String>,
    in_any_order: bool,
    cancelled: &dyn Fn() -> bool,
) -> Plan {
    let mut planner = Planner {
        plan: Plan {
            #[cfg(target_os = "macos")]
            companions: match in_any_order {
                true => companions(items),
                false => HashMap::new(),
            },
            ..Plan::default()
        },
        #[cfg(target_os = "macos")]
        attached: HashSet::new(),
        used: existing.into_iter().map(|n| (None, n)).collect(),
        dirs: HashMap::new(),
        budget: Budget::default(),
        cancelled,
    };
    #[cfg(target_os = "macos")]
    planner
        .attached
        .extend(planner.plan.companions.values().copied());
    match wanted {
        None => {
            for (i, item) in items.iter().enumerate() {
                if planner.stopped() {
                    break;
                }
                if !planner.is_attached(i, item) {
                    planner.add(0, i, items, 0);
                }
            }
        }
        Some(wanted) => planner.add_wanted(items, wanted),
    }
    planner.plan
}

/// See `Plan::companions`.
#[cfg(target_os = "macos")]
fn companions(items: &[Item]) -> HashMap<usize, usize> {
    use super::apple_double::MAX;
    use super::index::split;
    let described = |item: &Item| {
        let (parent, leaf) = split(&item.path);
        let leaf = leaf.strip_prefix("._").filter(|l| !l.is_empty())?;
        if item.is_dir || refuse(item).is_some() || item.size > MAX {
            return None;
        }
        let parent = match parent.strip_prefix(APART) {
            Some("") => "",
            Some(below) => below.strip_prefix('/').unwrap_or(parent),
            None => parent,
        };
        Some(if parent.is_empty() {
            leaf.to_owned()
        } else {
            format!("{parent}/{leaf}")
        })
    };
    let by_path: HashMap<String, usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| Some((described(item)?, i)))
        .collect();
    if by_path.is_empty() {
        return HashMap::new();
    }
    let mut found: HashMap<usize, usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| refuse(item).is_none())
        .filter_map(|(i, item)| Some((i, *by_path.get(&item.path)?)))
        .collect();
    // One that describes another companion is an ordinary file: nobody would look for it.
    let attached: HashSet<usize> = found.values().copied().collect();
    found.retain(|item, _| !attached.contains(item));
    found
}

/// The folder in which the programs of the system collect companions.
#[cfg(target_os = "macos")]
const APART: &str = "__MACOSX";

struct Planner<'a> {
    plan: Plan,
    /// The items in `plan.companions` that describe others.
    #[cfg(target_os = "macos")]
    attached: HashSet<usize>,
    /// Folded output names that are taken, by folder.
    used: HashSet<(Option<usize>, String)>,
    /// Folded archive name -> output folder. The first part keeps the wanted entries apart from each other.
    dirs: HashMap<(usize, Option<usize>, String), usize>,
    budget: Budget,
    cancelled: &'a dyn Fn() -> bool,
}

impl Planner<'_> {
    fn stopped(&self) -> bool {
        self.plan.too_large || (self.cancelled)()
    }

    /// Whether the item is not a file of its own but becomes part of another one.
    #[cfg(target_os = "macos")]
    fn is_attached(&self, index: usize, item: &Item) -> bool {
        let is_apart = || {
            let below = item.path.strip_prefix(APART);
            below.is_some_and(|b| b.is_empty() || b.starts_with('/'))
        };
        self.attached.contains(&index) || item.is_dir && !self.attached.is_empty() && is_apart()
    }

    #[cfg(windows)]
    fn is_attached(&self, _: usize, _: &Item) -> bool {
        false
    }

    fn add_wanted(&mut self, items: &[Item], wanted: &[String]) {
        let mut sorted: Vec<usize> = (0..items.len()).collect();
        sorted.sort_by(|&a, &b| items[a].path.cmp(&items[b].path));
        let mut seen = HashSet::new();
        for (selection, name) in wanted.iter().enumerate() {
            let path = normalize(name, SEPARATORS);
            if path.is_empty() || !seen.insert(path.clone()) {
                continue;
            }
            // The part of the path in front of the leaf name is dropped.
            let skip = path.rfind('/').map_or(0, |i| i + 1);
            let inside = format!("{path}/");
            let from = |start: &str| sorted.partition_point(|&i| items[i].path.as_str() < start);
            let itself = sorted[from(&path)..]
                .iter()
                .take_while(|&&i| items[i].path == path);
            let content = sorted[from(&inside)..]
                .iter()
                .take_while(|&&i| items[i].path.starts_with(&inside));
            // Whoever asks for a companion itself gets it as a file.
            let as_files = path.starts_with("__MACOSX") || path[skip..].starts_with("._");
            let mut found = false;
            for &i in itself.chain(content) {
                if self.stopped() {
                    return;
                }
                found = true;
                if as_files || !self.is_attached(i, &items[i]) {
                    self.add(selection, i, items, skip);
                }
            }
            if !found {
                self.plan
                    .errors
                    .push((name.clone(), "The item is not in the archive".into()));
            }
        }
    }

    fn add(&mut self, selection: usize, index: usize, items: &[Item], skip: usize) {
        let item = &items[index];
        if is_top(item) {
            return;
        }
        if let Some(reason) = refuse(item) {
            self.plan.errors.push((item.name.clone(), reason));
            return;
        }
        let relative = &item.path[skip..];
        let (folders, leaf) = match relative.rsplit_once('/') {
            Some((folders, leaf)) => (Some(folders), leaf),
            None => (None, relative),
        };
        let mut parent = None;
        for name in folders.into_iter().flat_map(|f| f.split('/')) {
            parent = Some(self.dir(selection, parent, name));
        }
        if item.is_dir {
            let dir = self.dir(selection, parent, leaf);
            self.plan.dirs[dir].item.get_or_insert(index);
            self.count_companion(items, index);
        } else {
            let name = self.free_name(parent, leaf, false);
            self.plan.files.push(File {
                parent,
                name,
                item: index,
            });
            self.plan.bytes = self.plan.bytes.saturating_add(item.size);
            self.count_companion(items, index);
        }
    }

    #[cfg(target_os = "macos")]
    fn count_companion(&mut self, items: &[Item], index: usize) {
        if let Some(&companion) = self.plan.companions.get(&index) {
            self.plan.bytes = self.plan.bytes.saturating_add(items[companion].size);
        }
    }

    #[cfg(windows)]
    fn count_companion(&mut self, _: &[Item], _: usize) {}

    fn dir(&mut self, selection: usize, parent: Option<usize>, name: &str) -> usize {
        let key = (selection, parent, key(name));
        if let Some(&dir) = self.dirs.get(&key) {
            return dir;
        }
        let name = self.free_name(parent, name, true);
        let path_len = parent.map_or(0, |p| self.plan.dirs[p].path_len + 1) + name.len();
        self.plan.too_large |= !self.budget.take(path_len);
        self.plan.dirs.push(Dir {
            parent,
            name,
            path_len,
            item: None,
        });
        let dir = self.plan.dirs.len() - 1;
        self.dirs.insert(key, dir);
        dir
    }

    fn free_name(&mut self, parent: Option<usize>, name: &str, is_dir: bool) -> String {
        let used = &self.used;
        // Ends the search early when cancelled; the plan is thrown away then.
        let taken = |n: &str| used.contains(&(parent, key(n))) && !(self.cancelled)();
        let free = if taken(name) {
            unique_name(name, is_dir, &taken)
        } else {
            name.to_owned()
        };
        self.used.insert((parent, key(&free)));
        free
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Item {
        Item {
            name: name.into(),
            path: normalize(name, &['/', '\\']),
            is_dir: name.ends_with(['/', '\\']),
            is_symlink: false,
            is_deletion: false,
            encrypted: false,
            size: 1,
            modified: 0,
            created: 0,
            attrs: 0,
            mode: None,
        }
    }

    /// Output paths of folders ('/' at the end) and files, and the names of refused items.
    fn run(
        names: &[&str],
        wanted: Option<&[&str]>,
        existing: &[&str],
    ) -> (Vec<String>, Vec<String>) {
        let items: Vec<Item> = names.iter().map(|n| item(n)).collect();
        let wanted: Option<Vec<String>> = wanted.map(|w| w.iter().map(|s| s.to_string()).collect());
        let existing = existing.iter().map(|s| name_key(s)).collect();
        let plan = plan(&items, wanted.as_deref(), existing, true, &|| false);
        let mut dirs: Vec<String> = Vec::new();
        for d in &plan.dirs {
            let base = d.parent.map_or("", |p| &dirs[p]);
            dirs.push(format!("{base}{}/", d.name));
        }
        let files = plan
            .files
            .iter()
            .map(|f| format!("{}{}", f.parent.map_or("", |p| &dirs[p]), f.name));
        let all = files.collect::<Vec<_>>();
        (
            dirs.into_iter().chain(all).collect(),
            plan.errors.into_iter().map(|e| e.0).collect(),
        )
    }

    #[test]
    fn plain_tree() {
        let (out, errors) = run(&["a/", "a/x.txt", "b\\c/y", "z//./w"], None, &[]);
        assert_eq!(out, ["a/", "b/", "b/c/", "z/", "a/x.txt", "b/c/y", "z/w"]);
        assert!(errors.is_empty());
        // The folder itself has been packed, too.
        let (out, errors) = run(&["./", ".//./", "./x", "./a/"], None, &[]);
        assert_eq!(out, ["a/", "x"]);
        assert!(errors.is_empty());
    }

    #[test]
    fn hostile_names_are_refused() {
        let bad = [
            "../up",
            "a/../../up",
            "a/..",
            "..\\up",
            "/etc/passwd",
            "\\\\srv\\share\\x",
            "C:\\x",
            "a\0b",
            "",
            "/",
            ".",
        ];
        let (out, errors) = run(&bad, None, &[]);
        assert_eq!(out, [""; 0]);
        assert_eq!(errors, bad);
        let only_on_windows = [
            "C:x",
            "a:stream",
            "a/b:c/d",
            "NUL",
            "a/con.txt",
            "COM1/x",
            "trail./x",
            "trail ",
            "a/?",
            "a|b",
            "a\u{1}b",
        ];
        let (out, errors) = run(&only_on_windows, None, &[]);
        #[cfg(windows)]
        {
            assert_eq!(out, [""; 0]);
            assert_eq!(errors, only_on_windows);
        }
        #[cfg(target_os = "macos")]
        assert!(errors.is_empty() && out.contains(&"a|b".to_owned()));
        let deep = "d/".repeat(MAX_DEPTH + 1);
        assert_eq!(run(&[&deep], None, &[]).1.len(), 1);
    }

    #[test]
    fn collisions() {
        // With what is there already: the whole folder is renamed, once.
        assert_eq!(
            run(&["Foo/a", "foo/B/c", "bar.txt"], None, &["foo", "BAR.txt"]).0,
            [
                "Foo (2)/",
                "Foo (2)/B/",
                "Foo (2)/a",
                "Foo (2)/B/c",
                "bar (2).txt"
            ]
        );
        // Within the archive: folders that differ in case are one, files are kept apart.
        assert_eq!(
            run(&["D/x", "d/X", "d/x (2)"], None, &[]).0,
            ["D/", "D/x", "D/X (2)", "D/x (2) (2)"]
        );
        // A file and a folder of the same name.
        assert_eq!(run(&["n", "n/x"], None, &[]).0, ["n (2)/", "n", "n (2)/x"]);
        assert_eq!(run(&["n/x", "n"], None, &[]).0, ["n/", "n/x", "n (2)"]);
    }

    #[test]
    fn selected_entries() {
        let names = ["a/b/", "a/b/1", "a/b/c/2", "a/b2", "x/b/3", "f"];
        assert_eq!(
            run(&names, Some(&["a/b"]), &[]).0,
            ["b/", "b/c/", "b/1", "b/c/2"]
        );
        assert_eq!(
            run(&names, Some(&["a/b/", "x/b", "f", "f"]), &[]).0.len(),
            7
        );
        assert!(
            run(&names, Some(&["a/b", "x/b"]), &[])
                .0
                .contains(&"b (2)/3".to_string())
        );
        assert_eq!(run(&names, Some(&["a/b/c/2"]), &["2"]).0, ["2 (2)"]);
        assert_eq!(
            run(&names, Some(&["a/zzz"]), &[]),
            (vec![], vec!["a/zzz".to_string()])
        );
        assert_eq!(run(&names, Some(&[]), &[]), (vec![], vec![]));
    }
}
