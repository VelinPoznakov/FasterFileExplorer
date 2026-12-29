//! Decides, before anything is written, which item of an archive goes where. Nothing in here touches the disk.
use super::index::{Item, MAX_DEPTH, normalize};
use fx_core::rename::{unique_name, validate_name};
use fx_core::text::name_key;
use std::collections::{HashMap, HashSet};

pub(super) struct Dir {
    /// Index into `Plan::dirs`; `None` = the destination folder. Parents come before their children.
    pub parent: Option<usize>,
    pub name: String,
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
}

/// Why this item must not be extracted, if so. Checks the complete decoded name.
fn refuse(item: &Item) -> Option<String> {
    if item.is_symlink {
        return Some("Skipped: symbolic links are not extracted".into());
    }
    if item.encrypted {
        return Some("The item is password-protected".into());
    }
    if item.name.starts_with(['/', '\\']) || item.name.contains(':') {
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
        if let Err(e) = validate_name(part) {
            return Some(format!("Refused: \"{part}\" is not a valid name. {e}"));
        }
    }
    None
}

/// `existing`: `name_key`s of the names already present in the destination folder.
pub(super) fn plan(
    items: &[Item],
    wanted: Option<&[String]>,
    existing: HashSet<String>,
    cancelled: &dyn Fn() -> bool,
) -> Plan {
    let mut planner = Planner {
        plan: Plan::default(),
        used: existing.into_iter().map(|n| (None, n)).collect(),
        dirs: HashMap::new(),
        cancelled,
    };
    match wanted {
        None => {
            for (i, item) in items.iter().enumerate() {
                if cancelled() {
                    break;
                }
                planner.add(0, i, item, 0);
            }
        }
        Some(wanted) => planner.add_wanted(items, wanted),
    }
    planner.plan
}

struct Planner<'a> {
    plan: Plan,
    /// Folded output names that are taken, by folder.
    used: HashSet<(Option<usize>, String)>,
    /// Folded archive name -> output folder. The first part keeps the wanted entries apart from each other.
    dirs: HashMap<(usize, Option<usize>, String), usize>,
    cancelled: &'a dyn Fn() -> bool,
}

impl Planner<'_> {
    fn add_wanted(&mut self, items: &[Item], wanted: &[String]) {
        let mut sorted: Vec<usize> = (0..items.len()).collect();
        sorted.sort_by(|&a, &b| items[a].path.cmp(&items[b].path));
        let mut seen = HashSet::new();
        for (selection, name) in wanted.iter().enumerate() {
            let path = normalize(name);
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
            let mut found = false;
            for &i in itself.chain(content) {
                if (self.cancelled)() {
                    return;
                }
                found = true;
                self.add(selection, i, &items[i], skip);
            }
            if !found {
                self.plan
                    .errors
                    .push((name.clone(), "The item is not in the archive".into()));
            }
        }
    }

    fn add(&mut self, selection: usize, index: usize, item: &Item, skip: usize) {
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
        } else {
            let name = self.free_name(parent, leaf, false);
            self.plan.files.push(File {
                parent,
                name,
                item: index,
            });
            self.plan.bytes = self.plan.bytes.saturating_add(item.size);
        }
    }

    fn dir(&mut self, selection: usize, parent: Option<usize>, name: &str) -> usize {
        let key = (selection, parent, name_key(name));
        if let Some(&dir) = self.dirs.get(&key) {
            return dir;
        }
        let name = self.free_name(parent, name, true);
        self.plan.dirs.push(Dir {
            parent,
            name,
            item: None,
        });
        let dir = self.plan.dirs.len() - 1;
        self.dirs.insert(key, dir);
        dir
    }

    fn free_name(&mut self, parent: Option<usize>, name: &str, is_dir: bool) -> String {
        let used = &self.used;
        // Ends the search early when cancelled; the plan is thrown away then.
        let taken = |n: &str| used.contains(&(parent, name_key(n))) && !(self.cancelled)();
        let free = if taken(name) {
            unique_name(name, is_dir, &taken)
        } else {
            name.to_owned()
        };
        self.used.insert((parent, name_key(&free)));
        free
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Item {
        Item {
            name: name.into(),
            path: normalize(name),
            is_dir: name.ends_with(['/', '\\']),
            is_symlink: false,
            encrypted: false,
            size: 1,
            modified: 0,
            created: 0,
            attrs: 0,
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
        let plan = plan(&items, wanted.as_deref(), existing, &|| false);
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
            "",
            "/",
            ".",
        ];
        let (out, errors) = run(&bad, None, &[]);
        assert_eq!(out, [""; 0]);
        assert_eq!(errors, bad);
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
