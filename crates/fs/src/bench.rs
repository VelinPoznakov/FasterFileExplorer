//! Measurements, not checks. Run with:
//! `cargo test -p fx_fs --release -- --ignored --nocapture --test-threads 1`
use crate::search::{SearchOptions, search};
use crate::{list, size};
use fx_core::query::Query;
use fx_core::{CancelToken, Entry};
use std::fs;
use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

/// Best of several runs, so that everything comes from the cache and the overhead is what counts.
fn best<T>(what: &str, mut f: impl FnMut() -> T) -> Duration {
    let time = (0..7)
        .map(|_| {
            let start = Instant::now();
            black_box(f());
            start.elapsed()
        })
        .min()
        .unwrap_or_default();
    println!("{what:<58} {:>9.2} ms", time.as_secs_f64() * 1000.0);
    time
}

fn std_walk(dir: &Path, bytes: &mut u64, hits: &mut usize) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let meta = entry.metadata().unwrap();
        *bytes += meta.len();
        *hits += usize::from(
            entry
                .file_name()
                .to_string_lossy()
                .to_lowercase()
                .contains("77"),
        );
        if meta.is_dir() {
            std_walk(&entry.path(), bytes, hits);
        }
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_list_dir() {
    const COUNT: usize = 50_000;
    let t = tempfile::tempdir().unwrap();
    for i in 0..COUNT {
        fs::write(t.path().join(format!("Some document number {i}.txt")), b"").unwrap();
    }
    println!("one folder with {COUNT} files");
    best("std::fs::read_dir + metadata", || {
        let all: Vec<_> = fs::read_dir(t.path())
            .unwrap()
            .flatten()
            .map(|e| (e.file_name(), e.metadata().unwrap()))
            .collect();
        assert_eq!(all.len(), COUNT);
    });
    best("std::fs::read_dir + fs::metadata(path)", || {
        fs::read_dir(t.path())
            .unwrap()
            .flatten()
            .map(|e| fs::metadata(e.path()).unwrap().len())
            .sum::<u64>()
    });
    best("list::read_all", || {
        assert_eq!(list::read_all(t.path()).unwrap().len(), COUNT)
    });
    best("list::list_dir until the first batch", || {
        let cancel = CancelToken::new();
        list::list_dir(t.path(), &cancel, &mut |_| cancel.cancel()).unwrap();
    });
}

#[test]
#[ignore = "benchmark"]
fn bench_tree() {
    let t = tempfile::tempdir().unwrap();
    let start = Instant::now();
    std::thread::scope(|scope| {
        for a in 0..10 {
            let root = t.path().join(format!("area {a}"));
            scope.spawn(move || {
                for b in 0..100 {
                    let dir = root.join(format!("project {}/part {b}", b % 10));
                    fs::create_dir_all(&dir).unwrap();
                    for c in 0..100 {
                        fs::write(
                            dir.join(format!("file {c} of {b}.txt")),
                            "some text to look at ".repeat(20),
                        )
                        .unwrap();
                    }
                }
            });
        }
    });
    println!(
        "tree with 100 000 files in 1 110 folders, created in {:?}",
        start.elapsed()
    );
    best("std::fs recursion with metadata, one thread", || {
        let (mut bytes, mut hits) = (0, 0);
        std_walk(t.path(), &mut bytes, &mut hits);
        (bytes, hits)
    });
    best("size::dir_size", || {
        let size = size::dir_size(t.path(), &CancelToken::new()).unwrap();
        assert_eq!((size.files, size.dirs), (100_000, 1_110));
    });
    let roots = [t.path().to_path_buf()];
    let run = |text: &str| {
        let query = Query::parse(text, 0, 0);
        let opts = SearchOptions {
            include_hidden: true,
            include_system: true,
            max_results: usize::MAX,
        };
        best(&format!("search \"{text}\""), || {
            let send = |batch: Vec<Entry>| drop(black_box(batch));
            search(
                &roots,
                &query,
                opts,
                &CancelToken::new(),
                &AtomicU64::new(0),
                &send,
            )
        });
    };
    run("77");
    run("nothing at all");
    run("*.txt");
    run("content:missing");
}

#[test]
#[ignore = "benchmark"]
fn bench_archive() {
    use crate::archive;
    use std::path::PathBuf;
    use std::sync::Arc;
    let words = ["alpha ", "beta ", "gamma\n", "delta ", "epsilon ", "zeta\n"];
    let mut state = 1usize;
    let wake: fx_core::ops::Wake = Arc::new(|| {});
    let time = |what: &str, f: &dyn Fn() -> fx_core::ops::OpHandle| {
        let start = Instant::now();
        let outcome = f().outcome.recv().unwrap();
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        println!(
            "{what:<58} {:>9.2} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    };
    for (files, folders, size) in [(3_000, 30, 50_000), (10_000, 100, 4_000)] {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        for i in 0..files {
            let dir = src.join(format!("{}", i % folders));
            fs::create_dir_all(&dir).unwrap();
            let mut text = String::new();
            while text.len() < size {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                text.push_str(words[(state >> 33) % words.len()]);
            }
            fs::write(dir.join(format!("{i}.txt")), text).unwrap();
        }
        println!("archive of {files} text files of {} KB", size / 1000);
        let zip = t.path().join("a.zip");
        let sources: Vec<PathBuf> = vec![src];
        // The first access to new files includes the virus scanner.
        for run in ["compress, first time", "compress, again"] {
            time(run, &|| {
                archive::start_compress(sources.clone(), zip.clone(), wake.clone())
            });
        }
        time("extract", &|| {
            archive::start_extract(zip.clone(), t.path().join("out"), None, wake.clone())
        });
    }
}

/// `FX_ARCHIVE` = which archive, `FX_DEST` = an empty folder on the disk to be measured.
#[test]
#[ignore = "benchmark"]
fn bench_extract() {
    use crate::archive;
    use std::path::PathBuf;
    use std::sync::Arc;
    let path = |name| PathBuf::from(std::env::var_os(name).expect(name));
    let (from, to) = (path("FX_ARCHIVE"), path("FX_DEST"));
    let start = Instant::now();
    let items = archive::list(&from, "").unwrap().len();
    println!("{items} items listed in {:?}", start.elapsed());
    for run in 1..=3 {
        let dest = to.join(run.to_string());
        let start = Instant::now();
        let handle = archive::start_extract(from.clone(), dest.clone(), None, Arc::new(|| {}));
        let outcome = handle.outcome.recv().unwrap();
        println!("extracted in {:?}", start.elapsed());
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        fs::remove_dir_all(dest).unwrap();
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_large_directory() {
    use crate::archive;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime, SourceReader};
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("many.7z");
    let entry = |i: u64| ArchiveEntry {
        last_modified_date: NtTime::new(130_000_000_000_000_000 + i),
        has_last_modified_date: true,
        ..ArchiveEntry::new_file(&format!("folder {}/another/file number {i}.txt", i % 300))
    };
    let mut writer = ArchiveWriter::create(&path).unwrap();
    let contents = (0..100_000).map(|_| SourceReader::new(&b"text"[..]));
    writer
        .push_archive_entries((0..100_000).map(entry).collect(), contents.collect())
        .unwrap();
    writer.finish().unwrap();
    println!("100 000 items in {} bytes", path.metadata().unwrap().len());
    for (what, inner) in [("first look", ""), ("a folder in it", "folder 7/another")] {
        let start = Instant::now();
        let count = archive::list(&path, inner).unwrap().len();
        println!("{what}: {count} entries in {:?}", start.elapsed());
    }
}

/// Many folders and files as on a drive with programs: what the tree costs compared with the plain sum.
#[test]
#[ignore = "benchmark"]
fn bench_usage() {
    use crate::usage;
    let t = tempfile::tempdir().unwrap();
    std::thread::scope(|scope| {
        for a in 0..10 {
            let root = t.path().join(format!("area {a}"));
            scope.spawn(move || {
                for b in 0..2000 {
                    let dir = root.join(format!("project {}/part {b}", b % 40));
                    fs::create_dir_all(&dir).unwrap();
                    for c in 0..10 {
                        let file = fs::File::create(dir.join(format!("file {c} of {b}.txt")));
                        file.unwrap().set_len(c * b).unwrap();
                    }
                }
            });
        }
    });
    println!("tree with 200 000 files in 20 410 folders");
    let cancel = CancelToken::new();
    let plain = size::dir_size(t.path(), &cancel).unwrap();
    let tree = usage::scan(t.path(), &usage::Progress::default(), &cancel).unwrap();
    assert_eq!(tree.total(usage::ROOT), plain);
    println!("memory of the tree: {} KB", tree.memory() / 1024);
    // In turns, so that both see the same moods of the computer.
    for _ in 0..3 {
        best("size::dir_size", || size::dir_size(t.path(), &cancel));
        best("usage::scan", || {
            usage::scan(t.path(), &usage::Progress::default(), &cancel)
        });
    }
}

/// 20,000 files with 2.3 GB, every fifth a copy of another one.
#[test]
#[ignore = "benchmark"]
fn bench_duplicates() {
    use crate::duplicates::{Options, Progress, find};
    const COUNT: u64 = 20_000;
    let t = tempfile::tempdir().unwrap();
    // Similar files, as copies with changes are: only the middle tells most of them apart.
    let write = |path: &Path, number: u64, size: usize| {
        let mut content = vec![number as u8; size];
        for (n, chunk) in content.chunks_mut(8).enumerate() {
            let value = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            chunk.copy_from_slice(&value.to_le_bytes()[..chunk.len()]);
        }
        let middle = size / 2;
        content[middle..middle + 8].copy_from_slice(&number.to_le_bytes());
        fs::write(path, content).unwrap();
    };
    let (mut bytes, mut copies) = (0, 0);
    for i in 0..COUNT {
        let folder = t.path().join(format!("folder {}", i % 400));
        fs::create_dir_all(&folder).unwrap();
        // Every fifth file repeats the one before it.
        let number = if i % 5 == 4 { i - 1 } else { i };
        copies += u64::from(number != i);
        let size = match number % 1000 {
            3 => 24 << 20,
            n => 2048 + (n as usize % 50) * 2500,
        };
        write(&folder.join(format!("file {i}.bin")), number, size);
        bytes += size as u64;
    }
    let megabytes = bytes as f64 / 1e6;
    println!("{COUNT} files, {megabytes:.0} MB, {copies} copies");
    let cancel = CancelToken::new();
    let look = |one_by_one: bool| {
        let options = Options {
            one_by_one,
            ..Options::default()
        };
        find(t.path(), &options, &cancel, &Progress::default()).unwrap()
    };
    let speed = |time: Duration| {
        let seconds = time.as_secs_f64();
        let files = COUNT as f64 / seconds;
        println!("  {:.0} MB/s, {files:.0} files/s", megabytes / seconds);
    };
    speed(best("read everything once, one thread", || {
        let mut all = 0;
        for folder in fs::read_dir(t.path()).unwrap().flatten() {
            for file in fs::read_dir(folder.path()).unwrap().flatten() {
                all += fs::read(file.path()).unwrap().len();
            }
        }
        assert_eq!(all as u64, bytes);
    }));
    speed(best("find duplicates", || {
        assert_eq!(look(false).groups.len() as u64, copies);
    }));
    speed(best("find duplicates, slow drive", || {
        assert_eq!(look(true).groups.len() as u64, copies);
    }));
}
