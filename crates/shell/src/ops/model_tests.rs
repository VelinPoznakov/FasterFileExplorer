//! Random trees, random answers, random moments of cancelling, compared with a simple model in memory.
//! Every file has unique contents, so that losing any of them is noticed.
use super::names::{copy_name, free_name};
use super::tests::{quiet, temp};
use super::*;
use fx_core::ops::Resolution;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

type Dir = BTreeMap<String, Node>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    File(String),
    Dir(Dir),
}

/// xorshift: repeatable, and good enough here.
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

fn random_dir(random: &mut Random, depth: u64, label: &str, count: &mut u32) -> Dir {
    let mut dir = Dir::new();
    for name in ["a", "b", "c.x", "d", "a (2)", "c (2).x"] {
        if !random.chance(55) {
            continue;
        }
        let node = if depth > 0 && random.chance(45) {
            Node::Dir(random_dir(random, depth - 1, label, count))
        } else {
            *count += 1;
            // Of different lengths; some empty files would be alike, so there are none.
            Node::File(format!(
                "{label}{count}{}",
                "x".repeat(random.below(3000) as usize)
            ))
        };
        dir.insert(name.into(), node);
    }
    dir
}

fn write_dir(path: &Path, dir: &Dir) {
    fs::create_dir_all(path).unwrap();
    for (name, node) in dir {
        match node {
            Node::File(text) => fs::write(path.join(name), text).unwrap(),
            Node::Dir(dir) => write_dir(&path.join(name), dir),
        }
    }
}

fn read_dir(path: &Path) -> Dir {
    let entries = fs::read_dir(path).unwrap().map(Result::unwrap);
    let node = |e: &fs::DirEntry| {
        if e.file_type().unwrap().is_dir() {
            Node::Dir(read_dir(&e.path()))
        } else {
            Node::File(fs::read_to_string(e.path()).unwrap())
        }
    };
    entries
        .map(|e| (e.file_name().into_string().unwrap(), node(&e)))
        .collect()
}

fn contents<'a>(dir: &'a Dir, out: &mut BTreeSet<&'a str>) {
    for node in dir.values() {
        match node {
            Node::File(text) => {
                out.insert(text);
            }
            Node::Dir(dir) => contents(dir, out),
        }
    }
}

/// The answer depends only on the place, so that model and engine agree.
fn answer(seed: u64, target: &str) -> Resolution {
    let mut hasher = DefaultHasher::new();
    (seed, target).hash(&mut hasher);
    [Resolution::Replace, Resolution::Skip, Resolution::KeepBoth][hasher.finish() as usize % 3]
}

struct Model {
    seed: u64,
    moving: bool,
    /// Contents given up because the user chose to replace them.
    replaced: BTreeSet<String>,
}

impl Model {
    fn free(dst: &Dir, coming: &BTreeSet<String>, name: &str, is_dir: bool) -> String {
        let taken = |n: &OsStr| {
            n.to_str()
                .is_some_and(|n| dst.contains_key(n) || coming.contains(n))
        };
        free_name(OsStr::new(name), is_dir, &taken)
            .into_string()
            .unwrap()
    }

    /// `at`: path of `dst` as used for the answers.
    fn transfer(&mut self, src: &mut Dir, names: &[String], dst: &mut Dir, at: &str) {
        let mut coming: BTreeSet<String> = names.iter().cloned().collect();
        // New names are given with everything else still in its place.
        let before = dst.clone();
        for name in names {
            let Some(node) = src.get(name).cloned() else {
                continue;
            };
            let target = format!("{at}/{name}");
            if let (Node::Dir(_), Some(Node::Dir(into))) = (&node, dst.get_mut(name)) {
                let Some(Node::Dir(from)) = src.get_mut(name) else {
                    unreachable!()
                };
                let children: Vec<_> = from.keys().cloned().collect();
                self.transfer(from, &children, into, &target);
                if self.moving && from.is_empty() {
                    src.remove(name);
                }
                continue;
            }
            let mut new_name = name.clone();
            if let Some(there) = dst.get(name) {
                match (answer(self.seed, &target), &node, there) {
                    (Resolution::Replace, Node::File(_), Node::File(old)) => {
                        self.replaced.insert(old.clone());
                    }
                    (Resolution::KeepBoth, ..) => {
                        new_name = Self::free(&before, &coming, name, matches!(node, Node::Dir(_)));
                        coming.insert(new_name.clone());
                    }
                    _ => continue,
                }
            }
            dst.insert(new_name, node);
            if self.moving {
                src.remove(name);
            }
        }
    }

    /// `keep_both`: selected items get new names without a question.
    fn transfer_new(&mut self, src: &mut Dir, names: &[String], dst: &mut Dir) {
        for name in names {
            let Some(node) = src.get(name).cloned() else {
                continue;
            };
            let is_dir = matches!(node, Node::Dir(_));
            let taken = |n: &OsStr| n.to_str().is_some_and(|n| dst.contains_key(n));
            let name_os = OsStr::new(name);
            let new_name = if !taken(name_os) {
                name.clone()
            } else if self.moving {
                Self::free(dst, &BTreeSet::new(), name, is_dir)
            } else {
                copy_name(name_os, is_dir, &taken).into_string().unwrap()
            };
            dst.insert(new_name, node);
            if self.moving {
                src.remove(name);
            }
        }
    }
}

fn round(seed: u64) {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (_t, d) = temp();
    let mut count = 0;
    let mut src = random_dir(&mut random, 3, "s", &mut count);
    let mut dst = random_dir(&mut random, 3, "d", &mut count);
    let (src_path, dst_path) = (d.join("src"), d.join("dst"));
    write_dir(&src_path, &src);
    write_dir(&dst_path, &dst);
    let old = (src.clone(), dst.clone());

    let names: Vec<String> = src.keys().filter(|_| random.chance(75)).cloned().collect();
    let sources: Vec<_> = names.iter().map(|n| src_path.join(n)).collect();
    let (moving, far, keep_both) = (random.chance(60), random.chance(50), random.chance(20));
    let cancel = random
        .chance(35)
        .then(|| Duration::from_micros(random.below(9000)));
    let dest_dir = dst_path.clone();
    let request = if moving {
        OpRequest::Move {
            sources,
            dest_dir,
            keep_both,
        }
    } else {
        OpRequest::Copy {
            sources,
            dest_dir,
            keep_both,
        }
    };
    let what =
        format!("seed {seed}: moving {moving} far {far} keep_both {keep_both} cancel {cancel:?}");

    let handle = start_engine(request, 0, quiet(), far);
    let start = Instant::now();
    let mut questions = 0;
    let out = loop {
        if let Ok(out) = handle.outcome.recv_timeout(Duration::from_micros(200)) {
            break out;
        }
        if let Some(conflicts) = handle.control.question() {
            questions += 1;
            let place = |c: &fx_core::ops::Conflict| {
                let path = c
                    .target
                    .path
                    .strip_prefix(&dst_path)
                    .unwrap()
                    .to_str()
                    .unwrap();
                format!("/{}", path.replace('\\', "/"))
            };
            handle
                .control
                .answer(conflicts.iter().map(|c| answer(seed, &place(c))).collect());
        }
        if cancel.is_some_and(|c| start.elapsed() >= c) {
            handle.control.cancel();
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "{what}: hangs {:?} {:?}",
            handle.control,
            handle.progress
        );
    };
    assert!(out.errors.is_empty(), "{what}: {out:?}");
    assert!(
        questions <= 1 && !(keep_both && questions > 0),
        "{what}: asked {questions} times"
    );

    let mut model = Model {
        seed,
        moving,
        replaced: BTreeSet::new(),
    };
    if keep_both {
        model.transfer_new(&mut src, &names, &mut dst);
    } else {
        model.transfer(&mut src, &names, &mut dst, "");
    }
    let real = (read_dir(&src_path), read_dir(&dst_path));

    // Never, whatever happens, may any contents be gone that the user did not give up.
    let (mut had, mut has) = (BTreeSet::new(), BTreeSet::new());
    contents(&old.0, &mut had);
    contents(&old.1, &mut had);
    contents(&real.0, &mut has);
    contents(&real.1, &mut has);
    for text in had.difference(&has) {
        assert!(
            model.replaced.contains(*text),
            "{what}: lost {}",
            &text[..text.len().min(10)]
        );
    }
    // Nor may there be anything incomplete, or left over from working.
    assert!(has.is_subset(&had), "{what}: damaged contents");
    for entry in fs::read_dir(&dst_path).unwrap() {
        assert!(
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with('~'),
            "{what}: temporary file left"
        );
    }
    for record in &out.records {
        let (OpRecord::Copied { from, to, .. } | OpRecord::Moved { from, to, .. }) = record else {
            panic!("{what}: {record:?}")
        };
        assert!(to.exists(), "{what}: {record:?}");
        let whole = matches!(
            record,
            OpRecord::Moved {
                replaced: false,
                ..
            }
        );
        assert!(!(whole && from.exists()), "{what}: {record:?}");
    }
    if !moving {
        assert_eq!(real.0, old.0, "{what}: a copy changed its source");
    }
    if out.aborted {
        assert!(cancel.is_some(), "{what}");
        return;
    }
    // Compared by names first, for readable failures.
    let list = |d: &Dir| format!("{d:?}").replace('x', "");
    assert_eq!(list(&real.0), list(&src), "{what}: sources");
    assert_eq!(list(&real.1), list(&dst), "{what}: destination");
    assert_eq!(real, (src, dst), "{what}");

    // Undoing everything that can be undone gives back the old state, except for what was merged or replaced.
    let complete = out.records.iter().all(|r| {
        matches!(
            r,
            OpRecord::Copied {
                replaced: false,
                ..
            } | OpRecord::Moved {
                replaced: false,
                ..
            }
        )
    });
    if complete && moving {
        let undo = fx_core::undo::invert(&out);
        if let Some(undo) = undo {
            let handle = start_engine(undo.clone(), 0, quiet(), far);
            let Ok(out) = handle.outcome.recv_timeout(Duration::from_secs(20)) else {
                panic!(
                    "{what}: undo hangs {:?} {:?} {undo:?} {:?}",
                    handle.control,
                    handle.progress,
                    read_dir(&d)
                );
            };
            assert!(
                out.errors.is_empty() && !out.aborted,
                "{what}: undo {out:?}"
            );
            assert_eq!(
                (read_dir(&src_path), read_dir(&dst_path)),
                old,
                "{what}: undo"
            );
        }
    }
}

/// FX_SEEDS=from..to tries other ones.
#[test]
fn random_transfers_match_the_model() {
    let seeds = std::env::var("FX_SEEDS").ok().and_then(|s| {
        let (from, to) = s.split_once("..")?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    for seed in seeds.unwrap_or(0u64..60) {
        round(seed);
    }
}
