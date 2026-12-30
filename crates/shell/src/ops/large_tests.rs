use super::*;
use crate::ops::fidelity::{sddl, set_attrs, set_times, streams, tool};
use crate::ops::sink::Shared;
use crate::ops::tests::{SPARSE, STREAMS, missing, names, quiet, temp};
use fx_core::ops::{OpControl, OpProgress};
use std::fs;
use std::os::windows::fs::MetadataExt;
use std::sync::Arc;
use windows::Win32::Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LockFileEx};

/// Never changes over to the cache, and does so after the first piece.
const DIRECT: Patience = Patience {
    too_slow: 0.0,
    behind: Duration::ZERO,
    or_system: false,
    unwritten: u64::MAX,
    cut: None,
};
const CHANGING: Patience = Patience {
    too_slow: f64::INFINITY,
    behind: Duration::ZERO,
    or_system: false,
    unwritten: u64::MAX,
    cut: None,
};

impl Patience {
    pub(super) fn cut_short(&self, write: bool, offset: u64, len: usize) -> usize {
        if self.cut == Some((write, offset)) {
            len.saturating_sub(SECTOR).max(1)
        } else {
            len
        }
    }
}

/// The tests that judge a drive share one memory of slow drives.
static ALONE: Mutex<()> = Mutex::new(());

struct Tried {
    result: Result<bool, Trouble>,
    counted: u64,
    taken: Duration,
}

fn attempt(from: &Path, to: &Path, patience: Patience, cancel_after: Option<Duration>) -> Tried {
    let _alone = ALONE.lock();
    *SLOW.lock() = None;
    let control = Arc::new(OpControl::default());
    let progress = Arc::new(Mutex::new(OpProgress::default()));
    let shared = Shared::new(progress.clone(), control.clone(), quiet());
    let size = fs::metadata(from).map_or(0, |m| m.len());
    let crew = Crew::new(&shared, size, true);
    // For when it is cancelled before it has begun.
    let result = Mutex::new(Err(Trouble::Cancelled));
    let cancelled = Mutex::new(Instant::now());
    std::thread::scope(|scope| {
        if let Some(after) = cancel_after {
            let (control, cancelled) = (&control, &cancelled);
            scope.spawn(move || {
                std::thread::sleep(after);
                *cancelled.lock() = Instant::now();
                control.cancel();
            });
        }
        let once = Mutex::new(Some(()));
        crew.run(
            1,
            || once.lock().take(),
            |()| *result.lock() = copy_by(from, to, false, &crew, patience),
        );
    });
    *SLOW.lock() = None;
    Tried {
        result: result.into_inner(),
        counted: progress.lock().done,
        taken: cancelled.into_inner().elapsed(),
    }
}

/// For files that are certainly suited.
fn attempt_suited(
    from: &Path,
    to: &Path,
    patience: Patience,
    cancel_after: Option<Duration>,
) -> Tried {
    let mut tried = attempt(from, to, patience, cancel_after);
    // A virus scanner that has one of them open for a moment makes it a case for the system.
    for _ in 0..5 {
        if tried.result == Ok(false) {
            std::thread::sleep(Duration::from_millis(100));
            tried = attempt(from, to, patience, cancel_after);
        }
    }
    tried
}

/// No two pieces are alike, so nothing can arrive at the wrong place unnoticed.
fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ len as u64;
    let mut data = Vec::with_capacity(len + 8);
    while data.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        data.extend_from_slice(&x.to_le_bytes());
    }
    data.truncate(len);
    data
}

fn suited() -> bool {
    let (_t, d) = temp();
    fs::write(d.join("x"), "x").unwrap();
    // Not to be skipped only because a virus scanner has the file open for a moment.
    let opens = || Source::open(&d.join("x")).is_ok();
    let later = |_| {
        std::thread::sleep(Duration::from_millis(50));
        opens()
    };
    let suited = !missing(SPARSE | STREAMS) && (opens() || (0..5).any(later));
    if !suited {
        println!("not tested: this drive is not used for the fast way");
    }
    suited
}

#[test]
fn contents_arrive_whatever_the_size() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    let mut sizes = vec![1, 2, PIECE * 5 + 12_345, PIECE * THREADS * 2];
    for edge in [512, SECTOR, CACHED_STEP, PIECE, PIECE * 2, PIECE * THREADS] {
        sizes.extend([edge - 1, edge, edge + 1]);
    }
    for size in sizes {
        let data = noise(size);
        fs::write(&from, &data).unwrap();
        for patience in [DIRECT, CHANGING] {
            let tried = attempt_suited(&from, &to, patience, None);
            assert_eq!(tried.result, Ok(true), "{size}");
            assert_eq!(tried.counted, size as u64);
            assert!(fs::read(&to).unwrap() == data, "{size} bytes differ");
            fs::remove_file(&to).unwrap();
        }
    }
}

#[test]
fn a_piece_that_arrives_in_part_is_never_taken_for_complete() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    let size = PIECE * 5 + 12_345;
    let data = noise(size);
    fs::write(&from, &data).unwrap();
    for at in (0..size as u64).step_by(PIECE) {
        for patience in [DIRECT, CHANGING] {
            let cut = |write| Patience {
                cut: Some((write, at)),
                ..patience
            };
            // Written in part: the system has to do it, and nothing is left or counted.
            let tried = attempt(&from, &to, cut(true), None);
            assert_eq!(tried.result, Ok(false), "{at}");
            assert_eq!(tried.counted, 0);
            assert!(!to.exists());
            // Read in part: the rest is read from the right place.
            let tried = attempt_suited(&from, &to, cut(false), None);
            assert_eq!(tried.result, Ok(true), "{at}");
            assert!(fs::read(&to).unwrap() == data, "differs at {at}");
            fs::remove_file(&to).unwrap();
        }
    }
}

#[test]
fn everything_else_is_as_the_system_copies_it() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let from = d.join("from");
    let rights = [d.join("open"), d.join("closed")];
    for folder in &rights {
        fs::create_dir(folder).unwrap();
    }
    let user = [
        rights[1].to_str().unwrap(),
        "/grant",
        "*S-1-5-11:(OI)(CI)(RX)",
    ];
    assert!(tool("icacls", &user));
    // Its files are not to be searched by contents.
    set_attrs(&rights[1], 0x2010);
    let data = noise(PIECE + 77);
    for (i, attrs) in [0x20, 0x80, 0x01, 0x02, 0x04, 0x27, 0x2020]
        .into_iter()
        .enumerate()
    {
        let _ = fs::remove_file(&from);
        fs::write(&from, &data).unwrap();
        if i % 2 == 0 {
            fs::write(mark_of(&from), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        }
        set_times(&from, 100_000 + i as u64);
        set_attrs(&from, attrs);
        for folder in &rights {
            // New names each time: the system gives a file the creation time of one of that name deleted just before.
            let name = |whose| folder.join(format!("{whose} {i}"));
            let (ours, theirs) = (name("ours"), name("theirs"));
            let start = std::time::SystemTime::now() - Duration::from_secs(1);
            let stop = std::sync::atomic::AtomicI32::new(0);
            disk::copy_to(&from, &theirs, false, &stop, None, std::ptr::null_mut()).unwrap();
            for patience in [DIRECT, CHANGING] {
                assert_eq!(
                    attempt_suited(&from, &ours, patience, None).result,
                    Ok(true)
                );
                let look = |path: &Path| {
                    let m = fs::metadata(path).unwrap();
                    let created_now = m.created().unwrap() > start;
                    let about = (m.file_attributes(), m.last_write_time(), created_now);
                    (about, m.len(), streams(path), sddl(path))
                };
                assert_eq!(look(&ours), look(&theirs), "attributes {attrs:x}");
                assert!(fs::read(&ours).unwrap() == data);
                if attrs & 1 == 0 {
                    // Also later, when the system has written everything it still had in memory.
                    disk::flush(&ours).unwrap();
                    assert_eq!(look(&ours).0.1, look(&theirs).0.1);
                }
                set_attrs(&ours, 0x80);
                fs::remove_file(&ours).unwrap();
            }
            set_attrs(&theirs, 0x80);
            fs::remove_file(&theirs).unwrap();
        }
        set_attrs(&from, 0x80);
    }
}

#[test]
fn unusual_files_are_left_to_the_system() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let data = noise(300_000);
    let file = |name: &str| {
        let path = d.join(name);
        fs::write(&path, &data).unwrap();
        path
    };
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    fs::create_dir(d.join("t")).unwrap();
    let mut cases = vec![file("stream")];
    fs::write(text(&cases[0]) + ":other", "x").unwrap();
    // Without contents, but there.
    cases.push(file("empty stream"));
    fs::write(text(&cases[1]) + ":other", "").unwrap();
    cases.push(file("large mark"));
    fs::write(mark_of(&cases[2]), vec![1; MAX_MARK as usize + 1]).unwrap();
    cases.push(file("many streams"));
    for i in 0..40 {
        fs::write(format!("{}:{i:060}", text(&cases[3])), "x").unwrap();
    }
    for (name, program, args) in [
        ("compressed", "compact", ["/c", ""]),
        ("sparse", "fsutil", ["sparse", "setflag"]),
    ] {
        let path = file(name);
        let mut args = args.to_vec();
        let shown = text(&path);
        args.retain(|a| !a.is_empty());
        args.push(&shown);
        if tool(program, &args) {
            cases.push(path);
        } else {
            println!("not tested: {name}");
        }
    }
    cases.push(d.join("empty"));
    fs::write(d.join("empty"), "").unwrap();
    cases.push(d.join("missing"));
    cases.push(d.join("t"));
    if std::os::windows::fs::symlink_file(&cases[0], d.join("link")).is_ok() {
        cases.push(d.join("link"));
    }
    let to = d.join("t/to");
    for from in &cases {
        let tried = attempt(from, &to, DIRECT, None);
        assert_eq!((tried.result, tried.counted), (Ok(false), 0), "{from:?}");
        assert!(names(&d.join("t")).is_empty(), "{from:?}");
    }
    let plain = file("plain");
    // What is there already is not touched.
    fs::write(&to, "old").unwrap();
    assert_eq!(attempt(&plain, &to, DIRECT, None).result, Ok(false));
    assert_eq!(fs::read(&to).unwrap(), b"old");
    fs::remove_file(&to).unwrap();
    if tool("compact", &["/c", &text(&d.join("t"))]) {
        assert_eq!(attempt(&plain, &to, DIRECT, None).result, Ok(false));
        assert!(!to.exists());
    }
}

#[test]
fn a_full_drive_is_noticed_before_the_start() {
    if !suited() {
        return;
    }
    let _alone = ALONE.lock();
    let (_t, d) = temp();
    let size = disk::Volume::of(&d).free + (1 << 40);
    soon(|| {
        // Another test may just have found the drive too slow.
        *SLOW.lock() = None;
        match Target::create(&d.join("to"), false, size) {
            Err(Stop::Trouble(Trouble::Full)) => Ok(()),
            Err(other) => Err(other),
            Ok(_) => panic!("there is no space for that"),
        }
    });
    assert!(names(&d).is_empty());
}

#[test]
fn a_source_that_shrinks_or_grows_is_not_taken_for_complete() {
    if !suited() {
        return;
    }
    let _alone = ALONE.lock();
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    for change in [-1i64, -5_000_000, 1] {
        let size = PIECE * 3 + 5;
        fs::write(&from, noise(size)).unwrap();
        let control = Arc::new(OpControl::default());
        let shared = Shared::new(Arc::default(), control, quiet());
        let crew = Crew::new(&shared, 0, true);
        let mut source = soon(|| Source::open(&from));
        // Nobody could do that with the handle it comes with; the check has to work all the same.
        source.file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            .open(&from)
            .unwrap();
        let target = soon(|| {
            // A busy drive may count as too slow for a while.
            *SLOW.lock() = None;
            Target::create(&to, false, source.size)
        });
        let writer = OpenOptions::new().write(true).open(&from).unwrap();
        writer.set_len((size as i64 + change) as u64).unwrap();
        let counted = AtomicU64::new(0);
        let result = Line::new(&source, &target, &crew, &counted, DIRECT)
            .run()
            .and_then(|()| target.finish(&source));
        assert!(matches!(result, Err(Stop::Unsuited)), "{change}");
        drop(source);
        // `finish` has taken the target along; if it was not reached, it went out of scope with the closure.
        let left = names(&d);
        assert_eq!(left, ["from"], "{change}");
    }
}

#[test]
fn nobody_writes_to_the_source_meanwhile() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    fs::write(&from, noise(PIECE + 5)).unwrap();
    let write = || OpenOptions::new().write(true).open(&from);
    let source = soon(|| Source::open(&from));
    assert!(write().is_err());
    // Reading does not disturb.
    assert!(fs::File::open(&from).is_ok());
    drop(source);
    // Who has begun before is a case for the system, which knows whether to copy all the same.
    let writer = write().unwrap();
    assert_eq!(attempt(&from, &to, DIRECT, None).result, Ok(false));
    assert!(!to.exists());
    drop(writer);
    assert_eq!(attempt_suited(&from, &to, DIRECT, None).result, Ok(true));
}

#[test]
fn cancelling_is_quick_and_leaves_nothing() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    // Nothing but zeros, which need not be written for that.
    fs::File::create(&from).unwrap().set_len(3 << 30).unwrap();
    for patience in [DIRECT, CHANGING] {
        for after in [0, 5, 40] {
            let tried = attempt_suited(&from, &to, patience, Some(Duration::from_millis(after)));
            assert_eq!(tried.result, Err(Trouble::Cancelled));
            assert_eq!((tried.counted, names(&d)), (0, vec!["from".to_owned()]));
            println!("stopped after {:?}", tried.taken);
            // Much more than needed, for busy computers.
            assert!(tried.taken < Duration::from_secs(5), "{:?}", tried.taken);
        }
    }
}

/// A virus scanner may have a file open for a moment.
fn soon<T>(mut open: impl FnMut() -> Result<T, Stop>) -> T {
    let start = Instant::now();
    loop {
        match open() {
            Ok(done) => return done,
            Err(e) => assert!(start.elapsed() < Duration::from_secs(10), "{e:?}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn defer(last: impl FnMut()) -> impl Drop {
    struct Defer<F: FnMut()>(F);
    impl<F: FnMut()> Drop for Defer<F> {
        fn drop(&mut self) {
            (self.0)();
        }
    }
    Defer(last)
}

#[test]
fn pausing_stops_the_work_and_loses_nothing() {
    if !suited() {
        return;
    }
    let _alone = ALONE.lock();
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    let data = noise(PIECE * THREADS * 4 + 77);
    fs::write(&from, &data).unwrap();
    let control = Arc::new(OpControl::default());
    let shared = Shared::new(Arc::default(), control.clone(), quiet());
    let crew = Crew::new(&shared, 0, true);
    let source = soon(|| Source::open(&from));
    let target = soon(|| {
        *SLOW.lock() = None;
        Target::create(&to, false, source.size)
    });
    let counted = AtomicU64::new(0);
    control.set_paused(true);
    std::thread::scope(|scope| {
        // If something is wrong, the threads must not be waited for while they are paused.
        let _go_on = defer(|| control.set_paused(false));
        let work = scope.spawn(|| Line::new(&source, &target, &crew, &counted, DIRECT).run());
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(counted.load(Ordering::Relaxed), 0);
        assert!(!work.is_finished());
        control.set_paused(false);
        // Once more on the way, wherever that is.
        while counted.load(Ordering::Relaxed) == 0 && !work.is_finished() {
            std::thread::yield_now();
        }
        control.set_paused(true);
        // What is under way is still finished, one piece per thread at most, however long the drive takes.
        std::thread::sleep(Duration::from_millis(5));
        let before = counted.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(300));
        let more = counted.load(Ordering::Relaxed) - before;
        assert!(more <= (PIECE * THREADS) as u64, "{more}");
        control.set_paused(false);
        assert!(work.join().unwrap().is_ok());
    });
    target.finish(&source).unwrap();
    assert!(fs::read(&to).unwrap() == data);
}

#[test]
fn a_piece_that_cannot_be_read_leaves_the_file_to_the_system() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    fs::write(&from, noise(PIECE * 6)).unwrap();
    let other = fs::File::open(&from).unwrap();
    let mut place = OVERLAPPED::default();
    place.Anonymous.Anonymous.Offset = (PIECE * 4 + 5) as u32;
    // SAFETY: valid handle. The lock ends when `other` is closed.
    unsafe {
        LockFileEx(
            HANDLE(other.as_raw_handle()),
            LOCKFILE_EXCLUSIVE_LOCK,
            None,
            10,
            0,
            &mut place,
        )
    }
    .unwrap();
    for patience in [DIRECT, CHANGING] {
        let tried = attempt(&from, &to, patience, None);
        assert_eq!((tried.result, tried.counted), (Ok(false), 0));
        assert_eq!(names(&d), ["from"]);
    }
    drop(other);
    assert_eq!(attempt_suited(&from, &to, DIRECT, None).result, Ok(true));
}

/// Encrypting a file would create a key for the user, so only the decision is tested.
#[test]
fn encrypted_and_other_special_files_do_not_count_as_plain() {
    use windows::Win32::Storage::FileSystem::*;
    for special in [
        FILE_ATTRIBUTE_ENCRYPTED,
        FILE_ATTRIBUTE_COMPRESSED,
        FILE_ATTRIBUTE_SPARSE_FILE,
        FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_OFFLINE,
        FILE_ATTRIBUTE_INTEGRITY_STREAM,
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        FILE_ATTRIBUTE_DIRECTORY,
    ] {
        assert_eq!(PLAIN & special.0, 0);
    }
}

#[test]
fn a_stutter_does_not_make_a_drive_slow() {
    let begin = Instant::now();
    // Pieces, one after the other, which take these times in milliseconds: the number of those written before the end.
    let written = |times: &mut dyn Iterator<Item = f64>| {
        let mut pace = Pace::new();
        pace.last = begin;
        let mut start = begin;
        times
            .take_while(|ms| {
                let end = start + Duration::from_secs_f64(ms / 1e3);
                !pace.is_slow(PIECE, std::mem::replace(&mut start, end), end, &PATIENCE)
            })
            .count()
    };
    // 5 GB/s with a pause of 60 ms after every 400 MB, as when the drive still has something else to write.
    let mut stutters = (1..=1000).map(|i| if i % 100 == 0 { 60.0 } else { 0.8 });
    assert_eq!(written(&mut stutters), 1000);
    // 1 GB/s from the beginning, and after the quick memory of the drive is full.
    assert!(written(&mut std::iter::repeat(4.0)) < 20);
    let full = written(&mut (0..5000).map(|i| if i < 1000 { 0.8 } else { 4.0 }));
    assert!((1000..1150).contains(&full), "{full}");
}

#[test]
fn a_slow_drive_gets_a_rest() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let from = d.join("from");
    fs::write(&from, noise(PIECE * 2)).unwrap();
    let _alone = ALONE.lock();
    *SLOW.lock() = None;
    let shared = Shared::new(Arc::default(), Arc::default(), quiet());
    let crew = Crew::new(&shared, 0, true);
    // A virus scanner may have the source open for a moment.
    let sooner_or_later = |to: &str, patience| {
        (0..20).any(|_| {
            *SLOW.lock() = None;
            let done = copy_by(&from, &d.join(to), false, &crew, patience) == Ok(true);
            if !done {
                std::thread::sleep(Duration::from_millis(50));
            }
            done
        })
    };
    assert!(sooner_or_later("1", CHANGING));
    assert_eq!(
        copy_by(&from, &d.join("2"), false, &crew, DIRECT),
        Ok(false)
    );
    assert!(!d.join("2").exists());
    assert!(sooner_or_later("2", DIRECT));
    // Found out soon enough, the file goes back to the system.
    fs::write(&from, noise(PIECE * THREADS * 8)).unwrap();
    let or_system = Patience {
        or_system: true,
        ..CHANGING
    };
    assert_eq!(
        copy_by(&from, &d.join("3"), false, &crew, or_system),
        Ok(false)
    );
    assert!(!d.join("3").exists());
    *SLOW.lock() = None;
}

/// As long as the system writes out what is in its cache, it copies faster itself.
#[test]
fn a_drive_with_much_to_write_is_left_to_the_system() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let (from, to) = (d.join("from"), d.join("to"));
    fs::write(&from, noise(1 << 20)).unwrap();
    // Just written, so there is something.
    let left = unwritten();
    assert!((1 << 20..1 << 40).contains(&left), "{left}");
    let patience = Patience {
        unwritten: 0,
        ..PATIENCE
    };
    assert_eq!(attempt(&from, &to, patience, None).result, Ok(false));
    assert!(!to.exists());
    let patience = Patience {
        or_system: true,
        ..DIRECT
    };
    assert_eq!(attempt_suited(&from, &to, patience, None).result, Ok(true));
}

#[test]
fn files_that_have_to_be_read_from_the_drive_are_recognised() {
    if !suited() {
        return;
    }
    let (_t, d) = temp();
    let from = d.join("from");
    fs::write(&from, noise(64 << 20)).unwrap();
    disk::flush(&from).unwrap();
    let shared = Shared::new(Arc::default(), Arc::default(), quiet());
    let crew = Crew::new(&shared, 0, true);
    let cached = || soon(|| Source::open(&from)).is_cached(&crew).unwrap();
    fs::read(&from).unwrap();
    // On a busy processor it may go unnoticed, but not every time.
    let noticed = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        cached()
    });
    assert!(noticed);
    // Another program (the virus scanner) may have it open just then, which keeps it in the cache.
    let forgotten = (0..20).any(|_| {
        forget(&from);
        !cached()
    });
    if !forgotten {
        println!("not tested: the file stays in the cache");
    }
}

/// Opened like this by nobody else, a file is dropped from the cache.
fn forget(path: &Path) {
    let flag = FILE_FLAG_NO_BUFFERING.0;
    drop(
        OpenOptions::new()
            .read(true)
            .custom_flags(flag)
            .open(path)
            .unwrap(),
    );
}

/// `FX_LARGE_DIR` = folder on the drive, `FX_LARGE` = for example `cached 2048 5`: whether the source is in the file
/// cache (else `cold`), size in MB, number of rounds. Alternates between the system's copy function and ours.
#[test]
#[ignore = "measurement, writes many gigabytes"]
fn large_speed() {
    let (Some(d), Ok(what)) = (std::env::var_os("FX_LARGE_DIR"), std::env::var("FX_LARGE")) else {
        return;
    };
    let d = PathBuf::from(d);
    let words: Vec<_> = what.split(' ').collect();
    let (cached, size, rounds) = (words[0] == "cached", words[1], words[2].parse().unwrap());
    let (from, temporary, to) = (d.join(format!("large-{size}")), d.join("~t"), d.join("to"));
    let size = size.parse::<u64>().unwrap() << 20;
    if !from.exists() {
        let mut file = fs::File::create(&from).unwrap();
        for i in 0..size >> 20 {
            std::io::Write::write_all(&mut file, &noise((1 << 20) + i as usize)[..1 << 20])
                .unwrap();
        }
        file.sync_all().unwrap();
    }
    let shared = Shared::new(Arc::default(), Arc::default(), quiet());
    let mut times = [const { Vec::new() }; 2];
    for _ in 0..rounds {
        for (ours, times) in times.iter_mut().enumerate() {
            if cached {
                let mut buffer = vec![0; PIECE];
                let mut file = fs::File::open(&from).unwrap();
                while std::io::Read::read(&mut file, &mut buffer).unwrap() > 0 {}
            } else {
                forget(&from);
            }
            let crew = Crew::new(&shared, size, true);
            let start = Instant::now();
            // Each round finds out for itself how fast the drive is.
            *SLOW.lock() = None;
            let done = ours == 1 && copy(&from, &temporary, false, &crew).unwrap();
            if !done {
                disk::copy_to(
                    &from,
                    &temporary,
                    false,
                    &crew.stop,
                    None,
                    std::ptr::null_mut(),
                )
                .unwrap();
            }
            disk::rename_new(&temporary, &to).unwrap();
            let complete = start.elapsed();
            disk::flush(&to).unwrap();
            let kind = match (ours, done, SLOW.lock().is_some()) {
                (0, ..) => ' ',
                (_, false, _) => '-',
                (_, _, true) => '~',
                _ => '+',
            };
            times.push((complete, start.elapsed(), kind));
            fs::remove_file(&to).unwrap();
        }
    }
    for (name, times) in ["system", "ours"].iter().zip(&mut times) {
        let all: Vec<_> = times
            .iter()
            .map(|t| format!("{}{}/{}", t.2, t.0.as_millis(), t.1.as_millis()))
            .collect();
        let middle = times.len() / 2;
        times.sort_by_key(|t| t.1);
        let on_disk = times[middle].1;
        times.sort_by_key(|t| t.0);
        println!(
            "{what:16} {name:7} done {:5} ms, on disk {:5} ms   {}",
            times[middle].0.as_millis(),
            on_disk.as_millis(),
            all.join(" ")
        );
    }
}
