//! `Query::matches_meta` runs for millions of entries, so it promises not to allocate.
use fx_core::Entry;
use fx_core::entry::ATTR_DIRECTORY;
use fx_core::query::Query;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: forwards every call unchanged to the system allocator.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // `try_with`: threads still allocate while their thread-locals are being torn down.
        let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const QUERY: &str = "o -zzz *.t?t ext:rs,txt kind:document size:<1mb date:>2000 is:file -is:hidden";

fn entries() -> Vec<Entry> {
    [
        "Report 2024.TXT",
        "photo.jpg",
        "a.txt.bak",
        "Отчет.txt",
        "İo.txt",
        "no extension",
    ]
    .iter()
    .enumerate()
    .map(|(i, name)| {
        Entry::new(
            name.as_ref(),
            if i == 5 { ATTR_DIRECTORY } else { 0 },
            10,
            1 << 57,
            0,
        )
    })
    .collect()
}

#[test]
fn matching_does_not_allocate() {
    let entries = entries();
    let queries: Vec<Query> = QUERY
        .split(' ')
        .chain([QUERY, "отчет", "*ОТ*"])
        .map(|q| Query::parse(q, 0, 0))
        .collect();
    let run = || {
        queries
            .iter()
            .flat_map(|q| entries.iter().map(|e| q.matches_meta(e)))
            .filter(|m| *m)
            .count()
    };
    // The first run builds the extension table.
    let hits = run();
    let before = ALLOCATIONS.get();
    assert_eq!(run(), hits);
    assert_eq!(ALLOCATIONS.get(), before);
    assert!(hits > 0);
}

#[test]
#[ignore = "timing; run in release with --nocapture"]
fn timing_one_million_entries() {
    let entries = entries();
    for text in ["report", "*.txt", "ext:rs,toml", "kind:image", QUERY] {
        let query = Query::parse(text, 0, 0);
        let start = std::time::Instant::now();
        let hits = (0..1_000_000)
            .filter(|i| query.matches_meta(std::hint::black_box(&entries[i % entries.len()])))
            .count();
        println!(
            "{text:>12.12}: {:.0} ms, {hits} hits",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}
