use super::*;
use std::collections::BTreeSet;
use std::fs;

fn names(entries: &[Entry]) -> BTreeSet<String> {
    entries.iter().map(|e| e.name.to_string()).collect()
}

fn record(name: &[u16], attrs: u32, size: i64, ea: u32, next: u32) -> Vec<u8> {
    let mut r = Vec::new();
    r.extend(next.to_ne_bytes());
    r.extend(0u32.to_ne_bytes());
    for t in [11i64, 12, 13, 14, size, 4096] {
        r.extend(t.to_ne_bytes());
    }
    r.extend(attrs.to_ne_bytes());
    r.extend((name.len() as u32 * 2).to_ne_bytes());
    r.extend(ea.to_ne_bytes());
    r.extend(name.iter().flat_map(|c| c.to_ne_bytes()));
    r.resize(r.len().next_multiple_of(8), 0);
    r
}

fn chain(records: &[(&str, u32, i64, u32)]) -> DirBuffer {
    let mut bytes = Vec::new();
    for (i, (name, attrs, size, ea)) in records.iter().enumerate() {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut r = record(&units, *attrs, *size, *ea, 0);
        if i + 1 < records.len() {
            let len = r.len() as u32;
            r[..4].copy_from_slice(&len.to_ne_bytes());
        }
        bytes.extend(r);
    }
    buffer(&bytes)
}

fn buffer(bytes: &[u8]) -> DirBuffer {
    let mut padded = bytes.to_vec();
    padded.resize(bytes.len().next_multiple_of(8), 0);
    DirBuffer(
        padded
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| u64::from_ne_bytes(*c))
            .collect(),
    )
}

#[test]
fn parser_reads_all_fields_and_skips_dots() {
    let b = chain(&[
        (".", 0x10, 0, 0),
        ("..", 0x10, 0, 0),
        ("..x", 0x20, 5_000_000_000, 77),
        ("дир", 0x10, 4096, 0),
        ("link", 0x410, 0, 0xA000_0003),
    ]);
    let got: Vec<_> = Records::new(b.bytes()).collect();
    assert_eq!(got.len(), 3);
    assert_eq!(String::from_utf16_lossy(got[0].name), "..x");
    assert_eq!(
        (got[0].size, got[0].created, got[0].modified),
        (5_000_000_000, 11, 13)
    );
    assert_eq!(
        got[0].reparse_tag, 0,
        "EaSize of a normal file is not a tag"
    );
    assert_eq!(got[1].size, 0, "folders have no size");
    assert_eq!(&*got[1].to_entry().name, "дир");
    assert!(got[2].to_entry().is_link());
}

#[test]
fn parser_survives_garbage() {
    assert_eq!(Records::new(&[]).count(), 0);
    let name: Vec<u16> = "abc".encode_utf16().collect();
    // Name longer than the buffer.
    let mut r = record(&name, 0x20, 1, 0, 0);
    r[60..64].copy_from_slice(&u32::MAX.to_ne_bytes());
    assert_eq!(Records::new(buffer(&r).bytes()).count(), 0);
    // Next offset beyond the end: the record itself is still good.
    let r = record(&name, 0x20, 1, 0, 100_000);
    assert_eq!(Records::new(buffer(&r).bytes()).count(), 1);
    // Misaligned next offset and odd name length must not read unaligned.
    let r = record(&name, 0x20, 1, 0, 1);
    assert!(Records::new(buffer(&r).bytes()).count() <= 2);
    let mut r = record(&name, 0x20, 1, 0, 0);
    r[60..64].copy_from_slice(&5u32.to_ne_bytes());
    assert_eq!(Records::new(buffer(&r).bytes()).count(), 0);
    // Negative times and sizes.
    let mut r = record(&name, 0x20, -1, 0, 0);
    r[24..32].copy_from_slice(&(-5i64).to_ne_bytes());
    let b = buffer(&r);
    let e = Records::new(b.bytes()).next().unwrap();
    assert_eq!((e.size, e.modified), (0, 0));
}

#[test]
fn verbatim_forms() {
    let v = |s: &str| {
        verbatim(Path::new(s))
            .into_os_string()
            .into_string()
            .unwrap()
    };
    assert_eq!(v(r"C:\a\b"), r"\\?\C:\a\b");
    assert_eq!(v(r"C:\"), r"\\?\C:\");
    assert_eq!(v("C:"), r"\\?\C:\");
    assert_eq!(v("C:/a//b/"), r"\\?\C:\a\b");
    assert_eq!(v(r"C:\a\.\b\..\c"), r"\\?\C:\a\c");
    assert_eq!(v(r"C:\..\..\x"), r"\\?\C:\x");
    assert_eq!(v(r"C:\trailing. \dot."), r"\\?\C:\trailing. \dot.");
    assert_eq!(v(r"\\server\share\x"), r"\\?\UNC\server\share\x");
    assert_eq!(v(r"\\server\share"), r"\\?\UNC\server\share");
    assert_eq!(v(r"\\server\share\..\..\y"), r"\\?\UNC\server\share\y");
    assert_eq!(v("//server/share/a/b"), r"\\?\UNC\server\share\a\b");
    assert_eq!(v(r"\\?\C:\a/b\..\c"), r"\\?\C:\a/b\..\c");
    assert_eq!(v(r"\\?\UNC\s\h\a"), r"\\?\UNC\s\h\a");
    assert_eq!(v(r"\\.\PhysicalDrive0"), r"\\.\PhysicalDrive0");
    assert_eq!(v("NUL"), r"\\.\NUL");
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(
        verbatim(Path::new("rel/x")),
        verbatim(&cwd.join("rel").join("x"))
    );
}

#[test]
fn lists_files_folders_and_metadata() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("Файл.txt"), b"12345").unwrap();
    fs::write(t.path().join("a.bin"), vec![0; 100_000]).unwrap();
    fs::create_dir(t.path().join("Sub")).unwrap();
    let all = read_all(t.path()).unwrap();
    assert_eq!(
        names(&all),
        ["Sub", "a.bin", "Файл.txt"].map(String::from).into()
    );
    for e in &all {
        let m = fs::symlink_metadata(e.path(t.path())).unwrap();
        use std::os::windows::fs::MetadataExt;
        assert_eq!(
            (e.is_dir(), e.modified, e.created),
            (m.is_dir(), m.last_write_time(), m.creation_time())
        );
        assert_eq!(e.attrs, m.file_attributes());
        assert_eq!(e.size, if e.is_dir() { 0 } else { m.len() });
        assert!(e.parent.is_none() && e.raw_name.is_none());
    }
}

#[test]
fn batches_are_early_complete_and_unique() {
    let t = tempfile::tempdir().unwrap();
    for i in 0..3000 {
        fs::write(
            t.path().join(format!("file with a longer name {i}.txt")),
            b"",
        )
        .unwrap();
    }
    let mut batches = Vec::new();
    list_dir(t.path(), &CancelToken::new(), &mut |b| batches.push(b)).unwrap();
    assert!(!batches[0].is_empty() && batches[0].len() <= 256);
    assert!(batches.iter().all(|b| !b.is_empty()));
    let all: Vec<Entry> = batches.concat();
    assert_eq!(all.len(), 3000);
    assert_eq!(names(&all).len(), 3000);

    let mut found = 0;
    enumerate_find(t.path(), &|| false, &mut |c| found += c.count()).unwrap();
    assert_eq!(found, 3000);

    let cancel = CancelToken::new();
    let mut seen = 0;
    list_dir(t.path(), &cancel, &mut |b| {
        seen += b.len();
        cancel.cancel();
    })
    .unwrap();
    assert!((1..3000).contains(&seen), "{seen}");
}

#[test]
fn empty_missing_and_non_directory() {
    let t = tempfile::tempdir().unwrap();
    assert!(read_all(t.path()).unwrap().is_empty());
    assert_eq!(
        read_all(&t.path().join("nope")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let f = t.path().join("f.txt");
    fs::write(&f, b"x").unwrap();
    assert_eq!(
        read_all(&f).unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
    assert!(read_all(Path::new("C:\\bad\0name")).is_err());
}

#[test]
fn drive_root_and_access_denied() {
    let root = std::env::var("SystemDrive").unwrap() + "\\";
    let all = read_all(Path::new(&root)).unwrap();
    assert!(
        names(&all)
            .iter()
            .any(|n| n.eq_ignore_ascii_case("windows"))
    );
    // Its ACL shuts out everybody but SYSTEM, administrators included.
    let svi = Path::new(&root).join("System Volume Information");
    assert_eq!(
        read_all(&svi).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );

    let e = stat(Path::new(&root)).unwrap();
    assert!(e.is_dir());
    assert_eq!(*e.name, *root);
}

#[test]
fn long_paths_and_odd_names() {
    let t = tempfile::tempdir().unwrap();
    let mut deep = t.path().to_path_buf();
    for _ in 0..8 {
        deep.push("d".repeat(100));
    }
    fs::create_dir_all(verbatim(&deep)).unwrap();
    // Unpaired surrogate, and a trailing dot which plain Win32 paths cannot address.
    let lone = OsString::from_wide(&[0x61, 0xD800, 0x62]);
    fs::write(verbatim(&deep).join(&lone), b"abc").unwrap();
    fs::write(verbatim(&deep).join("dot."), b"abcd").unwrap();
    let all = read_all(&deep).unwrap();
    assert_eq!(all.len(), 2);
    let odd = all.iter().find(|e| e.raw_name.is_some()).unwrap();
    assert_eq!(odd.os_name(), lone);
    assert_eq!(stat(&odd.path(&deep)).unwrap().size, 3);
    assert_eq!(stat(&child(&deep, OsStr::new("dot."))).unwrap().size, 4);
}

#[test]
fn stat_gives_disk_casing_and_does_not_glob() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("CamelCase.TXT"), b"hello").unwrap();
    let e = stat(&t.path().join("camelcase.txt")).unwrap();
    assert_eq!((&*e.name, e.size), ("CamelCase.TXT", 5));
    assert!(stat(&t.path().join("*")).is_err());
    assert!(stat(&t.path().join("Camel?ase.TXT")).is_err());
    assert_eq!(
        stat(&t.path().join("zzz")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    let mut with_sep = t.path().as_os_str().to_owned();
    with_sep.push("\\");
    let dir = stat(Path::new(&with_sep)).unwrap();
    assert!(dir.is_dir());
    assert_eq!(Some(dir.os_name()), t.path().file_name());
}

#[test]
fn stat_sees_growth_of_a_file_still_open() {
    use std::io::Write;
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("log.txt");
    let mut f = fs::File::create(&p).unwrap();
    f.write_all(&[b'x'; 1234]).unwrap();
    assert_eq!(stat(&p).unwrap().size, 1234);
}

#[test]
fn junctions_are_links_and_can_be_listed() {
    let t = tempfile::tempdir().unwrap();
    let real = t.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("inside.txt"), b"1").unwrap();
    let link = t.path().join("junction");
    crate::testing::junction(&link, &real);
    let all = read_all(t.path()).unwrap();
    let j = all.iter().find(|e| &*e.name == "junction").unwrap();
    assert!(j.is_dir() && j.is_link());
    assert!(stat(&link).unwrap().is_link());
    assert_eq!(
        names(&read_all(&link).unwrap()),
        ["inside.txt".to_string()].into()
    );
}
