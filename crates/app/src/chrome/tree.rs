//! Lazily loaded folder tree of the sidebar.
use super::worker::{Job, Poll};
use eframe::egui;
use fx_core::CancelToken;
use fx_core::i18n::tr;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

type Listing = Result<Vec<(String, PathBuf)>, String>;

/// WORKER. Names and paths of the sub-folders in natural order.
pub fn sub_folders(dir: &Path, hidden: bool, system: bool, cancel: &CancelToken) -> Listing {
    let mut out = Vec::new();
    fx_fs::list::list_dir(dir, cancel, &mut |batch| {
        let visible = batch.into_iter().filter(|e| {
            e.is_dir()
                && (!e.is_hidden() || (hidden && !e.is_system()) || (system && e.is_system()))
        });
        out.extend(visible.map(|e| (e.name.to_string(), e.path(dir))));
    })
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => tr("No access to this folder").to_owned(),
        _ => e.to_string(),
    })?;
    out.sort_by(|a, b| fx_core::view::natural_cmp(&a.0, &b.0));
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Child {
    pub name: Arc<str>,
    pub path: Arc<Path>,
}

#[derive(Default)]
struct Node {
    expanded: bool,
    children: Option<Result<Vec<Child>, String>>,
    job: Option<Job<Listing>>,
}

#[derive(Default)]
pub struct Tree {
    /// Key: lower-cased path.
    nodes: HashMap<String, Node>,
}

/// One visible line below a root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Folder {
        depth: usize,
        child: Child,
        expanded: bool,
        expandable: bool,
    },
    Note {
        depth: usize,
        text: String,
    },
}

fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

impl Tree {
    pub fn is_expanded(&self, path: &Path) -> bool {
        self.nodes.get(&key(path)).is_some_and(|n| n.expanded)
    }

    pub fn set_expanded(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        on: bool,
        hidden: bool,
        system: bool,
    ) {
        self.nodes.entry(key(path)).or_default().expanded = on;
        if on {
            self.load(ctx, path, hidden, system);
        }
    }

    fn load(&mut self, ctx: &egui::Context, path: &Path, hidden: bool, system: bool) {
        let node = self.nodes.entry(key(path)).or_default();
        let dir = path.to_path_buf();
        // Replacing a running job cancels it.
        node.job = Some(Job::spawn(ctx, "tree", move |cancel| {
            sub_folders(&dir, hidden, system, cancel)
        }));
    }

    /// Re-read every open folder (after a file operation, F5 or a settings change); the old lists stay until then.
    pub fn reload(&mut self, ctx: &egui::Context, roots: &[PathBuf], hidden: bool, system: bool) {
        let mut open: Vec<PathBuf> = Vec::new();
        for root in roots.iter().filter(|r| self.is_expanded(r)) {
            open.push(root.clone());
            self.walk(root, 0, &mut |line| {
                if let Line::Folder {
                    child,
                    expanded: true,
                    ..
                } = line
                {
                    open.push(child.path.to_path_buf());
                }
            });
        }
        // Closed branches are read again when they are opened.
        for node in self.nodes.values_mut().filter(|n| !n.expanded) {
            node.children = None;
        }
        for dir in open {
            self.load(ctx, &dir, hidden, system);
        }
    }

    /// Drop everything below `root`; running jobs are cancelled.
    pub fn forget(&mut self, root: &Path) {
        self.nodes
            .retain(|k, _| !fx_core::location::is_same_or_inside(Path::new(k), root));
    }

    pub fn pump(&mut self) {
        for node in self.nodes.values_mut() {
            let Some(job) = &node.job else { continue };
            let listing = match job.poll() {
                Poll::Pending => continue,
                Poll::Ready(l) => l,
                Poll::Lost => Err(tr("This folder cannot be listed").into()),
            };
            node.job = None;
            node.children = Some(listing.map(|l| {
                l.into_iter()
                    .map(|(n, p)| Child {
                        name: n.into(),
                        path: p.into(),
                    })
                    .collect()
            }));
        }
    }

    /// Visit all visible lines below an expanded folder, top to bottom.
    pub fn walk(&self, root: &Path, depth: usize, visit: &mut dyn FnMut(Line)) {
        // Deep enough for any real tree, and bounded even with a junction pointing to its parent.
        if depth > 64 {
            return;
        }
        let Some(node) = self.nodes.get(&key(root)).filter(|n| n.expanded) else {
            return;
        };
        match &node.children {
            None => visit(Line::Note {
                depth,
                text: tr("Loading...").into(),
            }),
            Some(Err(e)) => visit(Line::Note {
                depth,
                text: e.clone(),
            }),
            Some(Ok(children)) => {
                for child in children {
                    let below = self.nodes.get(&key(&child.path));
                    let expanded = below.is_some_and(|n| n.expanded);
                    // Known to be empty: no arrow.
                    let expandable =
                        !below.is_some_and(|n| matches!(&n.children, Some(Ok(c)) if c.is_empty()));
                    visit(Line::Folder {
                        depth,
                        child: child.clone(),
                        expanded,
                        expandable,
                    });
                    if expanded {
                        self.walk(&child.path, depth + 1, visit);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(tree: &mut Tree) {
        for _ in 0..500 {
            tree.pump();
            if tree.nodes.values().all(|n| n.job.is_none()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("tree did not load");
    }

    fn names(tree: &Tree, root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        tree.walk(root, 0, &mut |l| {
            out.push(match l {
                Line::Folder { depth, child, .. } => format!("{depth}:{}", child.name),
                Line::Note { text, .. } => text,
            });
        });
        out
    }

    #[test]
    fn expands_lazily_and_reloads() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        for d in ["b10", "b2\\inner"] {
            std::fs::create_dir_all(dir.path().join(d)).unwrap();
        }
        std::fs::write(dir.path().join("file.txt"), "").unwrap();
        let mut tree = Tree::default();
        assert!(names(&tree, dir.path()).is_empty());
        tree.set_expanded(&ctx, dir.path(), true, false, false);
        assert_eq!(names(&tree, dir.path()), ["Loading..."]);
        wait(&mut tree);
        assert_eq!(names(&tree, dir.path()), ["0:b2", "0:b10"]);
        tree.set_expanded(&ctx, &dir.path().join("b2"), true, false, false);
        wait(&mut tree);
        assert_eq!(names(&tree, dir.path()), ["0:b2", "1:inner", "0:b10"]);

        std::fs::remove_dir_all(dir.path().join("b10")).unwrap();
        tree.reload(&ctx, &[dir.path().to_path_buf()], false, false);
        wait(&mut tree);
        assert_eq!(names(&tree, dir.path()), ["0:b2", "1:inner"]);
        tree.forget(&dir.path().join("b2"));
        assert_eq!(names(&tree, dir.path()), ["0:b2"]);
        tree.set_expanded(&ctx, dir.path(), false, false, false);
        assert!(names(&tree, dir.path()).is_empty());
    }

    #[test]
    fn missing_folder_shows_a_note() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let mut tree = Tree::default();
        tree.set_expanded(&ctx, &gone, true, false, false);
        wait(&mut tree);
        assert_eq!(names(&tree, &gone).len(), 1);
    }
}
