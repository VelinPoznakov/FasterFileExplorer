use crate::index::{At, Buffers, Known};
use crate::list;
use crate::walk::{self, Visitor};
use fx_core::CancelToken;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirSize {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub inaccessible: u64,
}

impl std::ops::AddAssign for DirSize {
    fn add_assign(&mut self, o: Self) {
        self.bytes = self.bytes.saturating_add(o.bytes);
        self.files += o.files;
        self.dirs += o.dirs;
        self.inaccessible += o.inaccessible;
    }
}

/// Parallel recursive size; does not follow links/junctions. `None` when cancelled.
/// `dirs` does not count `path` itself. A file counts as itself, a link as nothing, a missing item as inaccessible.
/// Every name of a hard-linked file counts in full.
pub fn dir_size(path: &Path, cancel: &CancelToken) -> Option<DirSize> {
    size_in(Known::below, path, cancel)
}

/// `known`: finds out what is known about the folders below the roots.
fn size_in(
    known: impl FnOnce(&[PathBuf]) -> (Known, Vec<Option<At>>),
    path: &Path,
    cancel: &CancelToken,
) -> Option<DirSize> {
    if cancel.is_cancelled() {
        return None;
    }
    match list::stat(path) {
        Ok(entry) if entry.is_link() => return Some(DirSize::default()),
        Ok(entry) if !entry.is_dir() => {
            return Some(DirSize {
                bytes: entry.size,
                files: 1,
                ..DirSize::default()
            });
        }
        // On an error the folder may still be readable (its parent may not be): let the traversal find out.
        _ => {}
    }
    let roots = [list::verbatim(path)];
    let (known, places) = known(&roots);
    let sizer = Sizer {
        known,
        cancel,
        total: Mutex::default(),
    };
    walk::run(&sizer, roots.into_iter().zip(places).collect());
    if cancel.is_cancelled() {
        None
    } else {
        Some(sizer.total.into_inner())
    }
}

struct Sizer<'a> {
    known: Known,
    cancel: &'a CancelToken,
    total: Mutex<DirSize>,
}

struct Local {
    buffer: Buffers,
    size: DirSize,
}

impl Visitor for Sizer<'_> {
    type Task = (PathBuf, Option<At>);
    type Local = Local;

    fn local(&self) -> Local {
        Local {
            buffer: Buffers::new(),
            size: DirSize::default(),
        }
    }

    fn run(
        &self,
        (dir, at): Self::Task,
        local: &mut Local,
        spawn: &mut dyn FnMut(&mut Vec<Self::Task>),
    ) {
        let Local { buffer, size } = local;
        let mut subdirs = Vec::new();
        let result = self
            .known
            .enumerate(&dir, at, buffer, &|| self.stopped(), &mut |chunk| {
                for raw in chunk {
                    if raw.is_dir() {
                        size.dirs += 1;
                        if !raw.is_link() {
                            let at = self.known.child(at, &raw);
                            subdirs.push((list::child(&dir, &raw.os_name()), at));
                        }
                    } else {
                        size.files += 1;
                        size.bytes = size.bytes.saturating_add(raw.size);
                    }
                }
                spawn(&mut subdirs);
            });
        if result.is_err() {
            size.inaccessible += 1;
        }
    }

    fn flush(&self, local: &mut Local) {
        *self.total.lock() += std::mem::take(&mut local.size);
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn sums_tree_without_following_links() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("root");
        let outside = t.path().join("outside");
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("big"), vec![0; 5000]).unwrap();
        fs::write(root.join("one"), vec![0; 10]).unwrap();
        fs::write(root.join("a/two"), vec![0; 200]).unwrap();
        fs::write(root.join("a/b/c/three"), vec![0; 3000]).unwrap();
        fs::hard_link(root.join("one"), root.join("a/hard")).unwrap();
        crate::testing::junction(&root.join("jump"), &outside);
        crate::testing::junction(&root.join("a/loop"), &root);

        let size = |p: &Path| dir_size(p, &CancelToken::new());
        assert_eq!(
            size(&root),
            Some(DirSize {
                bytes: 3220,
                files: 4,
                dirs: 5,
                inaccessible: 0
            })
        );
        assert_eq!(
            size(&root.join("one")),
            Some(DirSize {
                bytes: 10,
                files: 1,
                ..DirSize::default()
            })
        );
        assert_eq!(size(&root.join("jump")), Some(DirSize::default()));
        assert_eq!(
            size(&root.join("nope")),
            Some(DirSize {
                inaccessible: 1,
                ..DirSize::default()
            })
        );
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(dir_size(&root, &cancelled), None);
    }
}
