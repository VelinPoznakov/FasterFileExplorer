//! Two different files must both get into the archive, however similar their names are.
#![cfg(windows)]
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::Arc;
use std::time::Duration;
fn go(names: [OsString; 2], dir: &std::path::Path) {
    let sources: Vec<_> = names.iter().map(|n| dir.join(n)).collect();
    for (i, s) in sources.iter().enumerate() {
        std::fs::write(s, format!("content {i}")).unwrap();
    }
    assert_eq!(
        std::fs::read_dir(dir).unwrap().count(),
        2,
        "really two files"
    );
    let out = tempfile::tempdir().unwrap();
    let zip = out.path().join("x.zip");
    let h = fx_fs::archive::start_compress(sources, zip.clone(), Arc::new(|| {}));
    let o = h.outcome.recv_timeout(Duration::from_secs(30)).unwrap();
    let n = fx_fs::archive::list(&zip, "").unwrap().len();
    println!("in archive: {n}, errors: {:?}", o.errors);
    assert!(n == 2 || !o.errors.is_empty(), "left out without a word");
}
#[test]
fn names_with_lone_surrogates() {
    let d = tempfile::tempdir().unwrap();
    go(
        [
            OsString::from_wide(&[0xD800, 0x61]),
            OsString::from_wide(&[0xD801, 0x61]),
        ],
        d.path(),
    );
}
#[test]
fn case_sensitive_folder() {
    let d = tempfile::tempdir().unwrap();
    let r = std::process::Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo"])
        .arg(d.path())
        .arg("enable")
        .output()
        .unwrap();
    if !r.status.success() {
        println!("skipped: {}", String::from_utf8_lossy(&r.stdout));
        return;
    }
    go(["a.txt".into(), "A.txt".into()], d.path());
}
#[test]
fn nested() {
    let d = tempfile::tempdir().unwrap();
    let f = d.path().join("f");
    std::fs::create_dir(&f).unwrap();
    for u in [0xD800u16, 0xD801] {
        std::fs::write(f.join(OsString::from_wide(&[u, 0x61])), "x").unwrap();
    }
    let zip = d.path().join("x.zip");
    let h = fx_fs::archive::start_compress(vec![f], zip.clone(), Arc::new(|| {}));
    let o = h.outcome.recv_timeout(Duration::from_secs(30)).unwrap();
    let n = fx_fs::archive::list(&zip, "f").unwrap().len();
    println!("nested: {n} errors {:?}", o.errors);
    assert!(n == 2 || !o.errors.is_empty());
}
