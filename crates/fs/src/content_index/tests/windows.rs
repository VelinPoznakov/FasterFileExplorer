//! What only matters where there is a list of changes and where open files are in the way of others.
use super::*;
use crate::win::Handle;
use ::windows::Win32::Foundation::HANDLE;
use ::windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, FlushViewOfFile, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};
use ::windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use ::windows::core::PCWSTR;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

/// Write over the beginning of a file by way of the memory, which leaves its dates as they are.
fn change_in_memory(path: &Path, content: &[u8]) {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    assert!(file.metadata().unwrap().len() >= content.len() as u64);
    // SAFETY: the view is as large as the file and only used before it is given back.
    unsafe {
        let raw = HANDLE(file.as_raw_handle());
        let mapping = CreateFileMappingW(raw, None, PAGE_READWRITE, 0, 0, PCWSTR::null());
        let mapping = Handle::new(mapping.unwrap());
        let view = MapViewOfFile(mapping.raw(), FILE_MAP_WRITE, 0, 0, 0);
        // With an open file, the dates would change when it is closed.
        drop((mapping, file));
        std::ptr::copy_nonoverlapping(content.as_ptr(), view.Value.cast(), content.len());
        FlushViewOfFile(view.Value, 0).unwrap();
        UnmapViewOfFile(view).unwrap();
    }
}

fn stamp(path: &Path) -> Stamp {
    for _ in 0..500 {
        if let Some(held) = system::look(path).unwrap() {
            return held.stamp;
        }
        // A virus scanner is looking at it.
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("always open");
}

#[test]
fn changes_by_way_of_the_memory() {
    for trusts in [
        [Trust::Nothing, Trust::Changes],
        [Trust::Changes, Trust::Nothing],
    ] {
        let f = Fixture::new();
        let path = f.write("a", "this is a number");
        f.write("b", "this is a number");
        f.build(Trust::Nothing);
        assert_eq!(f.ruled_out("elephant"), 2);
        let before = stamp(&path);
        change_in_memory(&path, b"an elephant");
        let after = stamp(&path);
        let position = after.position;
        assert_eq!(Stamp { position, ..before }, after, "the dates");
        assert_ne!(before, after);
        assert_eq!(f.find("elephant"), ["a"]);
        for trust in trusts {
            f.build(trust);
            assert_eq!(f.find("elephant"), ["a"], "{trust:?}");
            assert_eq!(f.ruled_out("elephant"), 1, "{trust:?}");
        }
    }
}

/// Changes are missing in the list. Then the files themselves tell, but not if they speak of another list.
#[test]
fn after_a_gap_in_the_list_of_changes() {
    let f = Fixture::new();
    let path = f.write("a", "this is a number");
    f.write("b", "this is a number");
    f.build(Trust::Nothing);
    change_in_memory(&path, b"an elephant");
    let id = system::id(&File::open(&path).unwrap()).unwrap();
    let now = stamp(&path);
    let place = system::place(&f.root).unwrap();
    let old = fs::read(f.store.path(place)).unwrap();
    for is_other_list in [false, true] {
        fs::write(f.store.path(place), &old).unwrap();
        // The same index with another position.
        let mut index = f.store.open(place).unwrap();
        let mut header = index.header;
        if is_other_list {
            header.journal ^= 1;
        } else {
            header.next = i64::MAX;
        }
        let path = f.store.dir.join("changed");
        let writer = file::Writer::new(File::create(&path).unwrap()).unwrap();
        let mut page = file::Page::default();
        let folders = index
            .read(&|| false, &mut |r| {
                // The number of a position can be the same by chance.
                let is_a = r.id == id && is_other_list;
                let stamp = if is_a { now } else { r.stamp };
                page.add(r.id, stamp, |out| out.extend(r.bits.unwrap()));
            })
            .unwrap();
        writer.write(&mut page).unwrap();
        writer.finish(header, &folders).unwrap();
        drop(index);
        fs::rename(&path, f.store.path(place)).unwrap();
        assert_eq!(f.ruled_out("elephant"), 0, "not used");
        f.build(Trust::Changes);
        assert_eq!(f.find("elephant"), ["a"]);
        assert_eq!(f.ruled_out("elephant"), 1);
    }
}

/// Whoever waits is let in soon, and the thread that was hurried is as it was before.
#[test]
fn a_thread_is_only_hurried_while_somebody_waits() {
    // SAFETY: the pseudo handle of the current thread is always valid.
    let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
    let f = Fixture::new();
    let path = f.write("a", "some words");
    let _quiet = system::Quiet::new().unwrap();
    let (quiet, usual) = (priority(), {
        let _loud = system::Loud::new().unwrap();
        priority()
    });
    assert!(quiet < usual);
    for is_loud in [false, true] {
        stamp(&path);
        let mut held = system::look(&path).unwrap().unwrap();
        assert_eq!(priority(), usual);
        held.settle().unwrap();
        assert!(!held.is_in_the_way());
        assert_eq!(priority(), quiet);
        // The alarm may come when the file is just being closed.
        let loud = is_loud.then(|| system::Loud::new().unwrap());
        std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                let mut alone = OpenOptions::new();
                alone.read(true).write(true).share_mode(0);
                alone.open(&path).map(drop)
            });
            let start = Instant::now();
            while priority() != THREAD_PRIORITY_HIGHEST.0 && start.elapsed().as_secs() < 20 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let (hurried, is_noticed) = (priority(), held.is_in_the_way());
            drop(held);
            other.join().unwrap().unwrap();
            assert_eq!(hurried, THREAD_PRIORITY_HIGHEST.0);
            assert!(is_noticed);
        });
        assert_eq!(priority(), if is_loud { usual } else { quiet });
        drop(loud);
        assert_eq!(priority(), quiet);
        let _loud = system::Loud::new().unwrap();
        assert_eq!(priority(), usual);
    }
}

/// Not at once, as the list of the names in a folder may be being read, which takes a moment. Reading the file takes seconds.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut result = fs::rename(from, to);
    for _ in 0..3 {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        result = fs::rename(from, to);
    }
    result
}

/// Nobody is refused anything while a long file is being read, wherever in it that is.
#[test]
fn others_come_first_while_a_file_is_read() {
    let f = Fixture::new();
    let long = "some words that are repeated ".repeat(2 << 20);
    let path = f.write("a/b/long", &long);
    let (folder, moved) = (f.root.join("a"), f.root.join("moved"));
    let turn = f.store.turn().unwrap();
    let is_over = AtomicBool::new(false);
    let mut refused = Vec::new();
    let (mut tries, mut longest) = (0, Duration::ZERO);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            while !is_over.load(Ordering::Relaxed) {
                let _ = f.store.build(
                    &f.store.folders[0],
                    Trust::Nothing,
                    &CancelToken::new(),
                    &turn,
                );
            }
        });
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(6) && !reader.is_finished() {
            std::thread::sleep(Duration::from_millis(37 + tries % 5 * 20));
            tries += 1;
            let begun = Instant::now();
            let result = if tries % 2 == 0 {
                let mut alone = OpenOptions::new();
                alone.read(true).write(true).share_mode(0);
                alone.open(&path).map(drop)
            } else {
                rename(&folder, &moved).and_then(|()| rename(&moved, &folder))
            };
            longest = longest.max(begun.elapsed());
            if let Err(e) = result {
                refused.push((tries % 2 == 0, e));
                // As it was.
                let _ = fs::rename(&moved, &folder);
            }
        }
        is_over.store(true, Ordering::Relaxed);
    });
    println!("{tries} tries, the longest took {longest:?}");
    assert!(
        refused.is_empty(),
        "{} of {tries}: {refused:?}",
        refused.len()
    );
    drop(turn);
    f.build(Trust::Nothing);
    assert_eq!(f.ruled_out("elephant"), 1);
}
