use super::*;
use fx_core::ops::OpOutcome;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

#[cfg(windows)]
mod writing;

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

/// Change a field of every central directory record.
fn patch_directory(bytes: &mut [u8], offset: usize, value: &[u8]) {
    for at in 0..bytes.len() - 46 {
        if bytes[at..at + 4] == *b"PK\x01\x02" {
            bytes[at + offset..at + offset + value.len()].copy_from_slice(value);
        }
    }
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
fn names_without_the_utf8_flag() {
    let t = tempfile::tempdir().unwrap();
    let zip = raw_zip(&t, &[(b"\x8F\xE0\xA8/\xA2\xA5\xE2.txt", None)]);
    assert!(!has_utf8_flag(&zip));
    // As on a Cyrillic system.
    let file = File::open(&zip).unwrap();
    let len = file.metadata().unwrap().len();
    let index = index::Index::read(file, len, &crate::text::CodePage::new(866)).unwrap();
    assert_eq!(&*index.folder("При").unwrap()[0].name, "вет.txt");

    // UTF-8 with the flag missing.
    let mut bytes = zip_bytes(&[("Жук.txt", b"")]);
    bytes[7] &= !8;
    patch_directory(&mut bytes, 8, &[0, 0]);
    fs::write(&zip, bytes).unwrap();
    assert!(!has_utf8_flag(&zip));
    assert_eq!(listed(&zip, ""), ["Жук.txt"]);
}

#[test]
fn symlinks_are_listed_as_links() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("l.zip");
    let mut zip = ZipWriter::new(File::create(&path).unwrap());
    zip.add_symlink("link", "target", SimpleFileOptions::DEFAULT)
        .unwrap();
    zip.finish().unwrap();
    assert!(list(&path, "").unwrap()[0].is_link());
}

#[cfg(target_os = "macos")]
#[test]
fn writing_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let zip = zip_in(&t, &[("one", b"1")]);
    let dest = t.path().join("dest");
    let new = t.path().join("new.zip");
    for handle in [
        start_extract(zip.clone(), dest.clone(), None, no_wake()),
        start_compress(vec![zip], new.clone(), no_wake()),
    ] {
        let out = finish(&handle);
        assert_eq!((out.records.len(), out.errors.len()), (0, 1), "{out:?}");
        assert!(out.errors[0].message.contains("not supported"), "{out:?}");
    }
    assert!(!dest.exists() && !new.exists());
}
