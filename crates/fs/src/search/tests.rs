use super::*;
use parking_lot::Mutex;
use std::fs;

const ALL: SearchOptions = SearchOptions {
    include_hidden: true,
    include_system: true,
    max_results: usize::MAX,
};

fn query(text: &str) -> Query {
    Query::parse(text, fx_core::format::now_filetime(), 0)
}

/// Sorted hits as paths relative to `base`.
fn find_with(
    base: &Path,
    roots: &[PathBuf],
    text: &str,
    opts: SearchOptions,
) -> (Vec<String>, SearchStats) {
    let hits = Mutex::new(Vec::new());
    let scanned = AtomicU64::new(0);
    let stats = search(
        roots,
        &query(text),
        opts,
        &CancelToken::new(),
        &scanned,
        &|batch| {
            assert!(!batch.is_empty());
            hits.lock().extend(batch);
        },
    );
    assert_eq!(scanned.into_inner(), stats.scanned);
    let mut paths: Vec<String> = hits
        .into_inner()
        .iter()
        .map(|e| {
            assert!(e.parent.is_some());
            let path = e.path(Path::new("unused"));
            path.strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();
    paths.sort();
    assert_eq!(paths.len() as u64, stats.matched);
    (paths, stats)
}

fn find(root: &Path, text: &str) -> Vec<String> {
    find_with(root, &[root.to_path_buf()], text, ALL).0
}

fn write(path: PathBuf, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[cfg(windows)]
fn attrib(path: &Path, flags: &str) {
    let ok = std::process::Command::new("attrib")
        .args(flags.split(' '))
        .arg(path)
        .status()
        .unwrap();
    assert!(ok.success());
}

#[test]
fn finds_names_and_folders() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    write(r.join("a/Report.TXT"), "x");
    write(r.join("a/b/c/report-2.md"), "x");
    write(r.join("Отчет/reporting/data.bin"), "x");
    assert_eq!(
        find(r, "report"),
        ["a/Report.TXT", "a/b/c/report-2.md", "Отчет/reporting"]
    );
    assert_eq!(find(r, "report ext:txt"), ["a/Report.TXT"]);
    assert_eq!(find(r, "отчет"), ["Отчет"]);
    assert_eq!(find(r, "nothing"), [""; 0]);
    let (_, stats) = find_with(r, &[r.to_path_buf()], "report", ALL);
    assert_eq!(
        stats,
        SearchStats {
            scanned: 8,
            matched: 3,
            inaccessible_dirs: 0,
            truncated: false
        }
    );
}

#[test]
fn finds_content() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    write(r.join("a.txt"), "the Quick brown fox");
    write(r.join("b.txt"), "quick only");
    write(r.join("sub/c.bin"), b"quick\0brown");
    write(
        r.join("sub/d.log"),
        "\u{FEFF}QUICK кафяв brown"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    write(r.join("sub/quick/e.txt"), "none");
    for i in 0..50 {
        write(
            r.join(format!("many/{i}.txt")),
            if i % 10 == 0 { "quick" } else { "slow" },
        );
    }
    assert_eq!(
        find(r, "content:quick content:brown"),
        ["a.txt", "sub/d.log"]
    );
    assert_eq!(find(r, "ext:log content:КАФЯВ"), ["sub/d.log"]);
    assert_eq!(find(r, "content:quick -ext:log").len(), 7);
}

#[cfg(windows)]
#[test]
fn hidden_and_system_items() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    for d in ["plain", "hidden", "protected"] {
        write(r.join(d).join("hit.txt"), "");
    }
    attrib(&r.join("hidden"), "+h");
    attrib(&r.join("protected"), "+h +s");
    let count = |include_hidden, include_system| {
        let opts = SearchOptions {
            include_hidden,
            include_system,
            ..ALL
        };
        find_with(r, &[r.to_path_buf()], "hit", opts).0.len()
    };
    assert_eq!(
        [
            count(false, false),
            count(false, true),
            count(true, false),
            count(true, true)
        ],
        [1, 1, 2, 3]
    );
    let opts = SearchOptions {
        include_hidden: false,
        ..ALL
    };
    assert_eq!(
        find_with(r, &[r.join("hidden")], "hit", opts).0.len(),
        1,
        "a hidden root is entered"
    );
}

#[test]
fn links_are_hits_but_not_entered() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path().join("r");
    write(r.join("real/hit.txt"), "needle");
    write(t.path().join("outside/hit.txt"), "needle");
    crate::testing::junction(&r.join("hit-loop"), &r);
    crate::testing::junction(&r.join("hit-out"), &t.path().join("outside"));
    assert_eq!(find(&r, "hit"), ["hit-loop", "hit-out", "real/hit.txt"]);
    assert_eq!(find(&r, "content:needle"), ["real/hit.txt"]);
    let link = r.join("hit-out");
    assert_eq!(
        find(&link, "hit"),
        ["hit.txt"],
        "a root that is a link is entered"
    );
}

#[test]
fn overlapping_roots_give_no_duplicates() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    write(r.join("A/b/hit1"), "");
    write(r.join("A/hit2"), "");
    write(r.join("hit3"), "");
    let mut with_sep = r.as_os_str().to_owned();
    with_sep.push(std::path::MAIN_SEPARATOR_STR);
    let roots = [
        r.join("a"),
        r.to_path_buf(),
        with_sep.into(),
        r.join("A/b"),
        r.join("A/../A"),
    ];
    let (hits, stats) = find_with(r, &roots, "hit", ALL);
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert_eq!(stats.scanned, 5);
}

#[test]
fn limit_is_exact() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    for i in 0..600 {
        write(r.join(format!("{}/hit{i}", i % 20)), "");
    }
    for (max, truncated) in [
        (0, true),
        (1, true),
        (257, true),
        (599, true),
        (600, false),
        (601, false),
    ] {
        let (hits, stats) = find_with(
            r,
            &[r.to_path_buf()],
            "hit",
            SearchOptions {
                max_results: max,
                ..ALL
            },
        );
        assert_eq!(
            (hits.len(), stats.truncated),
            (max.min(600), truncated),
            "{max}"
        );
    }
}

/// macOS has no paths of more than 1024 bytes.
#[cfg(windows)]
#[test]
fn deep_trees_and_long_paths() {
    let t = tempfile::tempdir().unwrap();
    let mut path = t.path().to_path_buf();
    // Close to the 32k character limit of Windows.
    for _ in 0..150 {
        path.push("d".repeat(200));
    }
    fs::create_dir_all(list::verbatim(&path)).unwrap();
    fs::write(list::verbatim(&path.join("hit")), "text").unwrap();
    assert_eq!(find(t.path(), "hit").len(), 1);
    assert_eq!(find(t.path(), "content:text").len(), 1);
    // Older clean-up code may not manage such paths.
    fs::remove_dir_all(list::verbatim(&t.path().join("d".repeat(200)))).unwrap();
}

#[test]
fn bad_roots_and_cancellation() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    write(r.join("hit"), "");
    let (hits, stats) = find_with(r, &[r.join("nope"), r.to_path_buf()], "hit", ALL);
    assert_eq!((hits.len(), stats.inaccessible_dirs), (1, 1));
    assert_eq!(find_with(r, &[], "hit", ALL).1, SearchStats::default());
    let cancel = CancelToken::new();
    cancel.cancel();
    let never = |_| panic!("cancelled");
    let stats = search(
        &[r.to_path_buf()],
        &query("hit"),
        ALL,
        &cancel,
        &AtomicU64::new(0),
        &never,
    );
    assert_eq!(stats.scanned, 0);
}

#[test]
fn cancels_a_running_content_search_quickly() {
    let t = tempfile::tempdir().unwrap();
    for i in 0..8 {
        write(t.path().join(format!("big{i}")), vec![b'x'; 64 << 20]);
    }
    let cancel = CancelToken::new();
    let stopped = std::thread::scope(|s| {
        let search = s.spawn(|| {
            search(
                &[t.path().to_path_buf()],
                &query("content:needle"),
                ALL,
                &cancel,
                &AtomicU64::new(0),
                &|_| {},
            )
        });
        std::thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        cancel.cancel();
        search.join().unwrap();
        start.elapsed()
    });
    // Much more than the 50 ms aimed at, because test machines are busy.
    assert!(stopped < Duration::from_millis(400), "{stopped:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn hidden_items() {
    let t = tempfile::tempdir().unwrap();
    let r = t.path();
    for d in ["plain", ".dot", "flagged"] {
        write(r.join(d).join("hit.txt"), "");
    }
    crate::testing::hide(&r.join("flagged"));
    let shown = SearchOptions {
        include_hidden: false,
        ..ALL
    };
    assert_eq!(
        find_with(r, &[r.to_path_buf()], "hit", shown).0,
        ["plain/hit.txt"]
    );
    assert_eq!(find(r, "hit").len(), 3);
    assert_eq!(find_with(r, &[r.join(".dot")], "hit", shown).0.len(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn accents_are_found_however_they_are_stored() {
    let t = tempfile::tempdir().unwrap();
    let names = ["Cafe\u{301}.txt", "Чаи\u{306}.txt", "\u{E9}t\u{E9}.txt"];
    for name in names {
        write(t.path().join(name), "");
    }
    assert_eq!(find(t.path(), "caf\u{E9}"), [names[0]]);
    assert_eq!(find(t.path(), "ча\u{439}"), [names[1]]);
    assert_eq!(find(t.path(), "\u{E9}t\u{E9}"), [names[2]]);
}

#[cfg(target_os = "macos")]
#[test]
fn devices_and_pipes_do_not_block_a_content_search() {
    let t = tempfile::tempdir().unwrap();
    crate::testing::pipe(&t.path().join("pipe"));
    write(t.path().join("file"), "needle");
    std::os::unix::fs::symlink("/dev/zero", t.path().join("zero")).unwrap();
    assert_eq!(find(t.path(), "content:needle"), ["file"]);
}
