//! Random trees, random answers, random moments of cancelling, compared with a simple model in memory: the same as for the
//! engine of Windows. Every file has unique contents, so that losing any of them is noticed.
use super::names::{copy_name, free_name};
use super::tests::{PATIENCE, all_ways, answered, far, names as names_in, quiet, temp};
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
    // Where the volume cannot store additional data, the system puts it into such files.
    let entries = entries.filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"._"));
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

/// `src` and `dst` are empty or do not exist. They may be on different volumes.
pub fn round(seed: u64, src_path: &Path, dst_path: &Path) {
    let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut count = 0;
    let mut src = random_dir(&mut random, 3, "s", &mut count);
    let mut dst = random_dir(&mut random, 3, "d", &mut count);
    write_dir(src_path, &src);
    write_dir(dst_path, &dst);
    let old = (src.clone(), dst.clone());

    let names: Vec<String> = src.keys().filter(|_| random.chance(75)).cloned().collect();
    let sources: Vec<_> = names.iter().map(|n| src_path.join(n)).collect();
    let (moving, way, keep_both) = (random.chance(60), random.below(4), random.chance(20));
    let knobs = all_ways()[way as usize].clone();
    let cancel = random
        .chance(35)
        .then(|| Duration::from_micros(random.below(9000)));
    let dest_dir = dst_path.to_owned();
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
        format!("seed {seed}: moving {moving} way {way} keep_both {keep_both} cancel {cancel:?}");

    let handle = start_with(request, quiet(), knobs.clone());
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
                    .strip_prefix(dst_path)
                    .unwrap()
                    .to_str()
                    .unwrap();
                format!("/{path}")
            };
            handle
                .control
                .answer(conflicts.iter().map(|c| answer(seed, &place(c))).collect());
        }
        if cancel.is_some_and(|c| start.elapsed() >= c) {
            handle.control.cancel();
        }
        assert!(
            start.elapsed() < PATIENCE,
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
    let real = (read_dir(src_path), read_dir(dst_path));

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
    let left = |d: &Dir| format!("{d:?}").contains('~');
    assert!(
        !left(&real.0) && !left(&real.1),
        "{what}: temporary file left"
    );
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
            let handle = start_with(undo.clone(), quiet(), knobs);
            let Ok(out) = handle.outcome.recv_timeout(PATIENCE) else {
                panic!(
                    "{what}: undo hangs {:?} {:?} {undo:?} {:?}",
                    handle.control,
                    handle.progress,
                    read_dir(dst_path)
                );
            };
            assert!(
                out.errors.is_empty() && !out.aborted,
                "{what}: undo {out:?}"
            );
            assert_eq!(
                (read_dir(src_path), read_dir(dst_path)),
                old,
                "{what}: undo"
            );
        }
    }
}

/// FX_SEEDS=from..to tries other ones.
#[test]
fn random_transfers_match_the_model() {
    for seed in seeds(0..150) {
        let (_t, d) = temp();
        round(seed, &d.join("src"), &d.join("dst"));
    }
}

// --- Interference from outside ---

/// Contents of all files below `path`, links not followed.
fn texts(path: &Path, out: &mut BTreeSet<String>) {
    for entry in fs::read_dir(path).unwrap().map(Result::unwrap) {
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            texts(&entry.path(), out);
        } else if kind.is_file() {
            out.insert(fs::read_to_string(entry.path()).unwrap());
        }
    }
}

fn folders(path: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(path).unwrap().map(Result::unwrap) {
        if entry.file_type().unwrap().is_dir() {
            out.push(entry.path());
            folders(&entry.path(), out);
        }
    }
}

fn shorten(text: &str) -> &str {
    &text[..text.len().min(10)]
}

/// While an operation runs, another program changes files the user is being asked about, and exchanges a folder for a
/// link that leads elsewhere. Nothing may be lost but what was shown and given up; and nothing where a link leads may be
/// touched because of a link in the source.
fn disturbed_round(seed: u64) {
    let mut random = Random(seed.wrapping_mul(0xD134_2543_DE82_EF95) | 1);
    let (_t, d) = temp();
    let mut count = 0;
    let src = random_dir(&mut random, 3, "s", &mut count);
    write_dir(&d.join("src"), &src);
    write_dir(&d.join("dst"), &random_dir(&mut random, 3, "d", &mut count));
    let lure = random_dir(&mut random, 2, "p", &mut count);
    write_dir(&d.join("precious"), &lure);
    fs::create_dir(d.join("aside")).unwrap();
    std::os::unix::fs::symlink(d.join("precious"), d.join("aside/link")).unwrap();
    let mut had = BTreeSet::new();
    texts(&d, &mut had);
    let mut given_up = BTreeSet::new();

    let names: Vec<&String> = src.keys().collect();
    let sources: Vec<_> = names.iter().map(|n| d.join("src").join(n)).collect();
    let dest_dir = d.join("dst");
    let kind = random.below(5);
    let request = match kind {
        0 => OpRequest::Delete {
            paths: sources,
            permanent: true,
        },
        1 => OpRequest::Copy {
            sources,
            dest_dir,
            keep_both: false,
        },
        _ => OpRequest::Move {
            sources,
            dest_dir,
            keep_both: false,
        },
    };
    let way = random.below(4);
    let (mut from_source, mut from_dest) = (Vec::new(), Vec::new());
    folders(&d.join("src"), &mut from_source);
    folders(&d.join("dst"), &mut from_dest);
    let in_source = random.chance(60);
    let candidates = if in_source { from_source } else { from_dest };
    let victim = (!candidates.is_empty() && random.chance(80))
        .then(|| candidates[random.below(candidates.len() as u64) as usize].clone());
    let swap = |victim: &Path| {
        let aside = d.join("aside/it");
        if fs::rename(victim, &aside).is_ok() {
            let _ = fs::rename(d.join("aside/link"), victim);
        }
    };
    let what = format!("seed {seed}: kind {kind} way {way} victim {victim:?}");

    let handle = start_with(request, quiet(), all_ways()[way as usize].clone());
    let start = Instant::now();
    let moment = Duration::from_micros(random.below(12_000));
    let mut victim = victim;
    let out = loop {
        if let Ok(out) = handle.outcome.recv_timeout(Duration::from_micros(200)) {
            break out;
        }
        if victim.is_some() && start.elapsed() > moment {
            swap(&victim.take().unwrap());
        }
        if let Some(conflicts) = handle.control.question() {
            let mut answers = Vec::new();
            for conflict in conflicts.iter() {
                let path = &conflict.target.path;
                let answer = match random.below(10) {
                    0..7 => Resolution::Replace,
                    7 => Resolution::Skip,
                    _ => Resolution::KeepBoth,
                };
                answers.push(answer);
                let Ok(old) = fs::read_to_string(path) else {
                    continue;
                };
                if answer == Resolution::Replace {
                    given_up.insert(old.clone());
                }
                if random.chance(25) {
                    count += 1;
                    let text = format!("e{count}{}", "x".repeat(random.below(3000) as usize));
                    fs::write(path, &text).unwrap();
                    given_up.insert(old);
                    had.insert(text);
                }
            }
            if random.chance(20)
                && let Some(victim) = victim.take()
            {
                swap(&victim);
            }
            handle.control.answer(answers);
        }
        assert!(start.elapsed() < PATIENCE, "{what}: hangs");
    };
    let mut has = BTreeSet::new();
    texts(&d, &mut has);
    if kind == 0 {
        // Deleted is what was selected, wherever it went meanwhile. Everything else has to be there.
        had.retain(|t| !t.starts_with('s'));
    }
    for text in had.difference(&has) {
        assert!(
            given_up.contains(text),
            "{what}: lost {} {out:?}",
            shorten(text)
        );
    }
    for text in has.difference(&had) {
        assert!(
            kind == 0 && text.starts_with('s'),
            "{what}: damaged {} {out:?}",
            shorten(text)
        );
    }
    if in_source || kind == 0 {
        assert_eq!(read_dir(&d.join("precious")), lure, "{what}: {out:?}");
    }
    let mut all = Vec::new();
    folders(&d, &mut all);
    for folder in all {
        for name in names_in(&folder) {
            assert!(!name.starts_with('~'), "{what}: {name} left {out:?}");
        }
    }
}

fn seeds(default: std::ops::Range<u64>) -> std::ops::Range<u64> {
    let given = std::env::var("FX_SEEDS").ok().and_then(|s| {
        let (from, to) = s.split_once("..")?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    given.unwrap_or(default)
}

#[test]
fn interference_does_not_cost_anything() {
    for seed in seeds(0..150) {
        disturbed_round(seed);
    }
}

const KILLED_DIR: &str = "FX_KILLED_DIR";

/// Contents that can be checked without the original: large ones are what they claim to be from beginning to end.
fn numbered(number: u32, len: usize) -> Vec<u8> {
    let mut data = format!("{number:08}").into_bytes();
    data.resize(len.max(16), number as u8 | 1);
    data
}

#[test]
fn killed_process() {
    let Some(dir) = std::env::var_os(KILLED_DIR).map(PathBuf::from) else {
        return;
    };
    let moving = dir.join("moving").exists();
    let sources: Vec<_> = names_in(&dir.join("src"))
        .iter()
        .map(|n| dir.join("src").join(n))
        .collect();
    let dest_dir = dir.join("dst");
    let request = if moving {
        OpRequest::Move {
            sources,
            dest_dir,
            keep_both: false,
        }
    } else {
        OpRequest::Copy {
            sources,
            dest_dir,
            keep_both: false,
        }
    };
    fs::write(dir.join("started"), "").unwrap();
    let knobs = if dir.join("near").exists() {
        Knobs::default()
    } else {
        far()
    };
    answered(request, knobs, |_| Resolution::Replace);
}

/// The process is ended at a random moment. Files of 1 MB or more are complete under their names or not there; whatever
/// is incomplete has its original; what was to be replaced is there in its old or its new form.
/// Returns whether the end came in the middle of a large file.
fn killed_round(seed: u64) -> bool {
    let mut random = Random(seed.wrapping_mul(0xA076_1D64_78BD_642F) | 1);
    let (_t, d) = temp();
    let moving = random.chance(70);
    if moving {
        fs::write(d.join("moving"), "").unwrap();
    }
    if random.chance(25) {
        fs::write(d.join("near"), "").unwrap();
    }
    let mut files = Vec::new();
    for number in 0..16u32 {
        let len = if random.chance(30) {
            (1 << 20) + random.below(24 << 20) as usize
        } else {
            random.below(9000) as usize
        };
        let name = format!(
            "{}/{number}",
            ["one", "two", "two/three"][random.below(3) as usize]
        );
        let (source, target) = (d.join("src").join(&name), d.join("dst").join(&name));
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let new = numbered(number, len);
        fs::write(&source, &new).unwrap();
        let old = random
            .chance(40)
            .then(|| numbered(number + 100, random.below(5000) as usize));
        if let Some(old) = &old {
            fs::write(&target, old).unwrap();
        }
        files.push((source, target, new, old));
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "mac::ops::model_tests::killed_process"])
        .env(KILLED_DIR, &d)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !d.join("started").exists() {
        assert!(start.elapsed() < PATIENCE, "does not start");
        std::thread::sleep(Duration::from_millis(1));
    }
    // One of the large files that are new is on its way, under whatever name.
    let news: Vec<_> = files
        .iter()
        .filter(|f| f.3.is_none() && f.2.len() >= 1 << 20)
        .map(|f| &f.1)
        .collect();
    let busy = |path: &&PathBuf| {
        path.exists()
            || names_in(path.parent().unwrap())
                .iter()
                .any(|n| n.starts_with('~'))
    };
    while !news.iter().any(busy) && start.elapsed() < Duration::from_millis(500) {}
    std::thread::sleep(Duration::from_micros(random.below(12_000)));
    child.kill().unwrap();
    child.wait().unwrap();

    for (source, target, new, old) in &files {
        let what = format!("seed {seed}: moving {moving} {}", target.display());
        let (from, to) = (fs::read(source).ok(), fs::read(target).ok());
        let arrived = to.as_ref() == Some(new);
        assert!(
            from.as_ref() == Some(new) || (moving && arrived),
            "{what}: lost"
        );
        if let Some(old) = old {
            assert!(
                arrived || to.as_ref() == Some(old),
                "{what}: old version damaged"
            );
        } else if new.len() >= 1 << 20 {
            assert!(arrived || to.is_none(), "{what}: incomplete");
        }
    }
    ["dst/one", "dst/two", "dst/two/three"]
        .iter()
        .filter(|n| d.join(n).exists())
        .any(|n| names_in(&d.join(n)).iter().any(|n| n.starts_with('~')))
}

#[test]
fn killing_the_process_does_not_cost_anything() {
    let hits = seeds(0..16).filter(|&seed| killed_round(seed)).count();
    println!("ended {hits} times in the middle of a large file");
}
