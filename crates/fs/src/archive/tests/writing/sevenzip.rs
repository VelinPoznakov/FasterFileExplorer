//! .7z files: some written by the library with all of its methods, others by hand, to have every byte under control.
use super::*;
use crate::archive::sevenzip::tests::PANIC;
use crate::archive::sevenzip::{SIGNATURE, TOO_MUCH_MEMORY};
use fx_core::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_REPARSE_POINT};
use sevenz_rust2::encoder_options::{DeltaOptions, Lzma2Options};
use sevenz_rust2::{
    ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, NtTime, SourceReader,
};
use std::ops::Range;

const COPY: &[u8] = &[0x01, 0x00];
const AES: &[u8] = &[0x24, 0x06, 0xF1, 0x07, 0x01, 0x02, 0x13, 0x00];

#[derive(Clone, Copy, Default)]
struct Raw<'a> {
    name: &'a str,
    /// `None` = folder
    content: Option<&'a [u8]>,
    attributes: u32,
    modified: u64,
    deletion: bool,
    /// Instead of the right one.
    checksum: Option<u32>,
}

fn file<'a>(name: &'a str, content: &'a [u8]) -> Raw<'a> {
    Raw {
        name,
        content: Some(content),
        ..Raw::default()
    }
}

fn folder(name: &str) -> Raw<'_> {
    Raw {
        name,
        ..Raw::default()
    }
}

fn number(out: &mut Vec<u8>, n: usize) {
    if n < 0x80 {
        out.push(n as u8);
    } else {
        out.push(0xFF);
        out.extend((n as u64).to_le_bytes());
    }
}

fn bits(values: impl Iterator<Item = bool>) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, set) in values.enumerate() {
        if i % 8 == 0 {
            out.push(0);
        }
        out[i / 8] |= u8::from(set) << (7 - i % 8);
    }
    out
}

/// Signature and start header around the packed data and the directory.
fn wrapped(packed: &[u8], directory: &[u8]) -> Vec<u8> {
    let mut out = [&SIGNATURE[..], &[0, 4], &[0; 4]].concat();
    out.extend((packed.len() as u64).to_le_bytes());
    out.extend((directory.len() as u64).to_le_bytes());
    out.extend([0; 4]);
    out.extend(packed);
    out.extend(directory);
    seal(&mut out);
    out
}

/// Make the checksums of the directory and the start header right, so that what is in them is read.
fn seal(data: &mut [u8]) {
    let number = |at: usize| {
        let bytes = data.get(at..at + 8)?.try_into().ok()?;
        usize::try_from(u64::from_le_bytes(bytes)).ok()
    };
    let directory = number(12).zip(number(20)).and_then(|(offset, len)| {
        let start = offset.checked_add(32)?;
        data.get(start..start.checked_add(len)?)
    });
    let Some(sum) = directory.map(crc32) else {
        return;
    };
    data[28..32].copy_from_slice(&sum.to_le_bytes());
    let sum = crc32(&data[12..32]);
    data[8..12].copy_from_slice(&sum.to_le_bytes());
}

/// "Pack info" and "unpack info" for blocks of these sizes with the same coder.
fn streams(coder: &[u8], sizes: &[usize]) -> Vec<u8> {
    let mut out = vec![0x06, 0];
    number(&mut out, sizes.len());
    out.push(0x09);
    sizes.iter().for_each(|s| number(&mut out, *s));
    out.extend([0, 0x07, 0x0B]);
    number(&mut out, sizes.len());
    out.push(0);
    for _ in sizes {
        out.push(1);
        out.extend(coder);
    }
    out.push(0x0C);
    sizes.iter().for_each(|s| number(&mut out, *s));
    out.push(0);
    out
}

fn is_stored(raw: &&Raw) -> bool {
    raw.content.is_some_and(|c| !c.is_empty())
}

/// An archive with these blocks. The content is not really packed, whatever `coder` says.
fn by_hand(coder: &[u8], blocks: &[&[Raw]]) -> Vec<u8> {
    let items: Vec<Raw> = blocks.concat();
    let mut packed = Vec::new();
    let mut sizes = Vec::new();
    let mut directory = vec![0x01];
    for block in blocks {
        let start = packed.len();
        block
            .iter()
            .for_each(|raw| packed.extend(raw.content.unwrap_or_default()));
        sizes.push(packed.len() - start);
    }
    if !packed.is_empty() {
        directory.push(0x04);
        directory.extend(streams(coder, &sizes));
        directory.extend([0x08, 0x0D]);
        for block in blocks {
            number(&mut directory, block.iter().filter(is_stored).count());
        }
        directory.push(0x09);
        for block in blocks {
            let stored: Vec<usize> = block
                .iter()
                .filter(is_stored)
                .map(|raw| raw.content.unwrap().len())
                .collect();
            for size in &stored[..stored.len() - 1] {
                number(&mut directory, *size);
            }
        }
        directory.extend([0x0A, 1]);
        for raw in items.iter().filter(is_stored) {
            let sum = raw.checksum.unwrap_or_else(|| crc32(raw.content.unwrap()));
            directory.extend(sum.to_le_bytes());
        }
        directory.extend([0, 0]);
    }
    directory.push(0x05);
    number(&mut directory, items.len());
    let mut property = |id: u8, data: Vec<u8>| {
        directory.push(id);
        number(&mut directory, data.len());
        directory.extend(data);
    };
    property(0x0E, bits(items.iter().map(|raw| !is_stored(&raw))));
    let empty = || items.iter().filter(|raw| !is_stored(raw));
    property(0x0F, bits(empty().map(|raw| raw.content.is_some())));
    property(0x10, bits(empty().map(|raw| raw.deletion)));
    let mut names = vec![0];
    for raw in &items {
        for unit in raw.name.encode_utf16().chain([0]) {
            names.extend(unit.to_le_bytes());
        }
    }
    property(0x11, names);
    let times = items.iter().flat_map(|raw| raw.modified.to_le_bytes());
    property(0x14, [1, 0].into_iter().chain(times).collect());
    let attributes = items.iter().flat_map(|raw| raw.attributes.to_le_bytes());
    property(0x15, [1, 0].into_iter().chain(attributes).collect());
    directory.extend([0, 0]);
    wrapped(&packed, &directory)
}

/// Written by the library, each slice as one block.
fn by_library(methods: &[EncoderConfiguration], blocks: &[&[(&str, &[u8])]]) -> Vec<u8> {
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    writer.set_content_methods(methods.to_vec());
    for block in blocks {
        let entries = block
            .iter()
            .map(|(name, _)| ArchiveEntry {
                last_modified_date: NtTime::new(TIME),
                has_last_modified_date: true,
                ..ArchiveEntry::new_file(name)
            })
            .collect();
        let contents = block
            .iter()
            .map(|(_, content)| SourceReader::new(*content))
            .collect();
        writer.push_archive_entries(entries, contents).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

const TIME: u64 = 130_000_000_001_234_567;

fn lzma2() -> Vec<EncoderConfiguration> {
    vec![EncoderMethod::LZMA2.into()]
}

fn saved(dir: &TempDir, data: &[u8]) -> PathBuf {
    let path = dir.path().join("test.7z");
    fs::write(&path, data).unwrap();
    path
}

fn messages(outcome: &OpOutcome) -> Vec<(String, &str)> {
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    let mut all: Vec<_> = outcome
        .errors
        .iter()
        .map(|e| (name(&e.path), e.message.as_str()))
        .collect();
    all.sort();
    all
}

/// Looks like a program: many calls with addresses.
fn program(len: usize) -> Vec<u8> {
    (0..len as u32 / 8)
        .flat_map(|i| [0xE8, i as u8, (i >> 8) as u8, 0, 0, 0x90, i as u8 / 3, 0x55])
        .collect()
}

#[test]
fn all_methods() {
    let (text, program, noise) = (
        "some text that packs well ".repeat(9000),
        program(1_400_000),
        noise(300_001),
    );
    let files: [(&str, &[u8]); 5] = [
        ("Документи/текст.txt", text.as_bytes()),
        ("Документи/deep/program.exe", &program),
        ("noise", &noise),
        ("one", b"1"),
        ("last.txt", text.as_bytes()),
    ];
    let mut small_dictionary = Lzma2Options::from_level(1);
    small_dictionary.set_dictionary_size(64 * 1024);
    let methods: [Vec<EncoderConfiguration>; 12] = [
        vec![EncoderMethod::COPY.into()],
        vec![EncoderMethod::LZMA.into()],
        lzma2(),
        vec![EncoderConfiguration::new(EncoderMethod::LZMA2).with_options(small_dictionary.into())],
        vec![EncoderMethod::PPMD.into()],
        vec![EncoderMethod::BZIP2.into()],
        vec![EncoderMethod::DEFLATE.into()],
        vec![
            EncoderMethod::BCJ_X86_FILTER.into(),
            EncoderMethod::LZMA2.into(),
        ],
        vec![
            EncoderMethod::BCJ_X86_FILTER.into(),
            EncoderMethod::LZMA.into(),
        ],
        vec![
            EncoderMethod::BCJ_ARM64_FILTER.into(),
            EncoderMethod::LZMA2.into(),
        ],
        vec![
            EncoderConfiguration::new(EncoderMethod::DELTA_FILTER)
                .with_options(DeltaOptions::from_distance(4).into()),
            EncoderMethod::LZMA2.into(),
        ],
        vec![
            EncoderMethod::BCJ_X86_FILTER.into(),
            EncoderMethod::PPMD.into(),
        ],
    ];
    for methods in methods {
        let name = format!("{:?}", methods.iter().map(|m| m.method).collect::<Vec<_>>());
        // Everything in one block, and each file in its own.
        let single: Vec<&[(&str, &[u8])]> = files.chunks(1).collect();
        for blocks in [&[&files[..]][..], &single] {
            let t = tempfile::tempdir().unwrap();
            let archive = saved(&t, &by_library(&methods, blocks));
            assert_eq!(
                listed(&archive, ""),
                ["last.txt", "noise", "one", "Документи/"]
            );
            assert_eq!(listed(&archive, "Документи"), ["deep/", "текст.txt"]);
            let noise = &list(&archive, "").unwrap()[1];
            assert_eq!((&*noise.name, noise.size), ("noise", 300_001));
            assert_eq!(noise.modified, TIME);

            let dest = t.path().join("dest");
            fs::create_dir(&dest).unwrap();
            let out = extract(&archive, &dest, None);
            assert!(out.errors.is_empty(), "{name}: {out:?}");
            assert_eq!(created(&out).len(), 4);
            let found = tree(&dest);
            for (path, content) in files {
                assert!(found[path].as_deref() == Some(content), "{name}: {path}");
                let modified = crate::list::stat(&dest.join(path)).unwrap().modified;
                assert_eq!(modified, TIME, "{name}: {path}");
            }
            assert_eq!(found.len(), files.len() + 2);
        }
    }
}

/// Written by a different program.
#[test]
fn an_archive_from_the_tar_of_windows() {
    let t = tempfile::tempdir().unwrap();
    let data = include_bytes!("../../../../tests/data/tar-of-windows.7z");
    let archive = saved(&t, data);
    assert_eq!(listed(&archive, ""), ["docs/"]);
    let docs = ["deep/", "empty/", "text.txt", "zero"];
    assert_eq!(listed(&archive, "docs"), docs);
    // 17 May 2020, 10:20:30 UTC
    let time = 132_341_844_300_000_000;
    let mut entries = list(&archive, "docs").unwrap();
    assert!(entries.iter().all(|e| e.modified == time));
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!((&*entries[2].name, entries[2].size), ("text.txt", 14));
    let read_only = entries.iter().map(|e| e.attrs & ATTR_READONLY != 0);
    assert!(read_only.eq([false, false, false, true]));

    let dest = t.path().join("dest");
    let out = extract(&archive, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    let files = tree(&dest);
    assert_eq!(files.len(), 6);
    assert_eq!(files["docs/deep/x.txt"].as_deref(), Some(&b"content"[..]));
    assert_eq!(
        files["docs/text.txt"].as_deref(),
        Some("Здравей".as_bytes())
    );
    for name in ["docs", "docs/empty", "docs/zero", "docs/text.txt"] {
        assert_eq!(crate::list::stat(&dest.join(name)).unwrap().modified, time);
    }
}

/// Four streams that are read in turns.
#[test]
fn programs_packed_with_bcj2() {
    let content = vec![0x33; 300_000];
    let range_coder = [0; 5];
    let mut directory = vec![0x01, 0x04, 0x06, 0, 4, 0x09];
    for size in [content.len(), 0, 0, range_coder.len()] {
        number(&mut directory, size);
    }
    // One coder with four streams in and one out, all of them from the file.
    directory.extend([0, 0x07, 0x0B, 1, 0, 1, 0x14, 0x03, 0x03, 0x01, 0x1B, 4, 1]);
    directory.extend([0, 1, 2, 3, 0x0C]);
    number(&mut directory, content.len());
    directory.extend([0, 0x08, 0x0A, 1]);
    directory.extend(crc32(&content).to_le_bytes());
    directory.extend([0, 0, 0x05, 1, 0x11, 5, 0, b'x', 0, 0, 0, 0, 0]);
    let packed = [&content[..], &range_coder].concat();
    let t = tempfile::tempdir().unwrap();
    let archive = saved(&t, &wrapped(&packed, &directory));
    let dest = t.path().join("dest");
    let out = extract(&archive, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert!(fs::read(dest.join("x")).unwrap() == content);
}

#[test]
fn attributes_and_kinds() {
    let t = tempfile::tempdir().unwrap();
    let unix = |mode: u32| 0x8000 | mode << 16;
    let with = |raw: Raw<'static>, attributes| Raw { attributes, ..raw };
    let big: &[u8] = &[7; 20_000];
    let items = [
        with(
            file("hidden", b"1"),
            ATTR_HIDDEN | ATTR_READONLY | ATTR_ARCHIVE | 0x2000,
        ),
        with(file("unix", b"2"), unix(0o100_755)),
        with(file("link", b"C:\\Windows"), unix(0o120_777)),
        with(file("windows link", b"C:\\Windows"), ATTR_REPARSE_POINT),
        // Also on files that are not links, for example where the disk stores equal ones only once.
        with(file("deduplicated", big), ATTR_REPARSE_POINT),
        file("nothing", b""),
        folder("empty"),
        Raw {
            modified: TIME,
            ..folder("dated")
        },
        Raw {
            modified: u64::MAX,
            ..file("strange time", b"3")
        },
        Raw {
            deletion: true,
            ..file("deleted", b"")
        },
        Raw {
            deletion: true,
            ..folder("deleted too")
        },
    ];
    let archive = saved(&t, &by_hand(COPY, &[&items]));
    let entries = list(&archive, "").unwrap();
    let get = |name: &str| entries.iter().find(|e| &*e.name == name).unwrap();
    assert_eq!(entries.len(), 9);
    assert_eq!(
        get("hidden").attrs,
        ATTR_HIDDEN | ATTR_READONLY | ATTR_ARCHIVE
    );
    assert_eq!(get("unix").attrs, 0);
    let links = entries.iter().filter(|e| e.is_link()).count();
    assert!(get("link").is_link() && get("windows link").is_link() && links == 2);
    assert!(get("empty").is_dir() && !get("nothing").is_dir());
    assert_eq!(
        (get("dated").modified, get("strange time").modified),
        (TIME, 0)
    );

    let dest = t.path().join("dest");
    let out = extract(&archive, &dest, None);
    let link = "Skipped: symbolic links are not extracted";
    let deleted = "Skipped: the archive only says that this item is to be deleted";
    assert_eq!(
        messages(&out),
        [
            ("deleted", deleted),
            ("deleted too", deleted),
            ("link", link),
            ("windows link", link)
        ]
        .map(|(n, m)| (n.to_owned(), m))
    );
    assert_eq!(
        keys(&dest),
        [
            "dated",
            "deduplicated",
            "empty",
            "hidden",
            "nothing",
            "strange time",
            "unix"
        ]
    );
    assert_eq!(
        crate::list::stat(&dest.join("dated")).unwrap().modified,
        TIME
    );
}

#[test]
fn hostile_names_cannot_escape() {
    let t = tempfile::tempdir().unwrap();
    let bad = [
        "../up",
        "a/../../up",
        "/abs",
        "\\abs2",
        "C:\\Windows\\x",
        "..\\up2",
        "",
        #[cfg(windows)]
        "x:ads",
        #[cfg(windows)]
        "NUL",
        #[cfg(windows)]
        "dot.",
    ];
    let mut items: Vec<Raw> = bad.iter().map(|n| file(n, b"evil")).collect();
    items.push(file("good/fine.txt", b"ok"));
    items.extend([folder("../folder"), file("../empty", b"")]);
    let archive = saved(&t, &by_hand(COPY, &[&items]));
    assert_eq!(listed(&archive, "good"), ["fine.txt"]);
    let dest = t.path().join("inner/dest");
    let out = extract(&archive, &dest, None);
    assert_eq!(out.errors.len(), bad.len() + 2, "{out:?}");
    assert!(out.errors.iter().all(|e| e.path.starts_with(&archive)));
    assert_eq!(
        keys(t.path()),
        [
            "inner",
            "inner/dest",
            "inner/dest/good",
            "inner/dest/good/fine.txt",
            "test.7z"
        ]
    );
    assert_eq!(created(&out), [t.path().join("inner")]);
}

#[test]
fn never_overwrites() {
    let t = tempfile::tempdir().unwrap();
    let large = vec![5; 2 << 20];
    let items = [
        file("Doc.txt", b"new"),
        file("large", &large),
        file("dir/f", b"new"),
        file("same", b"1"),
        file("same", b"2"),
        file("none", b""),
    ];
    let archive = saved(&t, &by_hand(COPY, &[&items]));
    let dest = t.path().join("dest");
    fs::create_dir_all(dest.join("DIR")).unwrap();
    for name in ["doc.txt", "Large", "none"] {
        fs::write(dest.join(name), b"old").unwrap();
    }
    let out = extract(&archive, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    let now = tree(&dest);
    for name in ["doc.txt", "Large", "none"] {
        assert_eq!(now[name].as_deref(), Some(&b"old"[..]));
    }
    assert_eq!(now["Doc (2).txt"].as_deref(), Some(&b"new"[..]));
    assert_eq!(now["dir (2)/f"].as_deref(), Some(&b"new"[..]));
    assert_eq!(now["none (2)"].as_deref(), Some(&b""[..]));
    assert!(now["large (2)"].as_deref() == Some(&large));
    let both = [&now["same"], &now["same (2)"]].map(|c| c.as_deref());
    assert_eq!(both, [Some(&b"1"[..]), Some(&b"2"[..])]);
}

#[test]
fn selected_items_from_the_middle() {
    let t = tempfile::tempdir().unwrap();
    let contents: Vec<Vec<u8>> = (0..60u8)
        .map(|i| vec![i; 10_000 + usize::from(i)])
        .collect();
    let names: Vec<String> = (0..60).map(|i| format!("d{}/f{i}", i / 10)).collect();
    let files: Vec<(&str, &[u8])> = names
        .iter()
        .zip(&contents)
        .map(|(n, c)| (n.as_str(), c.as_slice()))
        .collect();
    let archive = saved(&t, &by_library(&lzma2(), &[&files[..40], &files[40..]]));
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();

    // An item can be wanted for itself and again with its folder.
    let wanted = ["d1", "d1/f12", "d5/f55", "missing"]
        .map(String::from)
        .to_vec();
    let handle = start_extract(archive.clone(), dest.clone(), Some(wanted), no_wake());
    let out = finish(&handle);
    assert_eq!(messages(&out).len(), 1, "{out:?}");
    let now = tree(&dest);
    assert_eq!(now.len(), 1 + 10 + 2);
    for i in 10..20 {
        assert_eq!(now[&format!("d1/f{i}")].as_ref(), Some(&contents[i]));
    }
    assert_eq!(now["f12"].as_ref(), Some(&contents[12]));
    assert_eq!(now["f55"].as_ref(), Some(&contents[55]));
    // The bar shows all that has to be unpacked, but nothing behind the last wanted item of a block.
    let size = |range: Range<usize>| contents[range].iter().map(|c| c.len() as u64).sum::<u64>();
    let progress = handle.progress.lock().clone();
    assert_eq!(progress.total, size(0..20) + size(0..13) + size(40..56));
    assert_eq!(progress.done, progress.total);
}

#[test]
fn a_wrong_checksum_costs_only_that_file() {
    let t = tempfile::tempdir().unwrap();
    let large = vec![5; 2 << 20];
    let wrong = |raw: Raw<'static>| Raw {
        checksum: Some(1),
        ..raw
    };
    let large_wrong = Raw {
        checksum: Some(1),
        ..file("large, wrong", &large)
    };
    let first = [
        file("a", b"1"),
        wrong(file("wrong", b"2")),
        file("dir/b", b"3"),
    ];
    let second = [
        large_wrong,
        file("large", &large),
        wrong(file("last", b"4")),
    ];
    let archive = saved(&t, &by_hand(COPY, &[&first, &second]));
    let dest = t.path().join("dest");
    let out = extract(&archive, &dest, None);
    let message = "The item is damaged: its checksum is wrong";
    assert_eq!(
        messages(&out),
        ["large, wrong", "last", "wrong"].map(|n| (n.to_owned(), message))
    );
    assert_eq!(keys(&dest), ["a", "dir", "dir/b", "large"]);
    // Nobody is told about something wrong in what they do not want.
    let dest = t.path().join("one");
    let out = extract(&archive, &dest, Some(&["dir", "large"]));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(keys(&dest), ["dir", "dir/b", "large"]);
}

#[test]
fn what_cannot_be_reached_is_reported() {
    let t = tempfile::tempdir().unwrap();
    let noise = noise(3_000_000);
    let files: Vec<(&str, &[u8])> = vec![
        ("before", b"before"),
        ("broken", &noise),
        ("behind", b"behind"),
        ("dir/behind too", b"behind"),
    ];
    let mut data = by_library(&lzma2(), &[&files, &[("other block", b"fine")]]);
    // The size of a chunk of data. Everything after it is out of step.
    let header = 1_500_000;
    data[header..header + 400_000].fill(0xFF);
    let archive = saved(&t, &data);
    let dest = t.path().join("dest");
    let handle = start_extract(archive, dest.clone(), None, no_wake());
    let out = finish(&handle);
    let names: Vec<String> = messages(&out).into_iter().map(|m| m.0).collect();
    assert_eq!(names, ["behind", "behind too", "broken"], "{out:?}");
    assert!(messages(&out)[0].1.contains("cannot be reached"), "{out:?}");
    assert_eq!(keys(&dest), ["before", "dir", "other block"]);
    let progress = handle.progress.lock().clone();
    assert_eq!(progress.done, progress.total);
}

#[test]
fn passwords_are_not_supported() {
    let t = tempfile::tempdir().unwrap();
    let items = [file("secret", &[1; 32]), file("dir/secret too", &[2; 32])];
    let archive = saved(&t, &by_hand(AES, &[&items]));
    assert_eq!(listed(&archive, ""), ["dir/", "secret"]);
    let dest = t.path().join("dest");
    let out = extract(&archive, &dest, None);
    let message = "The item is password-protected";
    assert_eq!(
        messages(&out),
        ["secret", "secret too"].map(|n| (n.to_owned(), message))
    );
    assert!(!dest.exists());

    // With the names encrypted as well.
    let mut directory = vec![0x17];
    directory.extend(streams(AES, &[64]));
    directory.push(0);
    let archive = saved(&t, &wrapped(&[9; 64], &directory));
    let message = "The archive is password-protected";
    assert_eq!(list(&archive, "").unwrap_err().to_string(), message);
    let out = extract(&archive, &dest, None);
    assert_eq!(messages(&out), [("test.7z".to_owned(), message)]);
}

#[test]
fn unknown_methods_and_too_much_memory() {
    let t = tempfile::tempdir().unwrap();
    // PPMd takes its memory at once: 3 GB.
    let greedy = [
        &[0x23, 0x03, 0x04, 0x01, 5, 6][..],
        &0xC000_0000u32.to_le_bytes(),
    ]
    .concat();
    let zstd = [0x04, 0x04, 0xF7, 0x11, 0x01];
    for (coder, message) in [
        (
            &greedy[..],
            "Unpacking the archive would need too much memory",
        ),
        (&zstd, "The compression method is not supported"),
    ] {
        let archive = saved(
            &t,
            &by_hand(coder, &[&[file("a", b"abcdefgh"), file("b", b"1")]]),
        );
        assert_eq!(listed(&archive, ""), ["a", "b"]);
        let dest = t.path().join("dest");
        let out = extract(&archive, &dest, None);
        assert_eq!(messages(&out), ["a", "b"].map(|n| (n.to_owned(), message)));
        assert_eq!(keys(&dest), [""; 0]);
    }
}

/// A few KB that say there are millions of items.
#[test]
fn a_huge_directory_is_refused() {
    let count = 20_000_000;
    let mut directory = vec![0x01, 0x05];
    number(&mut directory, count);
    directory.resize(count + 100, 0);
    let t = tempfile::tempdir().unwrap();
    let archive = saved(&t, &with_packed_directory(&directory));
    let error = list(&archive, "").unwrap_err().to_string();
    assert_eq!(error, TOO_MUCH_MEMORY);
}

/// Without content.
fn with_packed_directory(directory: &[u8]) -> Vec<u8> {
    let packed = by_library(&lzma2(), &[&[("x", directory)]]);
    let at = u64::from_le_bytes(packed[12..20].try_into().unwrap()) as usize;
    // Behind the content comes the directory, itself packed.
    let content = &packed[32..32 + at];
    let mut encoded = vec![0x17, 0x06, 0, 1, 0x09];
    number(&mut encoded, content.len());
    encoded.extend([0, 0x07, 0x0B, 1, 0, 1, 0x21, 0x21, 1, 24, 0x0C]);
    number(&mut encoded, directory.len());
    encoded.extend([0, 0]);
    wrapped(content, &encoded)
}

/// All of these folders would need many gigabytes.
#[test]
fn very_many_folders_are_refused() {
    let names: Vec<String> = (0..12_000)
        .map(|i| format!("{i}{}/x", "/a".repeat(250)))
        .collect();
    let items: Vec<Raw> = names.iter().map(|n| file(n, b"")).collect();
    // Without content the directory is all there is.
    let data = with_packed_directory(&by_hand(COPY, &[&items])[32..]);
    assert!(data.len() < 1_000_000, "{}", data.len());
    let t = tempfile::tempdir().unwrap();
    let archive = saved(&t, &data);
    for _ in 0..2 {
        let error = list(&archive, "").unwrap_err().to_string();
        assert_eq!(error, TOO_MUCH_MEMORY);
    }
    let dest = t.path().join("dest");
    let out = extract(&archive, &dest, None);
    assert_eq!(messages(&out), [("test.7z".to_owned(), TOO_MUCH_MEMORY)]);
    assert!(!dest.exists());
    // Far more than in any archive that somebody uses.
    let mut budget = index::Budget::default();
    assert!((0..2_000_000).all(|_| budget.take(100)));
}

/// The library has bugs like everything else, and what it was reading must not just be missing.
#[test]
fn a_panic_is_an_error_of_the_item() {
    let large = vec![5; 2 << 20];
    let bad = |raw: Raw<'static>| Raw {
        checksum: Some(PANIC),
        ..raw
    };
    let bad_large = Raw {
        checksum: Some(PANIC),
        ..file("large", &large)
    };
    let (good, small) = (file("good", b"1"), bad(file("small", b"2")));
    let damaged = "The item is damaged";
    let unreachable = "The archive is damaged, and the item cannot be reached";
    type Case<'a> = (&'a [Raw<'a>], &'a [(&'a str, &'a str)]);
    let cases: [Case; 5] = [
        (&[small], &[("small", damaged)]),
        (&[bad_large], &[("large", damaged)]),
        (&[good, small], &[("small", damaged)]),
        (&[good, bad_large], &[("large", damaged)]),
        (
            &[good, small, file("z", b"3")],
            &[("small", damaged), ("z", unreachable)],
        ),
    ];
    for (items, expected) in cases {
        let t = tempfile::tempdir().unwrap();
        let archive = saved(&t, &by_hand(COPY, &[items]));
        let dest = t.path().join("dest");
        let out = extract(&archive, &dest, None);
        let expected: Vec<_> = expected.iter().map(|(n, m)| (n.to_string(), *m)).collect();
        assert_eq!(messages(&out), expected);
        let left: &[&str] = if items.len() > 1 { &["good"] } else { &[] };
        assert_eq!(keys(&dest), left);
    }
}

/// Not the same as damage: the drive may have been removed.
#[cfg(windows)]
#[test]
fn an_archive_that_cannot_be_read_any_more() {
    use std::io::Read;
    let content = noise(400_000);
    let files: [(&str, &[u8]); 3] = [("a", &content), ("b", b"2"), ("c", b"3")];
    for method in [
        EncoderMethod::COPY,
        EncoderMethod::LZMA,
        EncoderMethod::LZMA2,
        EncoderMethod::PPMD,
        EncoderMethod::BZIP2,
        EncoderMethod::DEFLATE,
    ] {
        let t = tempfile::tempdir().unwrap();
        let archive = saved(&t, &by_library(&[method.into()], &[&files, &files[1..]]));
        let mut attempts = 0;
        let (out, locked) = loop {
            // From here on the directory is known.
            list(&archive, "").unwrap();
            let file = File::open(&archive).unwrap();
            file.lock().unwrap();
            let locked = File::open(&archive).unwrap().read(&mut [0]).unwrap_err();
            let out = extract(&archive, &t.path().join("dest"), None);
            file.unlock().unwrap();
            // Unless the archives of tests that run at the same time have taken its place.
            attempts += 1;
            if messages(&out).len() > 1 || attempts == 50 {
                break (out, locked);
            }
        };
        let locked = locked.to_string();
        let expected = ["a", "b", "b", "c", "c"].map(|n| (n.to_owned(), locked.as_str()));
        assert_eq!(messages(&out), expected, "{method:?}");
    }
}

#[test]
fn claimed_sizes_are_not_trusted() {
    let t = tempfile::tempdir().unwrap();
    let content = vec![3; 5_000_000];
    let good = by_hand(COPY, &[&[file("a", b"1"), file("bomb", &content)]]);
    // The size of the block is in the directory twice: packed and unpacked. Only the second is changed.
    let size = [&[0xFF][..], &5_000_001u64.to_le_bytes()].concat();
    let places: Vec<usize> = (0..good.len() - 9)
        .filter(|&i| good[i..i + 9] == size)
        .collect();
    assert_eq!(places.len(), 2);
    for claimed in [100u64, 6_000_000] {
        let mut data = good.clone();
        data[places[1] + 1..places[1] + 9].copy_from_slice(&claimed.to_le_bytes());
        seal(&mut data);
        let archive = saved(&t, &data);
        let dest = t.path().join(claimed.to_string());
        let out = extract(&archive, &dest, None);
        assert_eq!(messages(&out).len(), 1, "{out:?}");
        assert_eq!(keys(&dest), ["a"]);
    }
}

#[test]
fn many_small_files_in_blocks() {
    let t = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..600).map(|i| format!("d{}/f{i}.txt", i % 7)).collect();
    let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), n.as_bytes())).collect();
    let blocks: Vec<_> = files.chunks(50).collect();
    let archive = saved(&t, &by_library(&lzma2(), &blocks));
    let dest = t.path().join("dest");
    fs::create_dir(&dest).unwrap();
    // Two at once into the same folder must keep out of each other's way.
    let handles = [(); 2].map(|()| start_extract(archive.clone(), dest.clone(), None, no_wake()));
    let mut tops = Vec::new();
    for h in &handles {
        let out = finish(h);
        assert!(out.errors.is_empty(), "{:?}", out.errors);
        tops.extend(created(&out));
    }
    tops.sort();
    tops.dedup();
    assert_eq!(tops.len(), 14);
    let mut contents: Vec<_> = tree(&dest).into_values().flatten().collect();
    contents.sort();
    let mut expected: Vec<_> = names
        .iter()
        .chain(&names)
        .map(|n| n.as_bytes().to_vec())
        .collect();
    expected.sort();
    assert_eq!(contents, expected);
}

#[test]
fn cancel_and_pause() {
    let t = tempfile::tempdir().unwrap();
    let noise = noise(40_000_000);
    let small: Vec<(String, Vec<u8>)> =
        (0..500).map(|i| (format!("s{i}"), vec![1; 9000])).collect();
    let mut files: Vec<(&str, &[u8])> = small.iter().map(|(n, c)| (n.as_str(), &c[..])).collect();
    files.insert(250, ("noise", &noise));
    let archive = saved(&t, &by_library(&[EncoderMethod::BZIP2.into()], &[&files]));
    // While something wanted is unpacked, and while something is skipped.
    for (dest, wanted) in [("all", None), ("last", Some(vec!["s499".to_owned()]))] {
        let dest = t.path().join(dest);
        fs::create_dir(&dest).unwrap();
        let handle = start_extract(archive.clone(), dest.clone(), wanted, no_wake());
        handle.control.set_paused(true);
        std::thread::sleep(Duration::from_millis(150));
        let paused_at = handle.progress.lock().done;
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(handle.progress.lock().done, paused_at);
        assert!(handle.outcome.try_recv().is_err());
        handle.control.cancel();
        let out = finish(&handle);
        assert!(out.aborted && out.errors.is_empty(), "{out:?}");
        let left = keys(&dest);
        assert!(!left.contains(&"noise".to_owned()), "no partial file");
        assert!(left.iter().all(|n| n.starts_with('s')), "{left:?}");
    }
}

#[cfg(windows)]
#[test]
fn passes_on_the_mark_of_the_web() {
    let t = tempfile::tempdir().unwrap();
    let large = vec![5; 2 << 20];
    let items = [
        file("setup.exe", b"MZ"),
        file("large.exe", &large),
        file("empty.exe", b""),
    ];
    let archive = saved(&t, &by_hand(COPY, &[&items]));
    let stream = |p: &Path| PathBuf::from(format!("{}:Zone.Identifier", p.display()));
    let mark = "[ZoneTransfer]\r\nZoneId=3\r\n";
    fs::write(stream(&archive), mark).unwrap();
    let dest = t.path().join("dest");
    assert!(extract(&archive, &dest, None).errors.is_empty());
    for name in ["setup.exe", "large.exe", "empty.exe"] {
        let there = fs::read_to_string(stream(&dest.join(name)));
        assert_eq!(there.unwrap(), mark, "{name}");
    }
}

#[test]
fn a_killed_process_leaves_nothing_that_looks_finished() {
    let t = tempfile::tempdir().unwrap();
    let d = t.path();
    let target = d.join("target");
    fs::create_dir(&target).unwrap();
    let data = noise(6 << 20);
    // The content decides what it is, not the name.
    fs::write(
        d.join("big.zip"),
        by_library(&lzma2(), &[&[("big", &data)]]),
    )
    .unwrap();
    killed("extract", d);
    let left = keys(&target);
    assert!(left.len() == 1 && left[0].starts_with("~copy-"), "{left:?}");
    let out = extract(&d.join("big.zip"), &target, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(keys(&target), ["big"]);
    assert!(fs::read(target.join("big")).unwrap() == data);
}

#[test]
fn damaged_archives_do_no_harm() {
    let text = "some text that packs well ".repeat(300);
    let hostile = [
        file("../up.txt", b"1"),
        file("C:/abs.txt", b"2"),
        file("a/../../b", b"3"),
        file("nul", b"4"),
        file("x:y", b"5"),
        file("same", b"6"),
        folder("SAME"),
        file("same/below", b""),
    ];
    let (first, second) = hostile.split_at(4);
    let files: [(&str, &[u8]); 3] = [
        ("a.txt", b"hello"),
        ("dir/b.txt", text.as_bytes()),
        ("Снимка.txt", b"x"),
    ];
    let mut good = vec![
        by_hand(COPY, &[&hostile]),
        by_hand(COPY, &[first, second]),
        by_hand(COPY, &[]),
    ];
    for method in [
        EncoderMethod::LZMA,
        EncoderMethod::LZMA2,
        EncoderMethod::PPMD,
        EncoderMethod::BZIP2,
        EncoderMethod::DEFLATE,
    ] {
        good.push(by_library(&[method.into()], &[&files]));
        let filtered = [EncoderMethod::BCJ_X86_FILTER.into(), method.into()];
        good.push(by_library(&filtered, &[&files[..2], &files[2..]]));
    }
    // Mostly with checksums that are right, or nothing behind them would ever be read.
    damaged::do_no_harm(&good, |data, dice| {
        if !dice.is_multiple_of(8) {
            seal(data);
        }
    });
}
