//! What is special about macOS, and the exchange with the programs of the system.
use super::*;
use crate::archive::apple_double::{self, QUARANTINE};
use std::ffi::CStr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink};
use std::process::Command;

const MARK: &[u8] = b"0083;5f000000;Safari;01234567-89AB-CDEF-0123-456789ABCDEF";
const TAGS: &CStr = c"com.apple.metadata:_kMDItemUserTags";
const FORK: &CStr = c"com.apple.ResourceFork";

pub fn run(program: &str, args: &[&str], path: &Path) {
    let mut command = Command::new(program);
    let out = command.args(args).arg(path).output().unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
}

pub fn chmod(mode: &str, path: &Path) {
    run("chmod", &[mode], path);
}

/// Run a program in this folder.
fn run_in(dir: &Path, program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    let out = command.args(args).current_dir(dir).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
    text
}

fn set(path: &Path, name: &CStr, value: &[u8]) {
    apple_double::set(&File::open(path).unwrap(), name, value).unwrap();
}

fn get(path: &Path, name: &CStr) -> Option<Vec<u8>> {
    apple_double::get(&File::open(path).unwrap(), name).unwrap()
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

/// An archive as made on Unix. The first part of an item is type and rights.
fn unix_zip(path: &Path, items: &[(u32, &str, &[u8])]) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    for (mode, name, data) in items {
        let options = SimpleFileOptions::DEFAULT
            .system(System::Unix)
            .external_attributes(mode << 16);
        zip.start_file(*name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

/// The content of an AppleDouble file for something with these attributes.
fn packed(t: &TempDir, attributes: &[(&CStr, &[u8])]) -> Vec<u8> {
    let file = tempfile::Builder::new().tempfile_in(t.path()).unwrap();
    for (name, value) in attributes {
        apple_double::set(file.as_file(), name, value).unwrap();
    }
    apple_double::read(file.as_file()).unwrap().unwrap()
}

/// A disk of its own, for what depends on the file system.
struct Disk {
    root: PathBuf,
    _image: TempDir,
}

impl Disk {
    fn new(kind: &str, megabytes: u32) -> Self {
        let image = tempfile::tempdir().unwrap();
        let (file, root) = (image.path().join("disk.dmg"), image.path().join("disk"));
        fs::create_dir(&root).unwrap();
        let size = format!("{megabytes}m");
        let create = ["create", "-quiet", "-size", &size, "-fs", kind];
        run(
            "hdiutil",
            &[&create[..], &["-volname", "TEST"]].concat(),
            &file,
        );
        let at = root.to_str().unwrap();
        let attach = ["attach", "-quiet", "-nobrowse", "-mountpoint", at];
        run("hdiutil", &attach, &file);
        Self {
            root,
            _image: image,
        }
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let mut detach = Command::new("hdiutil");
        let _ = detach
            .args(["detach", "-quiet", "-force"])
            .arg(&self.root)
            .status();
    }
}

#[test]
fn everything_from_a_downloaded_archive_is_marked() {
    let t = tempfile::tempdir().unwrap();
    // The archive claims to be harmless.
    let claim = packed(&t, &[(TAGS, b"tag")]);
    let mut hostile = claim.clone();
    let at = hostile
        .windows(TAGS.count_bytes())
        .position(|w| w == TAGS.to_bytes())
        .unwrap();
    // Of the same length: a name that would clear the mark.
    let name = QUARANTINE.to_bytes_with_nul();
    hostile[at - 1] = name.len() as u8;
    hostile[at..at + name.len()].copy_from_slice(name);
    let big = noise(2 << 20);
    let zip = t.path().join("a.zip");
    unix_zip(
        &zip,
        &[
            (0o100_755, "App.app/Contents/MacOS/run", b"#!/bin/sh\n"),
            (0o100_644, "App.app/Contents/big", &big),
            (0o040_755, "empty/", b""),
            (0o100_755, "tool", b"#!/bin/sh\n"),
            (0o100_644, "__MACOSX/._tool", &hostile),
        ],
    );
    let all = [
        "App.app",
        "App.app/Contents",
        "App.app/Contents/MacOS",
        "App.app/Contents/MacOS/run",
        "App.app/Contents/big",
        "empty",
        "tool",
    ];
    for marked in [false, true] {
        if marked {
            set(&zip, QUARANTINE, MARK);
        }
        let expected = marked.then(|| get(&zip, QUARANTINE).unwrap());
        let dest = t.path().join(format!("dest {marked}"));
        fs::create_dir(&dest).unwrap();
        let out = extract(&zip, &dest, None);
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(keys(&dest), all);
        for item in all {
            assert_eq!(get(&dest.join(item), QUARANTINE), expected, "{item}");
        }
        assert_eq!(get(&dest, QUARANTINE), None);
    }
}

/// macOS notes in the mark that the user agreed to open the archive. It would then run what is in it without asking.
#[test]
fn approving_an_archive_does_not_approve_its_content() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    unix_zip(&zip, &[(0o100_755, "App.app/run", b"#!/bin/sh\n")]);
    set(&zip, QUARANTINE, &[b"00c3", &MARK[4..]].concat());
    assert!(get(&zip, QUARANTINE).unwrap().starts_with(b"00c3"));
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    for item in ["App.app", "App.app/run"] {
        assert_eq!(get(&dest.join(item), QUARANTINE).unwrap(), MARK, "{item}");
    }
}

/// Compressed in memory, and directly into the archive.
#[test]
fn files_that_change_while_they_are_compressed_are_left_out_and_reported() {
    let t = tempfile::tempdir().unwrap();
    let (src, other) = (t.path().join("src"), t.path().join("other"));
    fs::write(&other, noise(5 << 20)).unwrap();
    let changes: [fn(&File); 3] = [
        |f| f.set_len(300_000).unwrap(),
        |f| f.set_len(20 << 20).unwrap(),
        |f| std::os::unix::fs::FileExt::write_all_at(f, b"new", 2 << 20).unwrap(),
    ];
    for (size, sources) in [
        (3 << 20, vec![src.clone()]),
        (10 << 20, vec![src.clone(), other.clone()]),
    ] {
        for (i, change) in changes.into_iter().enumerate() {
            fs::write(&src, noise(size)).unwrap();
            let zip = t.path().join(format!("{size} {i}.zip"));
            let path = src.clone();
            let wake = in_the_middle(move || {
                change(&fs::OpenOptions::new().write(true).open(&path).unwrap());
            });
            let out = finish(&start_compress(sources.clone(), zip.clone(), wake));
            assert_eq!(out.errors[0].path, src, "{size} {i}: {out:?}");
            assert!(out.errors[0].message.contains("changed"), "{out:?}");
            if sources.len() > 1 {
                assert_eq!(out.errors.len(), 1, "{out:?}");
                assert_eq!(listed(&zip, ""), ["other"]);
                run_in(t.path(), "/usr/bin/unzip", &["-tq", zip.to_str().unwrap()]);
            } else {
                assert!(!zip.exists(), "nothing is left to compress");
            }
        }
    }
}

#[test]
fn rights_are_kept_but_never_lent() {
    let t = tempfile::tempdir().unwrap();
    let zip = t.path().join("a.zip");
    let given = [
        (0o755, 0o755),
        (0o644, 0o644),
        (0o4755, 0o755),
        (0o2755, 0o755),
        (0o7777, 0o777),
        // The user has to be able to get at it.
        (0o000, 0o600),
        (0o444, 0o644),
        (0o070, 0o670),
    ];
    let names: Vec<_> = given.iter().map(|g| format!("d/{:o}", g.0)).collect();
    let mut items: Vec<(u32, &str, &[u8])> = vec![(0o041_777, "d/", b""), (0o040_500, "r/", b"")];
    for (name, (mode, _)) in names.iter().zip(given) {
        items.push((0o100_000 | mode, name, b"x"));
    }
    items.push((0o100_600, "r/x", b"x"));
    unix_zip(&zip, &items);
    // What the user does not want to give to others.
    let everything = t.path().join("everything");
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o777);
    options.open(&everything).unwrap();
    let mask = mode(&everything);
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    for (name, (_, expected)) in names.iter().zip(given) {
        assert_eq!(mode(&dest.join(name)), expected & mask, "{name}");
    }
    assert_eq!(mode(&dest.join("d")), 0o777 & mask);
    assert_eq!(mode(&dest.join("r")), 0o700 & mask);
    // From Windows: nothing is known.
    let zip = zip_in(&t, &[("file", b""), ("dir/", b"")]);
    let dest = t.path().join("dest2");
    assert!(extract(&zip, &dest, None).errors.is_empty());
    assert_eq!(mode(&dest.join("file")), 0o666 & mask);
    assert_eq!(mode(&dest.join("dir")), 0o777 & mask);
}

/// A folder with everything that is worth keeping.
fn precious(at: &Path) {
    fs::create_dir_all(at.join("под папка/empty")).unwrap();
    fs::write(at.join("tool.sh"), "#!/bin/sh\necho works\n").unwrap();
    chmod("750", &at.join("tool.sh"));
    fs::write(at.join("под папка/Café й.txt"), "text ".repeat(500)).unwrap();
    fs::write(at.join("big.bin"), noise(6 << 20)).unwrap();
    fs::write(at.join("font"), "").unwrap();
    set(&at.join("font"), FORK, &noise(300_000));
    set(&at.join("font"), c"com.apple.FinderInfo", &[1; 32]);
    set(&at.join("big.bin"), TAGS, b"big");
    set(&at.join("tool.sh"), TAGS, b"red");
    set(&at.join("tool.sh"), c"user.empty", b"");
    set(&at.join("под папка"), TAGS, b"folder");
    // Of its own for each, and in the past. Folders come after what is in them.
    for (i, item) in ALL.iter().enumerate().rev() {
        let time = std::time::SystemTime::UNIX_EPOCH + Duration::new(1_600_000_000 + i as u64, 700);
        let file = File::open(at.join(item)).unwrap();
        file.set_modified(time).unwrap();
    }
}

const ALL: [&str; 7] = [
    "",
    "big.bin",
    "font",
    "tool.sh",
    "под папка",
    "под папка/empty",
    "под папка/Café й.txt",
];

/// How much of the times has to be the same.
#[derive(Clone, Copy, PartialEq)]
enum Times {
    Exact,
    Seconds,
    /// `ditto` reads only the old field, which has steps of two seconds, and does not set those of folders.
    Ditto,
}

fn assert_same(one: &Path, other: &Path, times: Times) {
    assert_eq!(tree(one), tree(other));
    for item in ALL {
        let of = |base: &Path| {
            let path = base.join(item);
            let names = [TAGS, FORK, c"com.apple.FinderInfo", c"user.empty"];
            let entry = crate::list::stat(&path).unwrap();
            // Other programs store whole seconds.
            let modified = match times {
                Times::Exact => entry.modified,
                Times::Ditto if entry.is_dir() => 0,
                Times::Ditto => entry.modified / 20_000_000,
                _ => entry.modified / 10_000_000,
            };
            (mode(&path), names.map(|n| get(&path, n)), modified)
        };
        assert_eq!(of(one), of(other), "{item}");
    }
}

#[test]
fn attributes_rights_and_times_survive() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    precious(&src);
    set(&src.join("tool.sh"), QUARANTINE, MARK);
    let from = c"com.apple.metadata:kMDItemWhereFroms";
    set(&src.join("tool.sh"), from, b"https://example.com/private");
    let zip = t.path().join("a.zip");
    let out = compress(std::slice::from_ref(&src), &zip);
    assert!(out.errors.is_empty(), "{out:?}");
    let text = fs::read(&zip).unwrap();
    assert!(!text.windows(11).any(|w| w == b"example.com"));

    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(created(&out), [dest.join("src")], "no __MACOSX");
    assert_same(&src, &dest.join("src"), Times::Exact);
    assert_eq!(get(&dest.join("src/tool.sh"), QUARANTINE), None);

    // A single item gets its attributes, too; whoever wants to see them as a file can have that.
    let one = t.path().join("one");
    fs::create_dir(&one).unwrap();
    let wanted = ["src/tool.sh", "__MACOSX/src/._font"];
    assert!(extract(&zip, &one, Some(&wanted)).errors.is_empty());
    assert_eq!(keys(&one), ["._font", "tool.sh"]);
    assert_eq!(get(&one.join("tool.sh"), TAGS).unwrap(), b"red");
}

#[test]
fn programs_of_the_system_read_our_archives() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    precious(&src);
    assert!(
        compress(std::slice::from_ref(&src), &t.path().join("a.zip"))
            .errors
            .is_empty()
    );
    run_in(t.path(), "/usr/bin/unzip", &["-tq", "a.zip"]);
    run_in(t.path(), "/usr/bin/ditto", &["-x", "-k", "a.zip", "ditto"]);
    assert_same(&src, &t.path().join("ditto/src"), Times::Ditto);
    run_in(t.path(), "/usr/bin/unzip", &["-q", "a.zip", "-d", "unzip"]);
    assert_eq!(tree(&t.path().join("unzip/src")), tree(&src));
    for item in ALL {
        let path = t.path().join("unzip/src").join(item);
        assert_eq!(mode(&path), mode(&src.join(item)), "{item}");
    }
}

#[test]
fn archives_of_the_programs_of_the_system() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    precious(&src);
    // Finder does the first one.
    let ditto = ["-c", "-k", "--sequesterRsrc", "--keepParent", "src"];
    run_in(
        t.path(),
        "/usr/bin/ditto",
        &[&ditto[..], &["finder.zip"]].concat(),
    );
    let ditto = ["-c", "-k", "--rsrc", "--keepParent", "src", "beside.zip"];
    run_in(t.path(), "/usr/bin/ditto", &ditto);
    for name in ["finder", "beside"] {
        let dest = t.path().join(name);
        fs::create_dir(&dest).unwrap();
        let out = extract(&t.path().join(format!("{name}.zip")), &dest, None);
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(created(&out), [dest.join("src")], "{name}");
        assert_same(&src, &dest.join("src"), Times::Seconds);
    }
    run_in(t.path(), "/usr/bin/zip", &["-qr", "zip.zip", "src"]);
    let dest = t.path().join("zip");
    let out = extract(&t.path().join("zip.zip"), &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(tree(&dest.join("src")), tree(&src));
    assert_eq!(mode(&dest.join("src/tool.sh")), 0o750);
    run_in(t.path(), "/usr/bin/zip", &["-qP", "x", "p.zip", "src/font"]);
    let out = extract(&t.path().join("p.zip"), &t.path().join("p"), None);
    assert!(out.errors[0].message.contains("password"), "{out:?}");
}

#[test]
fn attributes_that_cannot_be_used_stay_files() {
    let t = tempfile::tempdir().unwrap();
    let good = packed(&t, &[(TAGS, b"red"), (FORK, b"fork")]);
    let zip = t.path().join("a.zip");
    unix_zip(
        &zip,
        &[
            (0o100_644, "a", b"a"),
            (0o100_644, "._a", b"notes of the user"),
            (0o040_755, "dir/", b""),
            (0o100_644, "__MACOSX/._dir", b"damaged"),
            (0o100_644, "__MACOSX/._missing", &good),
            (0o100_644, "b", b"b"),
            (0o100_644, "__MACOSX/._b", &good),
        ],
    );
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    let expected = ["._a", "._dir", "__MACOSX", "__MACOSX/._missing"];
    assert_eq!(keys(&dest), [&expected[..], &["a", "b", "dir"]].concat());
    assert_eq!(fs::read(dest.join("._a")).unwrap(), b"notes of the user");
    assert_eq!(fs::read(dest.join("._dir")).unwrap(), b"damaged");
    assert_eq!(get(&dest.join("b"), TAGS).unwrap(), b"red");
    // All of it can be undone.
    let mut tops = created(&out);
    tops.sort();
    let expected = ["._a", "._dir", "__MACOSX", "a", "b", "dir"].map(|n| dest.join(n));
    assert_eq!(tops, expected);
}

#[test]
fn damaged_attributes_do_no_harm() {
    let t = tempfile::tempdir().unwrap();
    let good = packed(&t, &[(TAGS, &[7; 300]), (FORK, b"fork"), (c"x", b"")]);
    for seed in 1..400usize {
        let mut data = good.clone();
        for step in 0..=seed % 3 {
            // The headers are what matters.
            let at = (seed * 31 + step * 97) % 200;
            data[at] = [0, 1, 0x7F, 0x80, 0xFF, seed as u8][(seed + step) % 6];
        }
        if seed % 7 == 0 {
            data.truncate(seed);
        }
        let zip = t.path().join("a.zip");
        unix_zip(
            &zip,
            &[(0o100_644, "a", b"a"), (0o100_644, "__MACOSX/._a", &data)],
        );
        let dest = t.path().join(format!("{seed}"));
        let out = extract(&zip, &dest, None);
        assert!(out.errors.is_empty(), "{seed}: {out:?}");
        assert_eq!(fs::read(dest.join("a")).unwrap(), b"a");
        assert_eq!(get(&dest.join("a"), QUARANTINE), None);
        let kept = keys(&dest) == ["a"] || fs::read(dest.join("._a")).unwrap() == data;
        assert!(kept, "{seed}: {:?}", keys(&dest));
    }
}

#[test]
fn folders_replaced_by_links_meanwhile() {
    let t = tempfile::tempdir().unwrap();
    let (dest, outside) = (t.path().join("dest"), t.path().join("outside"));
    let data = noise(1 << 20);
    let names: Vec<_> = (0..60).map(|i| format!("a/b/{i}")).collect();
    let mut items: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &data[..])).collect();
    items.push(("a/", b""));
    items.push(("a/b/", b""));
    let zip = zip_in(&t, &items);
    for deep in [false, true] {
        fs::create_dir(&dest).unwrap();
        fs::create_dir_all(outside.join("b")).unwrap();
        let old = fs::metadata(&outside).unwrap().modified().unwrap();
        let (from, to) = (
            dest.join(if deep { "a/b" } else { "a" }),
            t.path().join("away"),
        );
        let target = outside.clone();
        let out = finish(&start_extract(
            zip.clone(),
            dest.clone(),
            None,
            in_the_middle(move || {
                fs::rename(&from, &to).unwrap();
                symlink(&target, &from).unwrap();
            }),
        ));
        assert!(!out.errors.is_empty(), "the test was too late");
        assert_eq!(keys(&outside), ["b"]);
        assert_eq!(fs::metadata(&outside).unwrap().modified().unwrap(), old);
        for dir in [&dest, &outside, &t.path().join("away")] {
            fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[test]
fn links_in_the_destination_are_not_followed() {
    let t = tempfile::tempdir().unwrap();
    let (dest, outside) = (t.path().join("dest"), t.path().join("outside"));
    fs::create_dir(&dest).unwrap();
    fs::create_dir(&outside).unwrap();
    symlink(&outside, dest.join("dir")).unwrap();
    symlink(outside.join("new"), dest.join("file")).unwrap();
    let big = noise(2 << 20);
    symlink(outside.join("big"), dest.join("big")).unwrap();
    let zip = zip_in(&t, &[("dir/x", b"1"), ("file", b"2"), ("big", &big)]);
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(keys(&outside), [""; 0]);
    assert_eq!(fs::read(dest.join("dir (2)/x")).unwrap(), b"1");
    assert_eq!(fs::read(dest.join("file (2)")).unwrap(), b"2");
    assert_eq!(fs::read(dest.join("big (2)")).unwrap(), big);
    // The destination itself may be one: the user has chosen it.
    symlink(&outside, t.path().join("chosen")).unwrap();
    let out = extract(&zip, &t.path().join("chosen"), None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(keys(&outside), ["big", "dir", "dir/x", "file"]);
}

#[test]
fn letters_with_marks_in_two_forms() {
    let t = tempfile::tempdir().unwrap();
    let (one, two) = ("Caf\u{e9}", "Cafe\u{301}");
    let zip = zip_in(
        &t,
        &[
            (&format!("{one}.txt"), b"one"),
            (&format!("{two}.txt"), b"two"),
            (&format!("dir/{one}/x"), b"3"),
            (&format!("dir/{two}/y"), b"4"),
        ],
    );
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join(format!("{two}.txt")), "mine").unwrap();
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    let read = |name: String| fs::read_to_string(dest.join(name)).unwrap();
    assert_eq!(read(format!("{one}.txt")), "mine");
    assert_eq!(read(format!("{one} (2).txt")), "one");
    assert_eq!(read(format!("{one} (3).txt")), "two");
    assert_eq!(read(format!("dir/{one}/x")), "3");
    assert_eq!(read(format!("dir/{one}/y")), "4");
    assert_eq!(keys(&dest).len(), 7);
}

#[test]
fn names_that_only_windows_refuses() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    let names = [
        "a:b",
        "back\\slash",
        "CON",
        "dot.",
        "end\\/x",
        "line\nbreak",
        "sp ",
        "what?",
    ];
    fs::create_dir_all(src.join("end\\")).unwrap();
    for name in names {
        fs::write(src.join(name), name).unwrap();
    }
    let zip = t.path().join("a.zip");
    let out = compress(std::slice::from_ref(&src), &zip);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(listed(&zip, "src/end\\"), ["x"]);
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(tree(&dest.join("src")), tree(&src));
    for name in names {
        assert_eq!(
            fs::read(dest.join("src").join(name)).unwrap(),
            name.as_bytes()
        );
    }
    // Longer than the file system allows: reported, and the rest goes on.
    let long = "x".repeat(300);
    let zip = zip_in(&t, &[(&long, b"1"), ("fine", b"2")]);
    let dest = t.path().join("dest2");
    let out = extract(&zip, &dest, None);
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert_eq!(keys(&dest), ["fine"]);
}

#[test]
fn pipes_and_links_are_reported() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("file"), "x").unwrap();
    crate::testing::pipe(&src.join("pipe"));
    symlink("/etc/hosts", src.join("link")).unwrap();
    let zip = t.path().join("a.zip");
    let out = compress(std::slice::from_ref(&src), &zip);
    let mut failed: Vec<_> = out.errors.iter().map(|e| e.path.clone()).collect();
    failed.sort();
    assert_eq!(failed, [src.join("link"), src.join("pipe")]);
    assert_eq!(listed(&zip, "src"), ["file"]);
}

/// Neither renaming without replacing nor rights and attributes exist there.
#[test]
fn disks_from_windows() {
    for kind in ["MS-DOS FAT32", "ExFAT"] {
        let disk = Disk::new(kind, 64);
        let t = tempfile::tempdir().unwrap();
        let big = noise(3 << 20);
        let zip = t.path().join("a.zip");
        unix_zip(
            &zip,
            &[
                (0o100_755, "dir/small", b"small"),
                (0o100_644, "dir/big", &big),
                (0o100_644, "big", &big),
            ],
        );
        set(&zip, QUARANTINE, MARK);
        let dest = disk.root.join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("BIG"), "mine").unwrap();
        for _ in 0..2 {
            let out = extract(&zip, &dest, None);
            assert!(out.errors.is_empty(), "{kind}: {out:?}");
        }
        // The system keeps attributes in files of its own there.
        let mut found = tree(&dest);
        found.retain(|name, _| !name.contains("._"));
        let names: Vec<_> = found.keys().map(String::as_str).collect();
        let expected = [
            "BIG",
            "big (2)",
            "big (3)",
            "dir",
            "dir (2)",
            "dir (2)/big",
            "dir (2)/small",
            "dir/big",
            "dir/small",
        ];
        assert_eq!(names, expected, "{kind}");
        assert_eq!(found["BIG"].as_deref(), Some(&b"mine"[..]));
        for name in ["big (2)", "big (3)", "dir/big", "dir (2)/big"] {
            assert!(found[name].as_ref() == Some(&big), "{kind}: {name}");
        }
        assert!(get(&dest.join("dir/small"), QUARANTINE).is_some());

        set(&dest.join("dir/small"), TAGS, b"red");
        fs::write(dest.join("dir/._big"), "notes of the user").unwrap();
        fs::write(dest.join("dir/._alone"), "more notes").unwrap();
        for name in ["new.zip", "new (2).zip"] {
            let out = compress(&[dest.join("dir")], &disk.root.join("new.zip"));
            assert!(out.errors.is_empty(), "{kind}: {out:?}");
            assert_eq!(created(&out), [disk.root.join(name)]);
        }
        run_in(&disk.root, "/usr/bin/unzip", &["-tq", "new (2).zip"]);
        let back = t.path().join(kind);
        let out = extract(&disk.root.join("new.zip"), &back, None);
        assert!(out.errors.is_empty(), "{kind}: {out:?}");
        let names = ["._alone", "._big", "big", "small"].map(|n| format!("dir/{n}"));
        assert_eq!(keys(&back)[1..], names, "{kind}");
        assert_eq!(get(&back.join("dir/small"), TAGS).unwrap(), b"red");
        assert_eq!(get(&back.join("dir/small"), QUARANTINE), None);
        assert_eq!(
            fs::read(back.join("dir/._big")).unwrap(),
            b"notes of the user"
        );
    }
}

#[test]
fn a_disk_that_becomes_full() {
    let disk = Disk::new("HFS+", 40);
    let t = tempfile::tempdir().unwrap();
    let data = noise(10 << 20);
    fs::write(t.path().join("src"), &data).unwrap();
    let zip = zip_in(&t, &[("one", &data), ("two", &data)]);
    let dest = disk.root.join("dest");
    for extracting in [true, false] {
        fs::create_dir(&dest).unwrap();
        let filler = disk.root.join("filler");
        let wake = in_the_middle({
            let filler = filler.clone();
            move || {
                let mut file = File::create(&filler).unwrap();
                for size in [1 << 20, 4096] {
                    while file.write_all(&vec![1; size]).is_ok() {}
                }
            }
        });
        let out = finish(&if extracting {
            start_extract(zip.clone(), dest.clone(), None, wake)
        } else {
            start_compress(vec![t.path().join("src")], dest.join("new.zip"), wake)
        });
        assert!(!out.errors.is_empty(), "{out:?}");
        for path in created(&out) {
            assert!(fs::read(&path).unwrap() == data, "{path:?} is not complete");
        }
        let names = keys(&dest);
        assert!(names.iter().all(|n| n == "one" || n == "two"), "{names:?}");
        assert_eq!(names.len(), created(&out).len());
        fs::remove_file(filler).unwrap();
        fs::remove_dir_all(&dest).unwrap();
    }
}

#[test]
fn a_disk_that_tells_upper_from_lower_case() {
    let disk = Disk::new("Case-sensitive HFS+", 40);
    let src = disk.root.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), "1").unwrap();
    fs::write(src.join("A.txt"), "2").unwrap();
    let zip = disk.root.join("x.zip");
    let sources = [src.join("a.txt"), src.join("A.txt"), src.clone()];
    let out = compress(&sources, &zip);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(listed(&zip, ""), ["A (2).txt", "a.txt", "src/"]);
    assert_eq!(listed(&zip, "src"), ["A.txt", "a.txt"]);
    for dest in [disk.root.join("dest"), src.join("dest")] {
        let out = extract(&zip, &dest, Some(&["src"]));
        assert!(out.errors.is_empty(), "{out:?}");
        let mut contents: Vec<_> = tree(&dest).into_values().flatten().collect();
        contents.sort();
        assert_eq!(contents, [b"1", b"2"]);
    }
}

#[test]
#[ignore = "writes 5 GB"]
fn more_than_4_gb() {
    const SIZE: u64 = 5_000_000_000;
    let t = tempfile::tempdir().unwrap();
    let (src, zip) = (t.path().join("big.bin"), t.path().join("a.zip"));
    let file = File::create(&src).unwrap();
    file.set_len(SIZE).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, b"the end", SIZE - 7).unwrap();
    let wait = |handle: OpHandle| {
        let out = handle.outcome.recv_timeout(Duration::from_secs(900));
        let out = out.unwrap();
        assert!(out.errors.is_empty(), "{out:?}");
    };
    wait(start_compress(vec![src.clone()], zip.clone(), no_wake()));
    fs::remove_file(&src).unwrap();
    assert_eq!(list(&zip, "").unwrap()[0].size, SIZE);
    run_in(t.path(), "/usr/bin/unzip", &["-tq", "a.zip"]);
    let dest = t.path().join("dest");
    wait(start_extract(zip, dest.clone(), None, no_wake()));
    let file = File::open(dest.join("big.bin")).unwrap();
    assert_eq!(file.metadata().unwrap().len(), SIZE);
    let mut end = [0; 8];
    std::os::unix::fs::FileExt::read_exact_at(&file, &mut end, SIZE - 8).unwrap();
    assert_eq!(&end, b"\0the end");
}
