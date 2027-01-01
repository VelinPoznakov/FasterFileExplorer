//! Real volumes: disk images of every kind that people have, mounted inside a temporary folder. Also the only place where
//! something really goes to the Trash, which on such a volume is on the volume itself and disappears with it.
use super::safety_tests::interfering;
use super::tests::*;
use super::*;
use fx_core::ops::Resolution;
use std::fs;
use std::process::{Command, Output};

const KINDS: [&str; 5] = [
    "APFS",
    "Case-sensitive APFS",
    "HFS+",
    "ExFAT",
    "MS-DOS FAT32",
];

/// Mounts one at a time: the system does not like several at once.
static HDIUTIL: Mutex<()> = Mutex::new(());

fn hdiutil(args: &[&OsStr]) -> Output {
    let _one = HDIUTIL.lock();
    let mut result = None;
    for _ in 0..5 {
        let output = Command::new("/usr/bin/hdiutil").args(args).output();
        let output = output.unwrap();
        if output.status.success() {
            return output;
        }
        result = Some(output);
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    result.unwrap()
}

struct Image {
    dir: tempfile::TempDir,
    mounted: PathBuf,
}

impl Image {
    fn new(kind: &str, megabytes: u32) -> Self {
        let (dir, path) = temp();
        fs::create_dir(path.join("volume")).unwrap();
        let image = Self {
            dir,
            mounted: path.join("volume"),
        };
        let size = format!("{megabytes}m");
        let file = image.file();
        let args = ["create", "-size", &size, "-fs", kind, "-volname", "FXTEST"];
        let mut args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        args.push(file.as_os_str());
        let output = hdiutil(&args);
        assert!(output.status.success(), "{kind}: {output:?}");
        image.attach(&[]);
        image
    }
    fn file(&self) -> PathBuf {
        self.dir.path().join("image.dmg")
    }
    fn attach(&self, more: &[&str]) {
        let file = self.file();
        let mut args: Vec<&OsStr> = ["attach", "-nobrowse", "-noautoopen", "-mountpoint"]
            .iter()
            .map(OsStr::new)
            .collect();
        args.push(self.mounted.as_os_str());
        args.extend(more.iter().map(OsStr::new));
        args.push(file.as_os_str());
        let output = hdiutil(&args);
        assert!(output.status.success(), "{output:?}");
        // Nothing may be written next to it by mistake.
        let around = facts(&self.mounted).device;
        assert_ne!(around, facts(self.dir.path()).device, "not mounted");
    }
    fn detach(&self) {
        hdiutil(&[
            "detach".as_ref(),
            self.mounted.as_os_str(),
            "-force".as_ref(),
        ]);
    }
    fn at(&self, name: &str) -> PathBuf {
        self.mounted.join(name)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Without the files in which the system keeps what the volume cannot store.
fn list(path: &Path) -> Vec<String> {
    let mut all = super::tests::list(path);
    all.retain(|l| {
        !l.rsplit_once(": ")
            .unwrap()
            .0
            .split('/')
            .any(|n| n.starts_with("._"))
    });
    all
}

fn failed(outcome: &OpOutcome, text: &str) -> bool {
    outcome.errors.iter().any(|e| e.message.contains(text))
}

#[test]
fn there_and_back_on_every_kind_of_volume() {
    for kind in KINDS {
        let image = Image::new(kind, 60);
        let (_t, d) = temp();
        let has_links = !kind.contains("FAT");
        write(&d.join("tree/a.txt"), "a");
        write(&d.join("tree/empty"), "");
        write(&d.join("tree/also empty"), "");
        write(&d.join("tree/sub/b.txt"), "b");
        fs::create_dir(d.join("tree/nothing")).unwrap();
        fs::write(d.join("tree/large"), vec![7u8; 5 << 20]).unwrap();
        if has_links {
            std::os::unix::fs::symlink("a.txt", d.join("tree/link")).unwrap();
            // Two names of one file, of which each has to arrive and to go.
            fs::hard_link(d.join("tree/a.txt"), d.join("tree/same")).unwrap();
        }
        set_attribute(&d.join("tree/a.txt"), "org.example.note", b"note");
        age(&d.join("tree/sub/b.txt"));
        let time = facts(&d.join("tree/sub/b.txt")).modified;
        let before = list(&d.join("tree"));

        let outcome = run(copy(&[&d.join("tree")], &image.mounted));
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert_eq!(list(&image.at("tree")), before, "{kind}");
        let note = attribute(&image.at("tree/a.txt"), "org.example.note");
        assert_eq!(note.as_deref(), Some(&b"note"[..]), "{kind}");
        // FAT stores every other second.
        let new_time = facts(&image.at("tree/sub/b.txt")).modified;
        assert!((new_time.seconds - time.seconds).abs() <= 2, "{kind}");

        // Within the volume.
        fs::create_dir(image.at("dir")).unwrap();
        fine(moving(&[&image.at("tree")], &image.at("dir")));
        assert_eq!(list(&image.at("dir/tree")), before, "{kind}");
        fine(renaming(&image.at("dir/tree/a.txt"), "A.txt"));
        let has = names(&image.at("dir/tree"));
        assert!(has.contains(&"A.txt".into()) && !has.contains(&"a.txt".into()));
        fine(renaming(&image.at("dir/tree/A.txt"), "a.txt"));
        let taken = run(renaming(&image.at("dir/tree/a.txt"), "empty"));
        assert!(failed(&taken, disk::EXISTS), "{kind}: {taken:?}");
        let taken = run(renaming(&image.at("dir/tree/sub"), "nothing"));
        assert!(failed(&taken, disk::EXISTS), "{kind}: {taken:?}");
        assert_eq!(list(&image.at("dir/tree")), before, "{kind}");

        // Collisions, also with something that has changed since the question.
        write(&d.join("x/file"), "new");
        write(&image.at("file"), "old");
        let request = copy(&[&d.join("x/file")], &image.mounted);
        let outcome = answered(request.clone(), Knobs::default(), |_| Resolution::KeepBoth);
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert_eq!(text(&image.at("file (2)")), "new", "{kind}");
        let target = image.at("file");
        let changing = interfering(Knobs::default(), Moment::Placing, "", move || {
            if text(&target) == "old" {
                fs::write(&target, "precious").unwrap();
            }
            None
        });
        let mut asked = 0;
        let outcome = answered(request.clone(), changing, |_| {
            asked += 1;
            if asked == 1 {
                Resolution::Replace
            } else {
                Resolution::Skip
            }
        });
        assert!(
            outcome.errors.is_empty() && asked == 2,
            "{kind}: {outcome:?}"
        );
        assert_eq!(text(&image.at("file")), "precious", "{kind}");
        let outcome = answered(request, Knobs::default(), |_| Resolution::Replace);
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert_eq!(text(&image.at("file")), "new", "{kind}");
        // The same within the volume, where the original itself takes the place.
        write(&image.at("y/file"), "newer");
        let request = moving(&[&image.at("y/file")], &image.mounted);
        let outcome = answered(request, Knobs::default(), |_| Resolution::Replace);
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert_eq!(text(&image.at("file")), "newer", "{kind}");
        assert!(names(&image.at("y")).is_empty(), "{kind}");

        // Back again, as a real move to another volume, and undone.
        fs::create_dir(d.join("back")).unwrap();
        let outcome = run(moving(&[&image.at("dir/tree")], &d.join("back")));
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert_eq!(list(&d.join("back/tree")), before, "{kind}");
        let note = attribute(&d.join("back/tree/a.txt"), "org.example.note");
        assert_eq!(note.as_deref(), Some(&b"note"[..]), "{kind}");
        assert!(list(&image.at("dir")).is_empty(), "{kind}");
        let undo = fx_core::undo::invert(&outcome).unwrap();
        let outcome = run(undo);
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert_eq!(list(&image.at("dir/tree")), before, "{kind}");
        assert!(names(&d.join("back")).is_empty());

        let made = OpRequest::CreateFolder {
            parent: image.at("dir"),
            name: "tree".into(),
        };
        fine(made);
        assert!(image.at("dir/tree (2)").is_dir(), "{kind}");
        let outcome = run(delete(&[&image.at("dir")]));
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert!(!image.at("dir").exists(), "{kind}");
        let left = names(&image.mounted);
        assert!(!left.iter().any(|n| n.starts_with('~')), "{kind}: {left:?}");
    }
}

#[test]
fn random_transfers_between_volumes() {
    for (number, kind) in KINDS.into_iter().enumerate() {
        let image = Image::new(kind, 60);
        for seed in 0..24 {
            let (_t, d) = temp();
            let (here, there) = (d.join("here"), image.at(&format!("{seed}")));
            fs::create_dir(&there).unwrap();
            let seed = 1000 * (number as u64 + 1) + seed;
            match seed % 3 {
                0 => super::model_tests::round(seed, &here, &there.join("dst")),
                1 => super::model_tests::round(seed, &there.join("src"), &here),
                _ => super::model_tests::round(seed, &there.join("src"), &there.join("dst")),
            }
        }
    }
}

/// What the volumes say about themselves is what the engine relies on.
#[test]
fn only_apples_own_volumes_exchange_names() {
    for kind in KINDS {
        let image = Image::new(kind, 60);
        let dir = Dir::open(&image.mounted).unwrap();
        let volume = dir.volume().unwrap();
        println!("{kind}: {volume:?}");
        if volume.swaps {
            write(&image.at("a"), "a");
            write(&image.at("b"), "b");
            let names: [&OsStr; 2] = ["a".as_ref(), "b".as_ref()];
            dir.rename(names[0], &dir, names[1], How::Swap).unwrap();
            assert_eq!(text(&image.at("a")), "b", "{kind}");
            assert_eq!(text(&image.at("b")), "a", "{kind}");
        }
        if volume.exclusive_renames {
            write(&image.at("c"), "c");
            write(&image.at("d"), "d");
            let result = dir.rename("c".as_ref(), &dir, "d".as_ref(), How::New);
            assert_eq!(result, Err(Trouble::Exists), "{kind}");
            assert_eq!(text(&image.at("d")), "d", "{kind}");
        }
        assert!(!kind.contains("APFS") || volume.swaps && volume.exclusive_renames);
    }
}

/// Where case matters, two such names are two items.
#[test]
fn names_that_differ_only_in_case_on_a_volume_that_tells_them_apart() {
    let image = Image::new("Case-sensitive APFS", 40);
    write(&image.at("src/a.txt"), "small");
    write(&image.at("src/A.txt"), "LARGE");
    let taken = run(renaming(&image.at("src/a.txt"), "A.txt"));
    assert!(failed(&taken, disk::EXISTS), "{taken:?}");
    // To a volume that does not tell them apart.
    let (_t, d) = temp();
    let sources = [image.at("src/a.txt"), image.at("src/A.txt")];
    let request = moving(&[&sources[0], &sources[1]], &d);
    let outcome = answered(request, Knobs::default(), |_| Resolution::Skip);
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert_eq!(names(&d).len(), 1);
    assert_eq!(names(&image.at("src")).len(), 1);
    // The same inside of a folder.
    write(&image.at("dir/b.txt"), "small");
    write(&image.at("dir/B.txt"), "LARGE");
    let request = moving(&[&image.at("dir")], &d);
    let outcome = answered(request, Knobs::default(), |_| Resolution::KeepBoth);
    let mut all: Vec<String> = names(&d.join("dir"))
        .iter()
        .map(|n| text(&d.join("dir").join(n)))
        .collect();
    all.sort();
    assert_eq!(all, ["LARGE", "small"], "{outcome:?}");
}

/// In a folder that is deleted, copied or moved, another volume can hang.
#[test]
fn other_volumes_in_a_folder_are_left_alone() {
    let image = Image::new("APFS", 40);
    write(&image.at("precious.txt"), "precious");
    let around = image.dir.path().canonicalize().unwrap();
    let intact = || assert_eq!(text(&image.at("precious.txt")), "precious");
    // The folder in which it hangs, without the image itself.
    let (_t, d) = temp();
    for (request, whole) in [
        (delete(&[&image.mounted]), true),
        (moving(&[&image.mounted], &d), true),
        (renaming(&image.mounted, "x"), true),
        (copy(&[&around], &d), false),
        (moving(&[&around], &d), false),
    ] {
        let knobs = if whole { Knobs::default() } else { far() };
        let outcome = run_with(request.clone(), knobs);
        let expected = if whole { WHOLE_DRIVE } else { "another drive" };
        assert!(failed(&outcome, expected), "{request:?}: {outcome:?}");
        intact();
        assert!(image.file().exists());
    }
    let inside = around.join("inside");
    write(&inside.join("a.txt"), "a");
    image.detach();
    fs::create_dir(inside.join("volume")).unwrap();
    fs::remove_dir(&image.mounted).unwrap();
    let image = Image {
        mounted: inside.join("volume"),
        dir: image.dir_only(),
    };
    image.attach(&[]);
    let outcome = run(delete(&[&inside]));
    assert!(failed(&outcome, "another drive"), "{outcome:?}");
    assert!(outcome.records.is_empty());
    assert_eq!(text(&image.at("precious.txt")), "precious");
}

impl Image {
    /// The files, without detaching. The volume has to be detached already.
    fn dir_only(self) -> tempfile::TempDir {
        let mut this = std::mem::ManuallyDrop::new(self);
        let empty = tempfile::tempdir().unwrap();
        std::mem::replace(&mut this.dir, empty)
    }
}

#[test]
fn a_volume_that_can_only_be_read() {
    let image = Image::new("HFS+", 40);
    write(&image.at("dir/a.txt"), "a");
    image.detach();
    image.attach(&["-readonly"]);
    let (_t, d) = temp();
    write(&d.join("x.txt"), "x");
    let outcome = run(moving(&[&image.at("dir")], &d));
    assert_eq!(text(&d.join("dir/a.txt")), "a", "{outcome:?}");
    assert!(matches!(&outcome.records[..], [OpRecord::Copied { .. }]));
    assert!(failed(&outcome, "only be read"), "{outcome:?}");
    for request in [
        delete(&[&image.at("dir")]),
        renaming(&image.at("dir"), "x"),
        copy(&[&d.join("x.txt")], &image.mounted),
        moving(&[&d.join("x.txt")], &image.mounted),
    ] {
        let outcome = run(request);
        assert!(outcome.records.is_empty(), "{outcome:?}");
        assert!(failed(&outcome, "only be read"), "{outcome:?}");
    }
    assert_eq!(text(&image.at("dir/a.txt")), "a");
    assert_eq!(text(&d.join("x.txt")), "x");
}

#[test]
fn a_volume_that_is_full() {
    for kind in ["APFS", "ExFAT"] {
        let image = Image::new(kind, 40);
        let (_t, d) = temp();
        fs::write(d.join("large"), vec![7u8; 60 << 20]).unwrap();
        for request in [copy, moving] {
            let outcome = run(request(&[&d.join("large")], &image.mounted));
            assert!(failed(&outcome, "not enough space"), "{kind}: {outcome:?}");
        }
        // It fills up in the middle.
        fs::write(d.join("medium"), vec![7u8; 20 << 20]).unwrap();
        write(&d.join("small"), "small");
        let filler = image.at("filler");
        let knobs = interfering(Knobs::default(), Moment::Planned, "", move || {
            let _ = fs::write(&filler, vec![1u8; 25 << 20]);
            None
        });
        let request = moving(&[&d.join("small"), &d.join("medium")], &image.mounted);
        let outcome = run_with(request, knobs);
        assert!(failed(&outcome, "is full"), "{kind}: {outcome:?}");
        assert_eq!(text(&d.join("small")), "small");
        assert_eq!(fs::metadata(d.join("medium")).unwrap().len(), 20 << 20);
        let there = names(&image.mounted);
        assert!(
            !there.iter().any(|n| n == "medium" || n.starts_with('~')),
            "{kind}: {there:?}"
        );
    }
}

#[test]
fn a_file_that_is_too_large_for_the_volume() {
    let image = Image::new("MS-DOS FAT32", 60);
    let (_t, d) = temp();
    let file = fs::File::create(d.join("large")).unwrap();
    file.set_len(5 << 30).unwrap();
    let outcome = run(moving(&[&d.join("large")], &image.mounted));
    assert!(failed(&outcome, "FAT32"), "{outcome:?}");
    assert!(d.join("large").exists() && !image.at("large").exists());
}

/// Where the system keeps tags and resource forks in a file `._name`, that file is part of the other one. People who have
/// hidden files shown select both.
#[test]
fn additional_data_on_volumes_that_cannot_store_it() {
    const NOTE: &str = "org.example.note";
    for kind in ["ExFAT", "MS-DOS FAT32"] {
        let image = Image::new(kind, 60);
        let (_t, d) = temp();
        let file = image.at("src/a.txt");
        write(&file, "a");
        set_attribute(&file, NOTE, b"note");
        let hidden = image.at("src/._a.txt");
        assert!(hidden.exists(), "{kind}");
        let data = fs::read(&hidden).unwrap();
        fs::create_dir(image.at("dst")).unwrap();
        let outcome = run(moving(&[&hidden, &file], &image.at("dst")));
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        let note = attribute(&image.at("dst/a.txt"), NOTE);
        assert_eq!(note.as_deref(), Some(&b"note"[..]), "{kind}: moved");

        // Such a file on a Mac's own volume is one like any other, for example from an archive.
        write(&d.join("tree/a.txt"), "a");
        fs::write(d.join("tree/._a.txt"), &data).unwrap();
        age(&d.join("tree/._a.txt"));
        let request = copy(&[&d.join("tree")], &image.mounted);
        let outcome = answered(request, Knobs::default(), |_| Resolution::Replace);
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        let there = names(&image.at("tree"));
        assert!(there.contains(&"._a.txt".into()), "{kind}: {there:?}");
        let note = attribute(&image.at("tree/a.txt"), NOTE);
        assert_eq!(note.as_deref(), Some(&b"note"[..]), "{kind}: copied");
        let request = moving(&[&d.join("tree")], &image.at("dst"));
        let outcome = answered(request, Knobs::default(), |_| Resolution::Replace);
        assert!(outcome.errors.is_empty(), "{kind}: {outcome:?}");
        assert!(!d.join("tree").exists());
    }
}

/// Whether what arrives there is on the disk for certain is not known, because only the destination itself is asked.
#[test]
fn another_volume_in_the_folder_that_is_merged_into() {
    let image = Image::new("APFS", 40);
    let dst = image.dir.path().canonicalize().unwrap();
    let (_t, d) = temp();
    write(&d.join("volume/a.txt"), "a");
    let outcome = run_with(moving(&[&d.join("volume")], &dst), far());
    assert!(failed(&outcome, "another drive"), "{outcome:?}");
    assert_eq!(text(&d.join("volume/a.txt")), "a");
    assert!(!image.at("a.txt").exists());
}

/// The Trash of such a volume is on the volume. Should the system decide otherwise, what we have put there is taken out of
/// it again before the test fails.
#[test]
fn to_the_trash_and_back() {
    for kind in ["APFS", "HFS+", "ExFAT"] {
        let image = Image::new(kind, 60);
        write(&image.at("fx test.txt"), "a");
        write(&image.at("fx test dir/b.txt"), "b");
        let mut paths = vec![image.at("fx test.txt"), image.at("fx test dir")];
        // Of a link, only the link itself goes.
        write(&image.at("kept/c.txt"), "c");
        if kind != "ExFAT" {
            for (link, target) in [("fx to dir", "kept"), ("fx to file", "kept/c.txt")] {
                std::os::unix::fs::symlink(image.at(target), image.at(link)).unwrap();
                paths.push(image.at(link));
            }
        }
        let request = OpRequest::Delete {
            paths: paths.clone(),
            permanent: false,
        };
        let outcome = run(request);
        println!("{kind}: {outcome:?}");
        let mut items = Vec::new();
        for record in &outcome.records {
            let OpRecord::Recycled { original, physical } = record else {
                panic!("{kind}: {record:?}");
            };
            items.push((physical.clone(), original.clone()));
        }
        let elsewhere = items.iter().any(|(p, _)| !p.starts_with(&image.mounted));
        // Something is either in the Trash or still where it was.
        for path in &paths {
            let trashed = items.iter().any(|(_, original)| original == path);
            let is_there = fs::symlink_metadata(path).is_ok();
            assert_ne!(trashed, is_there, "{kind}: {outcome:?}");
        }
        assert_eq!(text(&image.at("kept/c.txt")), "c", "{kind}");
        let back = run(OpRequest::Restore { items });
        assert!(back.errors.is_empty(), "{kind}: {back:?}");
        assert_eq!(text(&image.at("fx test.txt")), "a", "{kind}");
        assert_eq!(text(&image.at("fx test dir/b.txt")), "b", "{kind}");
        assert!(!elsewhere, "{kind}: in another Trash: {outcome:?}");
        assert_eq!(outcome.records.len(), paths.len(), "{kind}: {outcome:?}");
    }
}

/// Only disk images of our own: nothing that belongs to the person whose Mac this is.
#[test]
fn drives_can_be_ejected() {
    for kind in ["APFS", "ExFAT"] {
        // The system may keep the device while the computer is very busy, which people are told then. But not every time.
        assert!((0..3).any(|_| is_let_go(kind)), "{kind}");
    }
}

/// Whether the device was let go of. What is said about it has to be true in any case, and nothing may get lost.
fn is_let_go(kind: &str) -> bool {
    use crate::mac::launch::eject;
    let image = Image::new(kind, 40);
    write(&image.at("a.txt"), "a");
    assert!(is_attached(&image.file()));
    // Not while somebody uses it, and then nothing happens to it.
    let open = fs::File::open(image.at("a.txt")).unwrap();
    let error = eject(&image.mounted).unwrap_err();
    assert!(error.contains("in use"), "{kind}: {error}");
    assert_eq!(text(&image.at("a.txt")), "a", "{kind}: {error}");
    drop(open);
    let start = std::time::Instant::now();
    let result = eject_patiently(&image.mounted);
    let took = start.elapsed();
    assert!(!image.at("a.txt").exists(), "{kind}: {result:?}");
    let is_let_go = match &result {
        Ok(()) => true,
        Err(e) if e.contains("has not let go") => false,
        Err(e) => panic!("{kind}: {e}"),
    };
    // The list of images is another one than that of the devices. It was up to 15 seconds behind on a busy computer.
    let start = std::time::Instant::now();
    while is_let_go && is_attached(&image.file()) && start.elapsed().as_secs() < 90 {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    println!(
        "EJECT {kind} {result:?} after {took:?}, list {:?}",
        start.elapsed()
    );
    if is_let_go {
        // The whole device, and nothing was lost.
        assert!(!is_attached(&image.file()), "{kind}: still in the list");
        image.attach(&[]);
        assert_eq!(text(&image.at("a.txt")), "a", "{kind}");
    }
    is_let_go
}

fn is_attached(file: &Path) -> bool {
    let all = hdiutil(&["info".as_ref()]);
    String::from_utf8_lossy(&all.stdout).contains(file.to_str().unwrap())
}

/// The system itself may still be looking at a new volume.
fn eject_patiently(root: &Path) -> Result<(), String> {
    let mut result = crate::mac::launch::eject(root);
    for _ in 0..15 {
        if !matches!(&result, Err(e) if e.contains("in use")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
        result = crate::mac::launch::eject(root);
    }
    result
}

/// The plain content of a small volume.
fn raw_volume(kind: &str, name: &str) -> Vec<u8> {
    let (_t, d) = temp();
    let (image, raw) = (d.join("one.dmg"), d.join("one.cdr"));
    let args = ["create", "-size", "24m", "-layout", "NONE", "-fs", kind];
    let mut create: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    create.extend(["-volname".as_ref(), OsStr::new(name), image.as_os_str()]);
    let convert = [
        "convert".as_ref(),
        image.as_os_str(),
        "-format".as_ref(),
        "UDTO".as_ref(),
        "-o".as_ref(),
        raw.as_os_str(),
    ];
    for args in [&create[..], &convert] {
        let output = hdiutil(args);
        assert!(output.status.success(), "{kind}: {output:?}");
    }
    fs::read(raw).unwrap()
}

/// A disk with two partitions. Put together by hand: no tool that divides disks is let loose on the Mac of somebody.
#[test]
fn other_volumes_of_the_device_stay_open() {
    const SECTOR: usize = 512;
    const START: usize = 2048;
    let mut disk = vec![0; START * SECTOR];
    for (n, kind, name, id) in [(0, "ExFAT", "FXONE", 0x07), (1, "HFS+", "FXTWO", 0xAF)] {
        let volume = raw_volume(kind, name);
        let (start, count) = (disk.len() / SECTOR, volume.len() / SECTOR);
        let entry = &mut disk[446 + n * 16..][..16];
        entry[4] = id;
        entry[8..12].copy_from_slice(&u32::try_from(start).unwrap().to_le_bytes());
        entry[12..].copy_from_slice(&u32::try_from(count).unwrap().to_le_bytes());
        disk.extend(volume);
    }
    disk[510..512].copy_from_slice(&[0x55, 0xAA]);
    let (_t, d) = temp();
    let file = d.join("two.img");
    fs::write(&file, disk).unwrap();
    let args = [
        "attach",
        "-imagekey",
        "diskimage-class=CRawDiskImage",
        "-nobrowse",
        "-noautoopen",
        "-mountroot",
    ];
    let mut args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    args.extend([d.as_os_str(), file.as_os_str()]);
    let output = hdiutil(&args);
    let [first, second] = ["FXONE", "FXTWO"].map(|name| d.join(name));
    let written = fs::write(second.join("b.txt"), "b");
    let one = eject_patiently(&first);
    let content = fs::read_to_string(second.join("b.txt"));
    let first_is_open = crate::mac::places::mount(&first).is_some();
    let both = eject_patiently(&second);
    let attached = is_attached(&file);
    // Takes the whole image along, if it is still there.
    for volume in [&first, &second] {
        hdiutil(&["detach".as_ref(), volume.as_os_str(), "-force".as_ref()]);
    }
    assert!(output.status.success() && written.is_ok(), "{output:?}");
    assert!(
        one.as_ref().is_err_and(|e| e.contains("do not unplug")),
        "{one:?}"
    );
    assert!(!first_is_open);
    assert_eq!(content.unwrap(), "b");
    assert_eq!(both, Ok(()));
    assert!(!attached);
}

/// Another volume in the place of the Trash is not the Trash.
#[test]
fn a_volume_in_the_place_of_the_trash_is_refused() {
    let image = Image::new("APFS", 20);
    write(&image.at("precious.txt"), "a");
    let number = facts(&image.at("precious.txt")).inode;
    image.detach();
    let (_t, home) = temp();
    let at = home.join(".Trash");
    fs::create_dir(&at).unwrap();
    let args = ["attach", "-nobrowse", "-noautoopen", "-mountpoint"];
    let mut args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let file = image.file();
    args.extend([at.as_os_str(), file.as_os_str()]);
    let output = hdiutil(&args);
    let looked_at = super::emptying::list(&home, &fx_core::CancelToken::new());
    let mut seen = fx_core::ops::TrashTimes::new();
    if let Ok(facts) = fs::metadata(at.join("precious.txt")) {
        use std::os::unix::fs::MetadataExt;
        seen.insert(number, (facts.ctime(), facts.ctime_nsec()));
    }
    let knobs = Knobs {
        home: Some(home.clone()),
        ..Knobs::default()
    };
    let request = OpRequest::EmptyTrash {
        items: vec![fx_core::ops::TrashItem {
            path: at.join("precious.txt"),
            number,
        }],
        seen: seen.into(),
    };
    let outcome = run_with(request, knobs);
    let content = fs::read_to_string(at.join("precious.txt"));
    hdiutil(&["detach".as_ref(), at.as_os_str(), "-force".as_ref()]);
    assert!(output.status.success(), "{output:?}");
    assert!(looked_at.is_err(), "{looked_at:?}");
    assert_eq!(content.unwrap(), "a", "{outcome:?}");
    assert_eq!(outcome.errors.len(), 1, "{outcome:?}");
}

/// A volume that hangs in the Trash is not a part of it.
#[test]
fn other_volumes_in_the_trash_are_left_alone() {
    let image = Image::new("APFS", 20);
    write(&image.at("precious.txt"), "a");
    let (_t, home) = temp();
    let folder = home.join(".Trash/folder");
    write(&folder.join("volume/x"), "x");
    let cancel = fx_core::CancelToken::new();
    let before = super::emptying::list(&home, &cancel).unwrap();
    fs::remove_file(folder.join("volume/x")).unwrap();
    image.detach();
    let at = folder.join("volume");
    let args = ["attach", "-nobrowse", "-noautoopen", "-mountpoint"];
    let mut args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let file = image.file();
    args.extend([at.as_os_str(), file.as_os_str()]);
    assert!(hdiutil(&args).status.success());
    let looked_at = super::emptying::list(&home, &cancel);
    let knobs = Knobs {
        home: Some(home.clone()),
        ..Knobs::default()
    };
    let request = OpRequest::EmptyTrash {
        items: before.items,
        // Only the volume itself can stop it.
        seen: super::emptying_tests::seen_everywhere(&home),
    };
    let outcome = run_with(request, knobs);
    let content = fs::read_to_string(at.join("precious.txt"));
    hdiutil(&["detach".as_ref(), at.as_os_str(), "-force".as_ref()]);
    assert!(looked_at.is_err(), "{looked_at:?}");
    assert_eq!(content.unwrap(), "a", "{outcome:?}");
    assert!(
        !outcome.errors.is_empty() && outcome.records.is_empty(),
        "{outcome:?}"
    );
}
