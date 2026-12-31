//! What was found and what the user has marked for deletion. At least one file of each group always stays unmarked.
use fx_core::ops::EqualFiles;
use fx_fs::duplicates::{Duplicate, Group};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

/// A line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub group: usize,
    /// `None`: the heading of the group.
    pub file: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Newest,
    Oldest,
}

#[derive(Clone, Default)]
pub struct Marks {
    groups: Arc<Vec<Group>>,
    /// For each group the line of its heading; its files follow.
    starts: Vec<usize>,
    lines: Vec<Line>,
    /// For each line.
    marked: Vec<bool>,
    /// Number of marked files of each group.
    in_group: Vec<usize>,
    count: usize,
    bytes: u64,
    /// Nothing can be marked, because nothing can be deleted there.
    locked: bool,
}

impl Marks {
    pub fn new(groups: Vec<Group>) -> Self {
        let mut out = Self {
            starts: Vec::with_capacity(groups.len()),
            ..Self::default()
        };
        for (group, found) in groups.iter().enumerate() {
            out.starts.push(out.lines.len());
            out.lines.push(Line { group, file: None });
            let files = (0..found.files.len()).map(|n| Line {
                group,
                file: Some(n),
            });
            out.lines.extend(files);
        }
        out.marked = vec![false; out.lines.len()];
        out.in_group = vec![0; groups.len()];
        out.groups = Arc::new(groups);
        out
    }

    pub fn lock(&mut self) {
        self.clear();
        self.locked = true;
    }
    pub fn is_locked(&self) -> bool {
        self.locked
    }
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
    pub fn groups(&self) -> &[Group] {
        &self.groups
    }
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }
    /// Number of marked files and what they take up.
    pub fn marked(&self) -> (usize, u64) {
        (self.count, self.bytes)
    }
    pub fn spare(&self) -> u64 {
        self.groups.iter().map(Group::spare).sum()
    }
    pub fn file(&self, line: usize) -> Option<&Duplicate> {
        let Line { group, file } = self.lines.get(line)?;
        self.groups[*group].files.get((*file)?)
    }
    pub fn is_marked(&self, line: usize) -> bool {
        self.marked.get(line).is_some_and(|m| *m)
    }

    /// Whether the mark of this line may be changed: it cannot be set if nothing else of the group would stay.
    pub fn can_change(&self, line: usize) -> bool {
        let Some(file) = self.file(line) else {
            return false;
        };
        let group = self.lines[line].group;
        let (_, len) = self.span(group);
        !self.locked && self.marked[line]
            || !self.locked && !file.shared && self.in_group[group] + 1 < len
    }

    /// First file line and number of files.
    fn span(&self, group: usize) -> (usize, usize) {
        (self.starts[group] + 1, self.groups[group].files.len())
    }

    pub fn toggle(&mut self, line: usize) {
        if self.can_change(line) {
            self.put(line, !self.marked[line]);
        }
    }

    fn put(&mut self, line: usize, on: bool) {
        if self.marked[line] == on {
            return;
        }
        self.marked[line] = on;
        let group = self.lines[line].group;
        let size = self.groups[group].size;
        if on {
            self.in_group[group] += 1;
            self.count += 1;
            self.bytes += size;
        } else {
            self.in_group[group] -= 1;
            self.count -= 1;
            self.bytes -= size;
        }
    }

    pub fn clear(&mut self) {
        self.marked.fill(false);
        self.in_group.fill(0);
        (self.count, self.bytes) = (0, 0);
    }

    /// Mark all files but one of each group, and but those that carry something that the others may lack.
    pub fn mark_all_but(&mut self, keep: Keep) {
        self.clear();
        for group in 0..self.groups.len() {
            let files = &self.groups[group].files;
            let date = |n: &usize| files[*n].modified;
            // Of several with the same date the first one.
            let stays = match keep {
                Keep::Newest => (0..files.len()).rev().max_by_key(date),
                Keep::Oldest => (0..files.len()).min_by_key(date),
            };
            let (start, len) = self.span(group);
            for n in (0..len).filter(|n| Some(*n) != stays) {
                if !self.groups[group].files[n].extras && self.can_change(start + n) {
                    self.put(start + n, true);
                }
            }
        }
    }

    /// WORKER, if there are many.
    pub fn choices(&self) -> Vec<EqualFiles> {
        let choice = |group: usize| {
            let (start, len) = self.span(group);
            let mut choice = EqualFiles::default();
            for n in 0..len {
                let file = self.groups[group].files[n].compared();
                if self.marked[start + n] {
                    choice.remove.push(file);
                } else {
                    choice.keep.push(file);
                }
            }
            choice
        };
        (0..self.groups.len())
            .filter(|&g| self.in_group[g] > 0)
            .map(choice)
            .collect()
    }

    /// What these files take up.
    pub fn size_of(&self, files: &HashSet<PathBuf>) -> u64 {
        let of_group = |g: &Group| {
            let count = g.files.iter().filter(|f| files.contains(&f.path)).count();
            g.size * count as u64
        };
        self.groups.iter().map(of_group).sum()
    }

    /// Take these files out of the list, and the groups in which nothing is left to choose.
    pub fn forget(&mut self, gone: &HashSet<PathBuf>) {
        let mut groups = Vec::new();
        let mut marked = HashSet::new();
        for (g, group) in self.groups.iter().enumerate() {
            let (start, _) = self.span(g);
            let left = (group.files.iter().enumerate()).filter(|(_, f)| !gone.contains(&f.path));
            let (numbers, files): (Vec<usize>, Vec<Duplicate>) =
                left.map(|(n, f)| (n, f.clone())).unzip();
            if files.len() < 2 || files.iter().all(|f| f.shared) {
                continue;
            }
            let still = numbers.iter().enumerate();
            marked.extend(
                still
                    .filter(|(_, n)| self.marked[start + **n])
                    .map(|(now, _)| (groups.len(), now)),
            );
            groups.push(Group {
                size: group.size,
                files,
            });
        }
        *self = Self::new(groups);
        for line in 0..self.lines.len() {
            let Line { group, file } = self.lines[line];
            if file.is_some_and(|f| marked.contains(&(group, f))) && self.can_change(line) {
                self.put(line, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::CancelToken;
    use fx_fs::duplicates::{Options, Progress, find};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    /// `names` with the days since they were changed.
    fn found(dir: &Path, names: &[(&str, u64)]) -> Marks {
        for (name, days) in names {
            let path = dir.join(name);
            std::fs::write(&path, &name[..1]).unwrap();
            let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let age = Duration::from_secs(days * 86_400);
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        search(dir)
    }

    fn search(dir: &Path) -> Marks {
        let options = Options::default();
        let found = find(dir, &options, &CancelToken::new(), &Progress::default());
        Marks::new(found.unwrap().groups)
    }

    fn marked(marks: &Marks) -> Vec<String> {
        let lines = (0..marks.lines().len()).filter(|&l| marks.is_marked(l));
        lines.map(|l| name(marks, l)).collect()
    }

    fn name(marks: &Marks, line: usize) -> String {
        let path = &marks.file(line).unwrap().path;
        path.file_name().unwrap().to_str().unwrap().to_owned()
    }

    fn line(marks: &Marks, wanted: &str) -> usize {
        (0..marks.lines().len())
            .find(|&l| marks.file(l).is_some() && name(marks, l) == wanted)
            .unwrap()
    }

    #[test]
    fn one_file_always_stays() {
        let t = tempfile::tempdir().unwrap();
        let mut marks = found(
            t.path(),
            &[("a1", 5), ("a2", 1), ("a3", 9), ("b1", 2), ("b2", 1)],
        );
        assert_eq!((marks.lines().len(), marks.spare()), (7, 3));
        for line in 0..7 {
            marks.toggle(line);
        }
        assert_eq!(marked(&marks), ["a1", "a2", "b1"]);
        assert_eq!(marks.marked(), (3, 3));
        let (a1, a3) = (line(&marks, "a1"), line(&marks, "a3"));
        assert!(!marks.can_change(a3) && marks.can_change(a1) && !marks.can_change(0));
        marks.toggle(a1);
        marks.toggle(a3);
        assert_eq!(marked(&marks), ["a2", "a3", "b1"]);
        for choice in marks.choices() {
            assert!(!choice.keep.is_empty() && !choice.remove.is_empty());
        }
        marks.mark_all_but(Keep::Newest);
        assert_eq!(marked(&marks), ["a1", "a3", "b1"]);
        marks.mark_all_but(Keep::Oldest);
        assert_eq!(marked(&marks), ["a1", "a2", "b2"]);
        marks.clear();
        assert_eq!((marks.marked(), marks.choices().len()), ((0, 0), 0));
        // Nothing happens for lines that do not exist.
        marks.toggle(99);
        assert!(!marks.is_marked(99) && !marks.can_change(99));
    }

    #[test]
    fn very_many_equal_files() {
        let t = tempfile::tempdir().unwrap();
        let group = found(t.path(), &[("a1", 5), ("a2", 1)]).groups()[0].clone();
        let files = group.files.iter().cycle().take(200_000).cloned().collect();
        let mut marks = Marks::new(vec![Group { files, ..group }]);
        let start = std::time::Instant::now();
        marks.mark_all_but(Keep::Newest);
        assert_eq!(marks.marked().0, 199_999);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn files_with_several_names_are_never_marked() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("more")).unwrap();
        found(t.path(), &[("a1", 1), ("a2", 5)]);
        std::fs::hard_link(t.path().join("a2"), t.path().join("more/a2")).unwrap();
        let mut marks = search(t.path());
        marks.mark_all_but(Keep::Newest);
        assert!(marked(&marks).is_empty());
        marks.mark_all_but(Keep::Oldest);
        assert_eq!(marked(&marks), ["a1"]);
        marks.toggle(line(&marks, "a2"));
        assert_eq!(marked(&marks), ["a1"]);
    }

    #[test]
    fn files_with_tags_or_streams_are_only_marked_one_by_one() {
        let t = tempfile::tempdir().unwrap();
        let mut group = found(t.path(), &[("a1", 5), ("a2", 1), ("a3", 9)]).groups()[0].clone();
        group.files[2].extras = true;
        let mut marks = Marks::new(vec![group]);
        marks.mark_all_but(Keep::Newest);
        assert_eq!(marked(&marks), ["a1"]);
        marks.toggle(line(&marks, "a3"));
        assert_eq!(marked(&marks), ["a1", "a3"]);
    }

    #[test]
    fn nothing_can_be_marked_when_locked() {
        let t = tempfile::tempdir().unwrap();
        let mut marks = found(t.path(), &[("a1", 5), ("a2", 1)]);
        marks.toggle(1);
        marks.lock();
        marks.toggle(1);
        marks.mark_all_but(Keep::Newest);
        assert!(marks.is_locked() && marked(&marks).is_empty() && !marks.can_change(1));
    }

    #[test]
    fn forgets_what_is_gone_and_keeps_the_marks() {
        let t = tempfile::tempdir().unwrap();
        let files = [("a1", 5), ("a2", 1), ("a3", 9), ("b1", 1), ("b2", 1)];
        let mut marks = found(t.path(), &files);
        for name in ["a1", "a3", "b2"] {
            marks.toggle(line(&marks, name));
        }
        let gone = HashSet::from([t.path().join("a1"), t.path().join("elsewhere")]);
        assert_eq!(marks.size_of(&gone), 1);
        marks.forget(&gone);
        assert_eq!(marked(&marks), ["a3", "b2"]);
        marks.forget(&HashSet::from([t.path().join("b1")]));
        assert_eq!(
            (marked(&marks), marks.groups().len()),
            (vec!["a3".into()], 1)
        );
        // The only one that was to stay.
        marks.forget(&HashSet::from([t.path().join("a2")]));
        assert!(marks.is_empty() && marks.lines().is_empty());
    }
}
