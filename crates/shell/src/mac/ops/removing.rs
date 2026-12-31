//! Permanent deletion. Each folder is held open while its contents go, so that a folder exchanged for another one, or for a
//! link, costs nothing: only what was there when the operation began is deleted.
use super::disk::{CHANGED, Dir, Result, Trouble};
use super::tree::{Node, Scan};
use super::{Engine, Selected};
use fx_core::ops::{OpRecord, TrashTimes};
use std::path::Path;

/// `seen`: only what is in there and was not changed since is deleted.
pub fn run(engine: &Engine, items: Vec<Selected>, seen: Option<&TrashTimes>) {
    let mut work = Vec::new();
    for item in items {
        if !engine.shared.step(&item.path) {
            return;
        }
        let Some(dir) = engine.open(&item) else {
            continue;
        };
        let volume = dir.volume();
        let scan = Scan {
            engine,
            device: item.facts.device,
            skip_attribute_files: volume.as_ref().is_ok_and(|v| !v.attributes),
            refuse: |_, _, _| None,
            seen,
        };
        let mut node = Node::<()>::new(item.name.clone(), item.facts);
        if scan.tree(&dir, &mut node, &item.path).is_err() {
            return;
        }
        work.push((item, node, volume.is_ok_and(|v| v.lasting_ids)));
    }
    let total = work.iter().map(|(_, node, _)| count(node)).sum();
    let mut deletion = Deletion {
        engine,
        done: 0,
        total,
        lasting: true,
        any: false,
    };
    for (item, node, lasting) in work {
        (deletion.lasting, deletion.any) = (lasting, false);
        let Some(dir) = engine.open(&item) else {
            continue;
        };
        let result = deletion.delete(&dir, &node, &item.path);
        if result == Ok(true) {
            engine
                .shared
                .record(OpRecord::DeletedForever { path: item.path });
        } else if deletion.any {
            engine.shared.unrecorded();
        }
        if result.is_err() {
            return;
        }
    }
}

fn count(node: &Node<()>) -> u64 {
    1 + node.children.iter().map(count).sum::<u64>()
}

struct Deletion<'a> {
    engine: &'a Engine,
    done: u64,
    total: u64,
    /// Of the volume, see `Volume::lasting_ids`.
    lasting: bool,
    /// Something of the current item is gone.
    any: bool,
}

impl Deletion<'_> {
    /// Whether the item is gone. `Err`: cancelled.
    fn delete(&mut self, dir: &Dir, node: &Node<()>, path: &Path) -> Result<bool> {
        let shared = &self.engine.shared;
        if !shared.checkpoint() {
            return Err(Trouble::Cancelled);
        }
        shared.show(Some(&node.name), self.done, self.total, false);
        self.done += 1;
        if node.facts.is_dir() {
            let inside = match dir.known_child(&node.name, &node.facts) {
                Ok(inside) => inside,
                Err(e) if e.is_gone() => return Ok(true),
                Err(e) => {
                    shared.error(path, &e.text());
                    return Ok(false);
                }
            };
            let mut empty = node.complete;
            for child in &node.children {
                empty &= self.delete(&inside, child, &path.join(&child.name))?;
            }
            // The reason has been reported.
            if !empty {
                return Ok(false);
            }
        }
        match self.delete_one(dir, node) {
            Ok(()) => {
                self.any = true;
                Ok(true)
            }
            Err(e) if e.is_gone() => Ok(true),
            Err(e) => {
                shared.error(path, &node.facts.explain(e).text());
                Ok(false)
            }
        }
    }

    fn delete_one(&self, dir: &Dir, node: &Node<()>) -> Result<()> {
        self.engine.moment(super::Moment::Deleting, &node.name)?;
        if !dir
            .stat(&node.name)?
            .is_same_item(&node.facts, self.lasting)
        {
            return Err(CHANGED.into());
        }
        dir.unlink(&node.name, node.facts.is_dir())
    }
}
