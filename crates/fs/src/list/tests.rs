use super::*;
use std::collections::BTreeSet;
use std::fs;
use std::time::SystemTime;

fn names(entries: &[Entry]) -> BTreeSet<String> {
    entries.iter().map(|e| e.name.to_string()).collect()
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
        let ticks = |t: std::io::Result<SystemTime>| {
            let since = t.unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap();
            fx_core::format::filetime_from_unix(since.as_secs() as i64)
                + u64::from(since.subsec_nanos()) / 100
        };
        assert_eq!(
            (e.is_dir(), e.modified, e.created),
            (m.is_dir(), ticks(m.modified()), ticks(m.created()))
        );
        #[cfg(windows)]
        assert_eq!(
            e.attrs,
            std::os::windows::fs::MetadataExt::file_attributes(&m)
        );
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
    with_sep.push(MAIN_SEPARATOR_STR);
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
