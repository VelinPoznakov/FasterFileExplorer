use super::*;
use fx_core::ops::{OpOutcome, OpRecord};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

#[path = "damaged.rs"]
mod damaged;

fn no_wake() -> Wake {
    Arc::new(|| {})
}

fn finish(handle: &OpHandle) -> OpOutcome {
    let outcome = handle
        .outcome
        .recv_timeout(Duration::from_secs(60))
        .expect("an outcome");
    assert!(
        handle
            .outcome
            .recv_timeout(Duration::from_millis(20))
            .is_err(),
        "exactly one outcome"
    );
    outcome
}

fn extract(zip: &Path, dest: &Path, entries: Option<&[&str]>) -> OpOutcome {
    let entries = entries.map(|e| e.iter().map(|s| s.to_string()).collect());
    finish(&start_extract(zip.into(), dest.into(), entries, no_wake()))
}

fn compress(sources: &[PathBuf], zip: &Path) -> OpOutcome {
    finish(&start_compress(sources.to_vec(), zip.into(), no_wake()))
}

fn created(outcome: &OpOutcome) -> Vec<PathBuf> {
    outcome
        .records
        .iter()
        .map(|r| match r {
            OpRecord::Created { path } => path.clone(),
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

/// Archive in memory: names ending in '/' become folders.
fn zip_bytes(items: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::DEFAULT.compression_method(CompressionMethod::Deflated);
    for (name, data) in items {
        // Unlike `add_directory`, this accepts any name.
        zip.start_file(*name, options).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn zip_in(dir: &TempDir, items: &[(&str, &[u8])]) -> PathBuf {
    let path = dir.path().join("test.zip");
    fs::write(&path, zip_bytes(items)).unwrap();
    path
}

/// Relative path -> content (`None` = folder) of everything below `root`.
fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in crate::list::read_all(&dir).unwrap() {
            let path = entry.path(&dir);
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if entry.is_dir() {
                dirs.push(path);
                out.insert(name, None);
            } else {
                out.insert(name, Some(fs::read(crate::list::verbatim(&path)).unwrap()));
            }
        }
    }
    out
}

fn keys(root: &Path) -> Vec<String> {
    tree(root).into_keys().collect()
}

fn listed(zip: &Path, inner: &str) -> Vec<String> {
    let mut names: Vec<String> = list(zip, inner)
        .unwrap()
        .iter()
        .map(|e| format!("{}{}", e.name, if e.is_dir() { "/" } else { "" }))
        .collect();
    names.sort();
    names
}

#[test]
fn lists_folders_and_implied_folders() {
    let t = tempfile::tempdir().unwrap();
    let zip = zip_in(
        &t,
        &[
            ("a/b/c.txt", b"123"),
            ("a/", b""),
            ("back\\slash.txt", b""),
            ("top", b"x"),
            ("../evil", b""),
            ("/abs/f", b""),
        ],
    );
    assert_eq!(listed(&zip, ""), ["a/", "abs/", "back/", "top"]);
    assert_eq!(listed(&zip, "a"), ["b/"]);
    assert_eq!(listed(&zip, "a/b/"), ["c.txt"]);
    assert_eq!(listed(&zip, "back"), ["slash.txt"]);
    assert_eq!(list(&zip, "a/b").unwrap()[0].size, 3);
    for missing in ["nope", "top", ".."] {
        assert_eq!(
            list(&zip, missing).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
    fs::write(t.path().join("empty.zip"), zip_bytes(&[])).unwrap();
    assert_eq!(listed(&t.path().join("empty.zip"), ""), [""; 0]);
    fs::write(t.path().join("bad.zip"), b"this is not an archive").unwrap();
    assert!(list(&t.path().join("bad.zip"), "").is_err());
    assert_eq!(
        list(&t.path().join("none.zip"), "").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn cache_notices_changes() {
    let t = tempfile::tempdir().unwrap();
    let zip = zip_in(&t, &[("one", b"")]);
    assert_eq!(listed(&zip, ""), ["one"]);
    zip_in(&t, &[("one", b""), ("two", b"")]);
    assert_eq!(listed(&zip, ""), ["one", "two"]);
}

/// A "Unicode Path" and the name its checksum is made of.
type UnicodePath<'a> = (&'a str, &'a [u8]);

/// Archive with names given as raw bytes.
fn raw_zip(dir: &TempDir, items: &[(&[u8], Option<UnicodePath>)]) -> PathBuf {
    let path = dir.path().join("raw.zip");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    for (name, unicode) in items {
        let mut options = SimpleFileOptions::DEFAULT.into_full_options();
        if let Some((unicode, checked)) = unicode {
            let field = [&[1][..], &crc32(checked).to_le_bytes(), unicode.as_bytes()].concat();
            options.add_extra_field(0x7075, field, false).unwrap();
        }
        zip.start_file_with_options(options.name(name)).unwrap();
        zip.write_all(b"data").unwrap();
    }
    zip.finish().unwrap();
    path
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| {
            if c & 1 == 1 {
                c >> 1 ^ 0xEDB8_8320
            } else {
                c >> 1
            }
        })
    })
}

fn has_utf8_flag(zip: &Path) -> bool {
    let bytes = fs::read(zip).unwrap();
    u16::from_le_bytes([bytes[6], bytes[7]]) & 0x800 != 0
}

#[test]
fn name_decoding() {
    let page = crate::text::CodePage::new;
    let decode = |raw: &[u8], id| index::decode_name(raw, &page(id));
    let privet = b"\x8F\xE0\xA8\xA2\xA5\xE2.txt";
    assert_eq!(decode(privet, 866), "Привет.txt");
    assert_eq!(decode(b"caf\x82.txt", 437), "café.txt");
    assert_eq!(decode(b"caf\x82.txt", 866), "cafВ.txt");
    assert_eq!(
        decode("Привет é.txt".as_bytes(), 866),
        "Привет é.txt",
        "UTF-8 comes first"
    );
    assert_eq!(decode(b"plain/name.txt", 866), "plain/name.txt");
    // The second byte of this character is a backslash, which must not become a separator.
    assert_eq!(decode(b"a\\\x83\x5C.txt", 932), "a\\ソ.txt");
    assert_eq!(decode(b"\x83\x5C", 932), "ソ");
}

#[test]
fn names_without_the_utf8_flag() {
    let t = tempfile::tempdir().unwrap();
    let zip = raw_zip(&t, &[(b"\x8F\xE0\xA8/\xA2\xA5\xE2.txt", None)]);
    assert!(!has_utf8_flag(&zip));
    // As on a Cyrillic system.
    let file = File::open(&zip).unwrap();
    let len = file.metadata().unwrap().len();
    let index = index::Index::read(file, len, &crate::text::CodePage::new(866)).unwrap();
    assert_eq!(&*index.folder("При").unwrap()[0].name, "вет.txt");
    let plan = plan::plan(
        &index.items,
        Some(&["При/вет.txt".into()]),
        Default::default(),
        &|| false,
    );
    assert_eq!(
        (
            plan.files.len(),
            plan.files[0].name.as_str(),
            plan.errors.len()
        ),
        (1, "вет.txt", 0)
    );

    // On this system, whatever its code page is: what is listed can be extracted.
    let folder = list(&zip, "").unwrap()[0].name.to_string();
    let name = list(&zip, &folder).unwrap()[0].name.to_string();
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, Some(&[&format!("{folder}/{name}")]));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(keys(&dest), [name]);

    // UTF-8 with the flag missing.
    let mut bytes = zip_bytes(&[("Жук.txt", b"")]);
    bytes[7] &= !8;
    patch_directory(&mut bytes, 8, &[0, 0]);
    fs::write(&zip, bytes).unwrap();
    assert!(!has_utf8_flag(&zip));
    assert_eq!(listed(&zip, ""), ["Жук.txt"]);
}

#[test]
fn unicode_path_field() {
    let t = tempfile::tempdir().unwrap();
    let zip = raw_zip(
        &t,
        &[
            (b"old1.txt", Some(("Ново.txt", b"old1.txt"))),
            // Wrong checksum: the entry was renamed by a tool that does not know the field.
            (b"old2.txt", Some(("Друго.txt", b"something else"))),
            (b"harmless.txt", Some(("../evil.txt", b"harmless.txt"))),
            (b"harmless2.txt", Some(("x:stream", b"harmless2.txt"))),
        ],
    );
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert_eq!(out.errors.len(), 2, "{out:?}");
    assert_eq!(keys(&dest), ["old2.txt", "Ново.txt"]);
    assert_eq!(
        keys(t.path()),
        ["dest", "dest/old2.txt", "dest/Ново.txt", "raw.zip"]
    );
    let listed = listed(&zip, "");
    assert!(
        listed.contains(&"Ново.txt".into()) && listed.contains(&"old2.txt".into()),
        "{listed:?}"
    );
    let one = t.path().join("one");
    assert!(extract(&zip, &one, Some(&["Ново.txt"])).errors.is_empty());
    assert_eq!(keys(&one), ["Ново.txt"]);
}

#[test]
fn hostile_names_in_a_code_page_cannot_escape() {
    let t = tempfile::tempdir().unwrap();
    let zip = raw_zip(
        &t,
        &[
            (b"..\\\x8F.txt", None),
            (b"/\x8F", None),
            (b"C:\\\x8F", None),
            (b"\x8F/../../\x8F", None),
        ],
    );
    let out = extract(&zip, &t.path().join("in/dest"), None);
    assert_eq!(out.errors.len(), 4, "{out:?}");
    assert_eq!(keys(t.path()), ["raw.zip"]);
}

#[test]
fn round_trip() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("Проект");
    fs::create_dir_all(src.join("empty")).unwrap();
    fs::create_dir_all(src.join("sub/deep")).unwrap();
    fs::write(src.join("sub/deep/текст.txt"), "съдържание ".repeat(1000)).unwrap();
    fs::write(src.join("photo.jpg"), vec![7; 10_000]).unwrap();
    fs::write(src.join("zero"), b"").unwrap();
    // Too big for memory: takes the other way into the archive.
    let big: Vec<u8> = (0..6_000_000u32)
        .flat_map(|i| (i % 251).to_le_bytes())
        .take(9_000_000)
        .collect();
    fs::write(src.join("sub/big.bin"), &big).unwrap();
    fs::write(t.path().join("single.txt"), b"single").unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::new(1_000_000_000, 123_456_700);
    let set_time = |p: &Path| {
        let file = OpenOptions::new()
            .access_mode(0x100)
            .custom_flags(0x0200_0000)
            .open(p)
            .unwrap();
        file.set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    };
    set_time(&src.join("zero"));
    set_time(&src.join("empty"));
    set_time(&src);

    let zip = t.path().join("out.zip");
    let out = compress(&[src.clone(), t.path().join("single.txt")], &zip);
    assert!(out.errors.is_empty() && !out.aborted, "{out:?}");
    assert_eq!(created(&out), std::slice::from_ref(&zip));
    assert_eq!(listed(&zip, ""), ["single.txt", "Проект/"]);
    assert_eq!(
        listed(&zip, "Проект"),
        ["empty/", "photo.jpg", "sub/", "zero"]
    );
    let time_of = |entries: Vec<Entry>, name: &str| {
        entries.iter().find(|e| &*e.name == name).unwrap().modified
    };
    let ticks = src.join("zero").metadata().unwrap().last_write_time();
    assert_eq!(time_of(list(&zip, "Проект").unwrap(), "zero"), ticks);
    assert!(zip.metadata().unwrap().len() < big.len() as u64 / 2);

    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    let mut records = created(&out);
    records.sort();
    assert_eq!(records, [dest.join("single.txt"), dest.join("Проект")]);
    assert_eq!(tree(&dest.join("Проект")), tree(&src));
    for item in ["", "zero", "empty", "sub/big.bin", "sub/deep/текст.txt"] {
        let times = |base: &Path| {
            let m = base.join(item).metadata().unwrap();
            (m.last_write_time(), m.creation_time())
        };
        assert_eq!(times(&dest.join("Проект")), times(&src), "{item}");
    }
    let compression = |name: &str| {
        let mut zip = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
        zip.by_name(name).unwrap().compression()
    };
    assert_eq!(compression("Проект/photo.jpg"), CompressionMethod::Stored);
    assert_eq!(
        compression("Проект/sub/big.bin"),
        CompressionMethod::Deflated
    );
}

#[test]
fn hostile_archives_cannot_escape() {
    let t = tempfile::tempdir().unwrap();
    let bad = [
        "../up",
        "a/../../up",
        "/abs",
        "\\abs2",
        "C:\\Windows\\x",
        "x:ads",
        "..\\up2",
        "NUL",
        "dot.",
        "sp ",
        "a/con.txt",
    ];
    let mut items: Vec<(&str, &[u8])> = bad.iter().map(|n| (*n, &b"evil"[..])).collect();
    items.push(("good/fine.txt", b"ok"));
    let zip = zip_in(&t, &items);
    let dest = t.path().join("inner/dest");
    let out = extract(&zip, &dest, None);
    assert_eq!(out.errors.len(), bad.len(), "{out:?}");
    assert!(out.errors.iter().all(|e| e.path.starts_with(&zip)));
    assert_eq!(
        keys(t.path()),
        [
            "inner",
            "inner/dest",
            "inner/dest/good",
            "inner/dest/good/fine.txt",
            "test.zip"
        ]
    );
    assert_eq!(
        created(&out),
        [t.path().join("inner")],
        "the topmost new folder"
    );
}

#[test]
fn symlinks_are_reported_not_created() {
    let t = tempfile::tempdir().unwrap();
    let mut zip = ZipWriter::new(File::create(t.path().join("l.zip")).unwrap());
    zip.add_symlink("link", "C:\\Windows", SimpleFileOptions::DEFAULT)
        .unwrap();
    zip.start_file("link/x", SimpleFileOptions::DEFAULT)
        .unwrap();
    zip.finish().unwrap();
    let dest = t.path().join("d");
    let out = extract(&t.path().join("l.zip"), &dest, None);
    assert_eq!(out.errors.len(), 1);
    assert!(out.errors[0].message.contains("link"), "{out:?}");
    assert_eq!(keys(&dest), ["link", "link/x"]);
    assert!(!crate::list::stat(&dest.join("link")).unwrap().is_link());
    assert!(
        list(&t.path().join("l.zip"), "")
            .unwrap()
            .iter()
            .any(|e| e.is_link())
    );
}

#[test]
fn never_overwrites() {
    let t = tempfile::tempdir().unwrap();
    let zip = zip_in(
        &t,
        &[
            ("Doc.txt", b"new"),
            ("dir/f", b"new"),
            ("Case", b"1"),
            ("CASE", b"2"),
        ],
    );
    let dest = t.path().join("dest");
    fs::create_dir_all(dest.join("DIR")).unwrap();
    fs::write(dest.join("doc.txt"), b"old").unwrap();
    fs::write(dest.join("DIR/f"), b"old").unwrap();
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    let now = tree(&dest);
    assert_eq!(now["doc.txt"].as_deref(), Some(&b"old"[..]));
    assert_eq!(now["DIR/f"].as_deref(), Some(&b"old"[..]));
    assert_eq!(now["Doc (2).txt"].as_deref(), Some(&b"new"[..]));
    assert_eq!(now["dir (2)/f"].as_deref(), Some(&b"new"[..]));
    assert_eq!(
        (now["Case"].as_deref(), now["CASE (2)"].as_deref()),
        (Some(&b"1"[..]), Some(&b"2"[..]))
    );
    let mut names: Vec<_> = created(&out)
        .iter()
        .map(|p| p.file_name().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["CASE (2)", "Case", "Doc (2).txt", "dir (2)"]);
}

#[test]
fn extracts_selected_entries() {
    let t = tempfile::tempdir().unwrap();
    let zip = zip_in(
        &t,
        &[
            ("a/b/1", b"1"),
            ("a/b/c/2", b"2"),
            ("a/other", b""),
            ("top", b""),
        ],
    );
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let out = extract(&zip, &dest, Some(&["a/b", "top", "missing"]));
    assert_eq!(out.errors.len(), 1);
    assert_eq!(keys(&dest), ["b", "b/1", "b/c", "b/c/2", "top"]);
    assert_eq!(created(&out), [dest.join("b"), dest.join("top")]);
}

#[test]
fn damaged_items_leave_nothing_behind() {
    let t = tempfile::tempdir().unwrap();
    let body: Vec<u8> = (0..200_000u32)
        .flat_map(|i| i.wrapping_mul(2_654_435_761).to_le_bytes())
        .collect();
    let mut bytes = zip_bytes(&[("broken.bin", &body), ("fine.txt", b"fine")]);
    bytes[300_000] ^= 0xFF;
    let zip = t.path().join("damaged.zip");
    fs::write(&zip, bytes).unwrap();
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert!(!out.aborted);
    assert_eq!(keys(&dest), ["fine.txt"]);
}

/// Change a field of every central directory record.
fn patch_directory(bytes: &mut [u8], offset: usize, value: &[u8]) {
    for at in 0..bytes.len() - 46 {
        if bytes[at..at + 4] == *b"PK\x01\x02" {
            bytes[at + offset..at + offset + value.len()].copy_from_slice(value);
        }
    }
}

#[test]
fn false_sizes_are_not_trusted() {
    let t = tempfile::tempdir().unwrap();
    let dest = t.path().join("dest");
    // Says 5 bytes but contains 10 MB, and the other way round.
    for size in [5u32, 100_000_000] {
        let mut bytes = zip_bytes(&[("bomb", &vec![0; 10_000_000])]);
        patch_directory(&mut bytes, 24, &size.to_le_bytes());
        let zip = t.path().join(format!("{size}.zip"));
        fs::write(&zip, bytes).unwrap();
        let out = extract(&zip, &dest, None);
        assert_eq!(out.errors.len(), 1, "{size}: {out:?}");
        assert_eq!(keys(&dest), [""; 0]);
    }
}

#[test]
fn too_little_space_is_noticed_before_writing() {
    let t = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..60_000).map(|i| i.to_string()).collect();
    let items: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    let mut bytes = zip_bytes(&items);
    // 60 000 times 4 GB.
    patch_directory(&mut bytes, 24, &0xFFFF_FFF0u32.to_le_bytes());
    let zip = t.path().join("huge.zip");
    fs::write(&zip, bytes).unwrap();
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let out = extract(&zip, &dest, None);
    assert_eq!(out.errors.len(), 1);
    assert!(out.errors[0].message.contains("space"), "{out:?}");
    assert_eq!(keys(&dest), [""; 0]);
}

#[test]
fn password_protected_items_are_errors() {
    let t = tempfile::tempdir().unwrap();
    let mut bytes = zip_bytes(&[("secret", b"data"), ("open", b"data")]);
    // Set the "encrypted" flag of the first item, in both of its headers.
    bytes[6] |= 1;
    let at = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    bytes[at + 8] |= 1;
    let zip = t.path().join("p.zip");
    fs::write(&zip, bytes).unwrap();
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert_eq!(out.errors.len(), 1);
    assert!(out.errors[0].message.contains("password"), "{out:?}");
    assert_eq!(keys(&dest), ["open"]);
}

#[test]
fn passes_on_the_mark_of_the_web() {
    let t = tempfile::tempdir().unwrap();
    let zip = zip_in(&t, &[("setup.exe", b"MZ")]);
    let stream = |p: &Path| PathBuf::from(format!("{}:Zone.Identifier", p.display()));
    let mark = "[ZoneTransfer]\r\nZoneId=3\r\n";
    fs::write(stream(&zip), mark).unwrap();
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty());
    assert_eq!(
        fs::read_to_string(stream(&dest.join("setup.exe"))).unwrap(),
        mark
    );
}

#[test]
fn compress_picks_free_names_and_skips_itself() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("f"), b"1").unwrap();
    fs::write(src.join("src.zip"), b"already here").unwrap();
    // The archive is created inside of the folder being compressed.
    let out = compress(std::slice::from_ref(&src), &src.join("src.zip"));
    assert!(out.errors.is_empty(), "{out:?}");
    let zip = src.join("src (2).zip");
    assert_eq!(created(&out), std::slice::from_ref(&zip));
    assert_eq!(fs::read(src.join("src.zip")).unwrap(), b"already here");
    assert_eq!(listed(&zip, "src"), ["f", "src.zip"]);
    assert_eq!(
        keys(&src),
        ["f", "src (2).zip", "src.zip"],
        "no temporary file is left"
    );
}

#[test]
fn compress_reports_problems_and_goes_on() {
    let t = tempfile::tempdir().unwrap();
    for d in ["one", "two"] {
        fs::create_dir(t.path().join(d)).unwrap();
        fs::write(t.path().join(d).join("same.txt"), d).unwrap();
    }
    fs::write(t.path().join("one/locked.txt"), b"x").unwrap();
    fs::write(t.path().join("one/locked.big"), vec![1; 5_000_000]).unwrap();
    let lock = |name: &str| {
        OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(t.path().join(name))
            .unwrap()
    };
    let _locks = [lock("one/locked.txt"), lock("one/locked.big")];
    crate::testing::junction(&t.path().join("one/link"), &t.path().join("two"));
    let sources = ["one", "two/same.txt", "one/same.txt", "nope"].map(|s| t.path().join(s));
    let zip = t.path().join("z.zip");
    let out = compress(&sources, &zip);
    let mut failed: Vec<_> = out
        .errors
        .iter()
        .map(|e| e.path.file_name().unwrap().to_str().unwrap())
        .collect();
    failed.sort();
    assert_eq!(failed, ["link", "locked.big", "locked.txt", "nope"]);
    assert_eq!(created(&out), std::slice::from_ref(&zip));
    assert_eq!(listed(&zip, ""), ["one/", "same (2).txt", "same.txt"]);
    assert_eq!(listed(&zip, "one"), ["same.txt"]);
    let dest = t.path().join("dest");
    assert!(extract(&zip, &dest, None).errors.is_empty());
    assert_eq!(fs::read(dest.join("same (2).txt")).unwrap(), b"one");

    let out = compress(&[t.path().join("nope")], &t.path().join("nothing.zip"));
    assert!(out.records.is_empty() && !out.errors.is_empty());
    assert!(!t.path().join("nothing.zip").exists());
    let out = compress(&sources, &t.path().join("no/such/folder.zip"));
    assert!(out.records.is_empty() && out.errors.len() == 1);
}

/// Noise, so that compression takes its time.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 1u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

#[test]
fn cancel_and_pause() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("noise"), noise(60_000_000)).unwrap();
    let zip = t.path().join("c.zip");
    let handle = start_compress(vec![src.clone()], zip.clone(), no_wake());
    handle.control.set_paused(true);
    std::thread::sleep(Duration::from_millis(150));
    let paused_at = handle.progress.lock().done;
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(handle.progress.lock().done, paused_at);
    assert!(handle.outcome.try_recv().is_err());
    handle.control.cancel();
    let out = finish(&handle);
    assert!(
        out.aborted && out.records.is_empty() && out.errors.is_empty(),
        "{out:?}"
    );
    assert_eq!(keys(t.path()), ["src", "src/noise"]);

    assert!(compress(&[src], &zip).errors.is_empty());
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let handle = start_extract(zip, dest.clone(), None, no_wake());
    handle.control.cancel();
    let out = finish(&handle);
    assert!(out.aborted && out.errors.is_empty(), "{out:?}");
    assert!(!dest.join("src/noise").exists(), "no partial file");
}

#[test]
fn progress_is_reported_at_a_moderate_rate() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("noise"), noise(30_000_000)).unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    let wake: Wake = Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    let start = std::time::Instant::now();
    let handle = start_compress(vec![t.path().join("noise")], t.path().join("n.zip"), wake);
    let out = finish(&handle);
    assert!(out.errors.is_empty());
    let progress = handle.progress.lock().clone();
    assert_eq!(
        (progress.done, progress.total, progress.in_bytes),
        (30_000_000, 30_000_000, true)
    );
    let limit = 4 + start.elapsed().as_millis() as usize / 33;
    assert!(
        (2..=limit).contains(&wakes.load(Ordering::Relaxed)),
        "{wakes:?} of {limit}"
    );
}

#[test]
fn a_panic_still_gives_an_outcome() {
    let handle = job::start(no_wake(), "x".into(), |job| {
        job.created("done".into());
        panic!("expected by the test");
    });
    let out = finish(&handle);
    assert_eq!(
        (out.records.len(), out.errors.len(), out.aborted),
        (1, 1, false)
    );
}

#[test]
fn many_small_files_and_name_races() {
    let t = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..400).map(|i| format!("d{}/f{i}.txt", i % 7)).collect();
    let items: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), n.as_bytes())).collect();
    let zip = zip_in(&t, &items);
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    // Two at once into the same folder must keep out of each other's way.
    let handles = [(); 2].map(|()| start_extract(zip.clone(), dest.clone(), None, no_wake()));
    let mut tops = Vec::new();
    for h in &handles {
        let out = finish(h);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        tops.extend(created(&out));
    }
    tops.sort();
    tops.dedup();
    assert_eq!(tops.len(), 14);
    let files = tree(&dest)
        .into_iter()
        .filter(|(_, content)| content.is_some())
        .count();
    assert_eq!(files, 800);
}

/// Runs `action` once, in the middle of the first file: after its first chunk has been written.
fn in_the_middle(action: impl Fn() + Send + Sync + 'static) -> Wake {
    let calls = AtomicUsize::new(0);
    Arc::new(move || match calls.fetch_add(1, Ordering::Relaxed) {
        // The total is known now. Makes the next progress report due at once.
        0 => std::thread::sleep(Duration::from_millis(50)),
        1 => action(),
        _ => {}
    })
}

const CHILD_JOB: &str = "FX_FS_TEST_JOB";
const CHILD_DIR: &str = "FX_FS_TEST_DIR";

/// Does nothing on its own; `killed` runs it in another process, where it gets stuck in the middle of its work.
#[test]
fn child_process() {
    let (Some(job), Some(dir)) = (std::env::var_os(CHILD_JOB), std::env::var_os(CHILD_DIR)) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let marker = dir.join("in the middle");
    let wake = in_the_middle(move || {
        fs::write(&marker, "").unwrap();
        std::thread::sleep(Duration::from_secs(60));
    });
    let target = dir.join("target");
    let handle = if job == "extract" {
        start_extract(dir.join("big.zip"), target, None, wake)
    } else {
        start_compress(vec![dir.join("big")], target.join("new.zip"), wake)
    };
    let _ = handle.outcome.recv();
}

/// Let another process work in `dir`, and kill it in the middle.
fn killed(job: &str, dir: &Path) {
    let marker = dir.join("in the middle");
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "archive::tests::child_process"])
        .env(CHILD_JOB, job)
        .env(CHILD_DIR, dir)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !marker.exists() && start.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(2));
    }
    let reached = marker.exists();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(reached, "the child did not get to its work");
    fs::remove_file(marker).unwrap();
}

#[test]
fn a_killed_process_leaves_nothing_that_looks_finished() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let target = d.join("target");
    let data = noise(6 << 20);
    fs::create_dir(&target).unwrap();
    fs::write(d.join("big"), &data).unwrap();
    fs::write(d.join("small"), b"small").unwrap();
    assert!(
        compress(&[d.join("big")], &d.join("big.zip"))
            .errors
            .is_empty()
    );

    let leftovers = || {
        let names = keys(&target).into_iter();
        names
            .filter(|n| n.starts_with("~copy-"))
            .collect::<Vec<_>>()
    };
    // Whichever operation comes next in that folder removes what is left.
    for job in ["extract", "compress"] {
        killed(job, d);
        assert_eq!(leftovers().len(), 1, "{job}: {:?}", keys(&target));
        assert!(!target.join("big").exists() && !target.join("new.zip").exists());
        let out = compress(&[d.join("small")], &target.join("small.zip"));
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(leftovers(), [""; 0], "{job}");

        killed(job, d);
        assert_eq!(leftovers().len(), 1, "{job}");
        let out = extract(&d.join("big.zip"), &target, None);
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(leftovers(), [""; 0], "{job}");
        assert_eq!(fs::read(&created(&out)[0]).unwrap(), data);
        fs::remove_dir_all(&target).unwrap();
        fs::create_dir(&target).unwrap();
    }
}

#[test]
fn unfinished_files_are_removed_and_running_ones_left_alone() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path().to_path_buf();
    let dest = d.join("dest");
    fs::create_dir(&dest).unwrap();
    fs::write(d.join("big"), noise(6 << 20)).unwrap();
    fs::write(d.join("small"), b"small").unwrap();
    let zip = d.join("big.zip");
    assert!(compress(&[d.join("big")], &zip).errors.is_empty());

    for extracting in [true, false] {
        let start = |wake| {
            if extracting {
                start_extract(zip.clone(), dest.clone(), None, wake)
            } else {
                start_compress(vec![d.join("big")], dest.join("new.zip"), wake)
            }
        };
        // A panic in the middle.
        let out = finish(&start(in_the_middle(|| panic!("expected by the test"))));
        assert_eq!((out.records.len(), out.errors.len()), (0, 1), "{out:?}");
        assert_eq!(keys(&dest), [""; 0]);

        // Another operation in the same folder, while this one is in the middle; then it is cancelled.
        let (reached_tx, reached) = crossbeam_channel::bounded(1);
        let (go_tx, go) = crossbeam_channel::bounded::<()>(1);
        let handle = start(in_the_middle(move || {
            reached_tx.send(()).unwrap();
            go.recv().unwrap();
        }));
        reached.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(keys(&dest).len(), 1);
        assert!(keys(&dest)[0].starts_with("~copy-"));
        let out = compress(&[d.join("small")], &dest.join("small.zip"));
        assert!(out.errors.is_empty(), "{out:?}");
        assert_eq!(keys(&dest).len(), 2, "{:?}", keys(&dest));
        handle.control.cancel();
        go_tx.send(()).unwrap();
        let out = finish(&handle);
        assert!(out.aborted && out.records.is_empty(), "{out:?}");
        assert_eq!(keys(&dest), ["small.zip"]);
        fs::remove_file(dest.join("small.zip")).unwrap();
    }
}

#[test]
fn names_taken_while_a_large_file_is_written() {
    let t = tempfile::tempdir().unwrap();
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let data = noise(2 << 20);
    let zip = zip_in(&t, &[("Big.bin", &data)]);
    let taken = dest.join("big.bin");
    let out = finish(&start_extract(
        zip.clone(),
        dest.clone(),
        None,
        in_the_middle(move || fs::write(&taken, "somebody else").unwrap()),
    ));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(created(&out), [dest.join("Big (2).bin")]);
    assert_eq!(fs::read(dest.join("big.bin")).unwrap(), b"somebody else");
    assert_eq!(fs::read(dest.join("Big (2).bin")).unwrap(), data);
    assert_eq!(keys(&dest).len(), 2);
}

#[test]
fn destination_that_accepts_folders_only() {
    let t = tempfile::tempdir().unwrap();
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let icacls = |args: &[&str]| {
        let mut command = std::process::Command::new("icacls");
        let out = command.arg(&dest).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    // Nobody may create files, in this folder only; as in the root of the system drive.
    icacls(&["/deny", "*S-1-1-0:(WD)"]);
    let data = noise(2 << 20);
    let zip = zip_in(&t, &[("folder/big", &data), ("top", &data)]);
    let out = extract(&zip, &dest, None);
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert_eq!(created(&out), [dest.join("folder")]);
    assert_eq!(keys(&dest), ["folder", "folder/big"]);
    assert_eq!(fs::read(dest.join("folder/big")).unwrap(), data);
}
