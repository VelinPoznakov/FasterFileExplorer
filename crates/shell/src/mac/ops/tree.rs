//! What is in a folder, looked at once before anything is done with it.
use super::Engine;
use super::disk::{Dir, Facts, Kind, Result, Trouble};
use super::emptying::changed;
use fx_core::ops::TrashTimes;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Deeper than any path that the system accepts, but not so deep that memory or open files run out.
const MAX_DEPTH: usize = 1000;

pub struct Node<T> {
    pub name: OsString,
    pub facts: Facts,
    pub children: Vec<Node<T>>,
    /// Whether `children` is everything there is.
    pub complete: bool,
    pub plan: T,
}

impl<T: Default> Node<T> {
    pub fn new(name: OsString, facts: Facts) -> Self {
        Self {
            name,
            facts,
            children: Vec::new(),
            complete: false,
            plan: T::default(),
        }
    }
}

pub const OTHER_DRIVE: &str =
    "This is another drive that is only shown in this folder. It was left alone.";
pub const ONLY_IN_CLOUD: &str =
    "This file is only in iCloud. Download it in the Finder first, then try again.";

/// How a tree is looked at.
pub struct Scan<'a> {
    pub engine: &'a Engine,
    /// Volume of the item that the user has selected. Others that hang in the tree are never entered.
    pub device: i32,
    /// See `is_attribute_file`.
    pub skip_attribute_files: bool,
    /// Why an item cannot be worked on, if so.
    pub refuse: fn(&Dir, &OsStr, &Facts) -> Option<Trouble>,
    /// See `removing::run`.
    pub seen: Option<&'a TrashTimes>,
}

impl Scan<'_> {
    /// Fills in what is below `node`, which is in `parent`. What cannot be worked on is reported and left out. `Err`:
    /// cancelled.
    pub fn tree<T: Default>(&self, parent: &Dir, node: &mut Node<T>, path: &Path) -> Result<()> {
        self.level(parent, node, path, 0)
    }

    fn level<T: Default>(
        &self,
        parent: &Dir,
        node: &mut Node<T>,
        path: &Path,
        depth: usize,
    ) -> Result<()> {
        if !node.facts.is_dir() {
            node.complete = true;
            return Ok(());
        }
        if !self.engine.shared.checkpoint() {
            return Err(Trouble::Cancelled);
        }
        let report = |path: &Path, e: &Trouble| self.engine.shared.error(path, &e.text());
        let dir = match parent.known_child(&node.name, &node.facts) {
            Ok(dir) if depth < MAX_DEPTH => dir,
            Ok(_) => {
                report(path, &"Too many folders inside of each other.".into());
                return Ok(());
            }
            Err(e) => {
                report(path, &e);
                return Ok(());
            }
        };
        let names = match children(&dir, self.skip_attribute_files) {
            Ok(names) => names,
            Err(e) => {
                report(path, &e);
                return Ok(());
            }
        };
        node.complete = true;
        let mut gone = Vec::new();
        for name in names {
            let at = path.join(&name);
            let facts = match dir.look(&name) {
                Ok(Some(facts)) => facts,
                Ok(None) => {
                    gone.push(name);
                    continue;
                }
                Err(e) => {
                    report(&at, &e);
                    node.complete = false;
                    continue;
                }
            };
            let refusal = if facts.device == self.device {
                (self.refuse)(&dir, &name, &facts).or_else(|| changed(&facts, self.seen))
            } else {
                Some(OTHER_DRIVE.into())
            };
            if let Some(refusal) = refusal {
                report(&at, &refusal);
                node.complete = false;
                continue;
            }
            let mut child = Node::new(name, facts);
            self.level(&dir, &mut child, &at, depth + 1)?;
            node.children.push(child);
        }
        // Normally gone since the folder was read. But some servers list names that they do not find afterwards.
        if !gone.is_empty() {
            let now = children(&dir, self.skip_attribute_files).unwrap_or_else(|_| gone.clone());
            for name in gone.iter().filter(|n| now.contains(n)) {
                report(&path.join(name), &Trouble::Os(libc::ENOENT));
                node.complete = false;
            }
        }
        Ok(())
    }
}

/// The names in a folder, without the files that belong to others.
pub fn children(dir: &Dir, skip_attribute_files: bool) -> Result<Vec<OsString>> {
    let mut names = dir.names()?;
    if skip_attribute_files {
        let all = names.clone();
        names.retain(|name| {
            let owner = name.as_bytes().strip_prefix(b"._").map(OsStr::from_bytes);
            let owner = owner.filter(|o| all.binary_search_by(|n| n.as_os_str().cmp(o)).is_ok());
            owner.is_none() || !is_attribute_file(dir, name)
        });
    }
    Ok(names)
}

/// On volumes without extended attributes, the system keeps those of `name` in a file `._name`. It moves and deletes that file
/// together with the other one, so it is no item of its own.
pub fn is_attribute_file(dir: &Dir, name: &OsStr) -> bool {
    const APPLE_DOUBLE: [u8; 4] = [0, 5, 0x16, 7];
    begins_with(dir, name, &APPLE_DOUBLE)
}

/// Such files that lie on a volume with extended attributes, for example from an archive, are items like any other. Where they
/// become more than that, they have to come after their owner: the system deletes those without one when it makes a new file.
pub fn attribute_files_last<T>(node: &mut Node<T>) {
    node.children.sort_by_key(|n| is_attribute_name(&n.name));
    node.children.iter_mut().for_each(attribute_files_last);
}

pub fn is_attribute_name(name: &OsStr) -> bool {
    name.as_bytes().starts_with(b"._")
}

/// Before macOS 14, what is only in iCloud is represented by a small hidden file `.name.icloud` with a description. Copied, it
/// is worth nothing, and once it is gone, iCloud deletes the real one.
pub fn is_only_in_cloud(dir: &Dir, name: &OsStr) -> bool {
    let bytes = name.as_bytes();
    bytes.starts_with(b".") && bytes.ends_with(b".icloud") && begins_with(dir, name, b"bplist00")
}

/// Where the Finder keeps how it shows a folder. The user does not know of these files.
pub fn is_finder_settings(dir: &Dir, name: &OsStr) -> bool {
    name == ".DS_Store" && begins_with(dir, name, b"\0\0\0\x01Bud1")
}

fn begins_with(dir: &Dir, name: &OsStr, magic: &[u8]) -> bool {
    let mut start = vec![0; magic.len()];
    dir.stat(name).is_ok_and(|f| f.kind == Kind::File)
        && dir
            .read(name)
            .is_ok_and(|mut file| file.read_exact(&mut start).is_ok() && start == magic)
}
