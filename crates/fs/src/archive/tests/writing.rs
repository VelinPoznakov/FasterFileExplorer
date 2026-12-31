use super::*;
use fx_core::ops::OpRecord;
use std::collections::BTreeMap;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicUsize, Ordering};

mod damaged;
mod large;
#[cfg(target_os = "macos")]
mod macos;
mod sevenzip;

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

#[test]
fn names_in_a_code_page_are_extracted() {
    let t = tempfile::tempdir().unwrap();
    let zip = raw_zip(&t, &[(b"\x8F\xE0\xA8/\xA2\xA5\xE2.txt", None)]);
    // As on a Cyrillic system.
    let file = File::open(&zip).unwrap();
    let len = file.metadata().unwrap().len();
    let index = index::Index::read(file, len, &crate::text::CodePage::new(866)).unwrap();
    let plan = plan::plan(
        &index.items,
        Some(&["При/вет.txt".into()]),
        Default::default(),
        true,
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
    // Only on Windows is there anything special about a colon.
    #[cfg(target_os = "macos")]
    {
        assert_eq!(out.errors.len(), 1, "{out:?}");
        fs::remove_file(dest.join("x:stream")).unwrap();
    }
    #[cfg(windows)]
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
        #[cfg(target_os = "macos")]
        let file = File::open(p).unwrap();
        #[cfg(windows)]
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
    let ticks = crate::list::stat(&src.join("zero")).unwrap().modified;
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
            let entry = crate::list::stat(&base.join(item)).unwrap();
            (entry.modified, entry.created)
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
        "..\\up2",
        // Ordinary names elsewhere.
        #[cfg(windows)]
        "x:ads",
        #[cfg(windows)]
        "NUL",
        #[cfg(windows)]
        "dot.",
        #[cfg(windows)]
        "sp ",
        #[cfg(windows)]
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

#[cfg(windows)]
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
    #[cfg(target_os = "macos")]
    let lock = |name: &str| macos::chmod("000", &t.path().join(name));
    #[cfg(windows)]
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

    // The same with files that are not in folders.
    let names: Vec<String> = (0..200).map(|i| format!("f{i}.txt")).collect();
    let items: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), n.as_bytes())).collect();
    let zip = zip_in(&t, &items);
    let dest = t.path().join("flat");
    fs::create_dir(&dest).unwrap();
    let handles = [(); 2].map(|()| start_extract(zip.clone(), dest.clone(), None, no_wake()));
    for h in &handles {
        let out = finish(h);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        assert_eq!(created(&out).len(), 200);
    }
    let mut contents: Vec<_> = tree(&dest).into_values().flatten().collect();
    contents.sort();
    let mut expected: Vec<_> = names.iter().map(|n| n.as_bytes().to_vec()).collect();
    expected.extend(expected.clone());
    expected.sort();
    assert_eq!(contents, expected);
}

/// Runs `action` once, in the middle of the first file: after its first chunk has been read, and before the next one is.
fn in_the_middle(action: impl Fn() + Send + Sync + 'static) -> Wake {
    let calls = AtomicUsize::new(0);
    Arc::new(move || match calls.fetch_add(1, Ordering::Relaxed) {
        // The total is known now. Makes the next progress report due at once.
        0 => std::thread::sleep(Duration::from_millis(50)),
        1 => action(),
        _ => {}
    })
}

fn overwrite(mut file: &File, at: u64) {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(at)).unwrap();
    file.write_all(b"new").unwrap();
}

/// Compressed in memory, and in blocks.
#[test]
fn files_that_change_while_they_are_compressed_are_left_out_and_reported() {
    let t = tempfile::tempdir().unwrap();
    let (src, other) = (t.path().join("src"), t.path().join("other"));
    fs::write(&other, noise(5 << 20)).unwrap();
    let changes: [fn(&File); 3] = [
        |f| f.set_len(300_000).unwrap(),
        |f| f.set_len(20 << 20).unwrap(),
        |f| overwrite(f, 2 << 20),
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
                // Nothing in the archive is in the way of other programs.
                #[cfg(target_os = "macos")]
                macos::run("/usr/bin/unzip", &["-tq"], &zip);
                let dest = t.path().join(format!("{i}"));
                assert!(extract(&zip, &dest, None).errors.is_empty());
                assert!(fs::read(dest.join("other")).unwrap() == fs::read(&other).unwrap());
            } else {
                assert!(!zip.exists(), "nothing is left to compress");
            }
        }
    }
}

#[test]
fn files_that_others_only_look_at_are_not_reported_as_changed() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    for size in [3 << 20, 10 << 20] {
        let data = noise(size);
        fs::write(&src, &data).unwrap();
        let path = src.clone();
        // Read by somebody else, who also changes what does not belong to the content.
        let wake = in_the_middle(move || {
            assert_eq!(fs::read(&path).unwrap().len(), size);
            let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            let accessed = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
            file.set_times(fs::FileTimes::new().set_accessed(accessed))
                .unwrap();
            let mut permissions = path.metadata().unwrap().permissions();
            permissions.set_readonly(true);
            fs::set_permissions(&path, permissions).unwrap();
        });
        let zip = t.path().join(format!("{size}.zip"));
        let out = finish(&start_compress(vec![src.clone()], zip.clone(), wake));
        assert!(out.errors.is_empty(), "{out:?}");
        let dest = t.path().join(format!("{size}"));
        assert!(extract(&zip, &dest, None).errors.is_empty());
        assert!(fs::read(dest.join("src")).unwrap() == data);
        assert!(src.metadata().unwrap().permissions().readonly());
        fs::remove_file(&src).unwrap();
    }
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
        .args(["--exact", "archive::tests::writing::child_process"])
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

/// Small files have their final name from the start.
#[cfg(windows)]
#[test]
fn a_killed_process_leaves_no_small_files_unfinished() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let target = d.join("target");
    fs::create_dir(&target).unwrap();
    let data = noise(900_000);
    fs::write(d.join("big.zip"), zip_bytes(&[("small", &data)])).unwrap();
    killed("extract", d);
    // Gone when the last one closes it, which may be a virus scanner.
    let start = std::time::Instant::now();
    while !keys(&target).is_empty() && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(keys(&target), [""; 0]);
    assert!(extract(&d.join("big.zip"), &target, None).errors.is_empty());
    assert!(fs::read(target.join("small")).unwrap() == data);
}

#[cfg(windows)]
#[test]
fn small_files_stay_although_others_have_them_open() {
    let t = tempfile::tempdir().unwrap();
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let data = noise(900_000);
    let zip = zip_in(&t, &[("small", &data)]);
    let path = dest.join("small");
    // Like a virus scanner: opened while it is being written, and closed long after.
    let (reader_tx, reader) = crossbeam_channel::bounded(1);
    let seen = path.clone();
    let wake = in_the_middle(move || reader_tx.send(File::open(&seen).unwrap()).unwrap());
    let out = finish(&start_extract(zip, dest.clone(), None, wake));
    assert!(out.errors.is_empty(), "{out:?}");
    let reader = reader.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(fs::read(&path).unwrap() == data);
    drop(reader);
    assert!(fs::read(&path).unwrap() == data);
    assert_eq!(keys(&dest), ["small"]);
}

/// As on a disk that does not support it, small files are written in the simple way.
#[cfg(windows)]
#[test]
fn small_files_where_nothing_may_be_deleted() {
    let t = tempfile::tempdir().unwrap();
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    let icacls = |args: &[&str]| {
        let mut command = std::process::Command::new("icacls");
        let out = command.arg(&dest).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    icacls(&["/deny", "*S-1-1-0:(OI)(CI)(DE,DC)"]);
    let zip = zip_in(&t, &[("one", b"1"), ("folder/two", b"2")]);
    let can_keep = temporary::Vanishing::can_keep(&folder::Folder::open(&dest).unwrap());
    let out = extract(&zip, &dest, None);
    let there = tree(&dest);
    icacls(&["/remove:d", "*S-1-1-0", "/t"]);
    assert!(!can_keep);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(
        there.keys().collect::<Vec<_>>(),
        ["folder", "folder/two", "one"]
    );
    assert_eq!(there["one"].as_deref(), Some(&b"1"[..]));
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
    // Nobody may create files, in this folder only; as in the root of the system drive.
    #[cfg(target_os = "macos")]
    macos::run("chmod", &["+a", "everyone deny add_file"], &dest);
    #[cfg(windows)]
    let icacls = |args: &[&str]| {
        let mut command = std::process::Command::new("icacls");
        let out = command.arg(&dest).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    #[cfg(windows)]
    icacls(&["/deny", "*S-1-1-0:(WD)"]);
    let data = noise(2 << 20);
    let zip = zip_in(&t, &[("folder/big", &data), ("top", &data)]);
    let out = extract(&zip, &dest, None);
    #[cfg(target_os = "macos")]
    macos::run("chmod", &["-N"], &dest);
    #[cfg(windows)]
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert_eq!(out.errors.len(), 1, "{out:?}");
    assert_eq!(created(&out), [dest.join("folder")]);
    assert_eq!(keys(&dest), ["folder", "folder/big"]);
    assert_eq!(fs::read(dest.join("folder/big")).unwrap(), data);
}
