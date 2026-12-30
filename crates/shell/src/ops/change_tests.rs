//! Changes that are hard to notice while files are copied or moved, and copies that end in the middle.
use super::fidelity::{sddl, tool};
use super::safety_tests::{WAYS, transfer, wait_for_an_odd_second};
use super::tests::{
    HARD_LINKS, LINKS, PATIENCE, RIGHTS, STREAMS, copy, elsewhere, missing, mv, names, quiet, read,
    run, temp, write,
};
use super::transfer_tests::answered;
use super::*;
use fx_core::ops::Resolution;
use parking_lot::Mutex;
use std::cell::Cell;
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, UNIX_EPOCH};
use windows::Win32::Storage::FileSystem::{
    FILE_BASIC_INFO, FILE_WRITE_ATTRIBUTES, FileBasicInfo, SetFileInformationByHandle,
};

/// Gives a file these times (in units of 100 ns); zero leaves one as it is.
fn stamp(path: &Path, modified: i64, changed: i64) {
    let file = disk::open(path, FILE_WRITE_ATTRIBUTES.0, 0).unwrap();
    stamp_open(&file, modified, changed);
}

fn stamp_open(file: &fs::File, modified: i64, changed: i64) {
    let info = FILE_BASIC_INFO {
        LastWriteTime: modified,
        ChangeTime: changed,
        ..Default::default()
    };
    // SAFETY: structure and size match the class.
    unsafe {
        let size = size_of_val(&info) as u32;
        let info = (&raw const info).cast();
        SetFileInformationByHandle(disk::handle(file), FileBasicInfo, info, size).unwrap();
    }
}

/// A drive in another computer, with a clock of its own (simulated).
#[derive(Clone, Copy, Debug)]
pub struct Server {
    /// Seconds.
    ahead: i64,
    /// Seconds.
    step: i64,
    /// Knows when a file was really changed, whatever date it is given.
    tells_changes: bool,
}

impl Server {
    fn now(&self) -> i64 {
        const FROM_1601_TO_1970: i64 = 11_644_473_600;
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs() as i64 + FROM_1601_TO_1970 + self.ahead;
        now / self.step * self.step * 10_000_000
    }
    /// Gives an open file, just created or given another date, the times it would have on this drive.
    pub fn stamp_open(&self, file: &fs::File, date: u64) {
        let is_new = date.abs_diff(clock::now()) < 60 * 10_000_000;
        let date = if is_new { self.now() } else { date as i64 };
        stamp_open(
            file,
            date,
            if self.tells_changes { self.now() } else { date },
        );
    }
    /// Until dropped, everything in `folder` is on this drive.
    fn holds(&self, folder: &Path) -> Simulated {
        let mut clock = clock::Clock::OWN;
        clock::SERVER.lock().push((folder.into(), *self, clock));
        // Asked like a real one, but only once.
        clock = clock::Clock::ask(folder);
        for server in clock::SERVER.lock().iter_mut() {
            if server.0 == folder {
                server.2 = clock;
            }
        }
        Simulated(folder.into())
    }
    /// Saves a file at `now`; `date`: and then puts this date on it.
    fn save(&self, path: &Path, text: &str, date: Option<i64>) {
        let now = self.now();
        let date = date.unwrap_or(now);
        // A virus scanner may have it open for a moment.
        let start = Instant::now();
        while let Err(e) = fs::write(path, text) {
            assert!(
                e.raw_os_error() == Some(32) && start.elapsed() < PATIENCE,
                "{e}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        stamp(path, date, if self.tells_changes { now } else { date });
    }
}

struct Simulated(PathBuf);
impl Drop for Simulated {
    fn drop(&mut self) {
        clock::SERVER
            .lock()
            .retain(|(folder, ..)| *folder != self.0);
    }
}

type Meeting = (PathBuf, Sender<()>, Receiver<()>);
/// Moves of these items stop when everything has been copied and nothing deleted.
static STOPS: Mutex<Vec<Meeting>> = Mutex::new(Vec::new());

pub fn copied(first: &Path) {
    let first = crate::util::plain(first);
    let mut stops = STOPS.lock();
    if let Some(i) = stops.iter().position(|stop| stop.0 == first) {
        let (_, arrived, go_on) = stops.remove(i);
        drop(stops);
        let _ = arrived.send(());
        let _ = go_on.recv();
    }
}

/// Moves `s/f` to another drive (from this server), and calls `change` when it has been copied but not yet deleted. That
/// says whether it could do what it wanted.
fn changed_after_copying(
    server: Option<Server>,
    prepare: impl Fn(&Path),
    change: impl Fn(&Path) -> bool,
) -> Option<(OpOutcome, TempTree)> {
    for _ in 0..10 {
        let (guard, d) = temp();
        let file = write(&d.join("s/f"), "one");
        fs::create_dir(d.join("t")).unwrap();
        let _server = server.map(|s| s.holds(&d));
        let (arrived, at_the_stop) = channel();
        let (go_on, wait) = channel();
        STOPS.lock().push((file.clone(), arrived, wait));
        prepare(&file);
        let handle = start_engine(mv(&[&file], &d.join("t"), false), 0, quiet(), true);
        at_the_stop.recv_timeout(PATIENCE).unwrap();
        assert!(read(d.join("t/f")) == "one" && file.exists());
        let changed = change(&file);
        go_on.send(()).unwrap();
        let out = handle.outcome.recv_timeout(PATIENCE).unwrap();
        if changed {
            return Some((out, (guard, d)));
        }
    }
    println!("never at the right moment");
    None
}
type TempTree = (tempfile::TempDir, PathBuf);

fn date_of(path: &Path) -> i64 {
    held::facts(&literal(path).unwrap(), false)
        .unwrap()
        .modified as i64
}

/// Some programs put the old date back after a change: tag editors for music, sync tools, archivers.
#[test]
fn a_change_with_its_date_put_back_is_not_lost() {
    for stream in [false, true] {
        if stream && missing(STREAMS) {
            continue;
        }
        let part = |file: &Path| {
            let mut name = file.as_os_str().to_owned();
            name.push(if stream { ":note" } else { "" });
            PathBuf::from(name)
        };
        let (out, (_t, d)) = changed_after_copying(
            None,
            |file| fs::write(part(file), "one").unwrap(),
            |file| {
                let date = date_of(file);
                fs::write(part(file), "TWO").unwrap();
                stamp(file, date, 0);
                true
            },
        )
        .expect("never at the right moment");
        assert!(d.join("s/f").exists(), "stream {stream}: lost {out:?}");
        assert_eq!(read(part(&d.join("s/f"))), "TWO", "{out:?}");
        assert_eq!(out.errors.len(), 1, "{out:?}");
    }
}

/// What virus scanners, the search index and others do to a file without changing its contents is no reason to keep it.
#[test]
fn harmless_changes_do_not_stop_a_move() {
    for case in ["attributes", "saved the same", "rights", "another name"] {
        if case == "rights" && missing(RIGHTS) || case == "another name" && missing(HARD_LINKS) {
            continue;
        }
        let (out, (_t, d)) = changed_after_copying(
            None,
            |_| {},
            |file| {
                match case {
                    "attributes" => disk::set_attributes(file, 0x22).unwrap(),
                    "saved the same" => {
                        let date = date_of(file);
                        fs::write(file, "one").unwrap();
                        stamp(file, date, 0);
                    }
                    "rights" => assert!(tool(
                        "icacls",
                        &[file.to_str().unwrap(), "/grant", "*S-1-1-0:(R)"]
                    )),
                    _ => fs::hard_link(file, file.with_extension("other")).unwrap(),
                }
                true
            },
        )
        .expect("never at the right moment");
        assert!(out.errors.is_empty(), "{case}: {out:?}");
        assert!(
            !d.join("s/f").exists() && read(d.join("t/f")) == "one",
            "{case}: {out:?}"
        );
    }
}

/// (ahead, step) in seconds.
const CLOCKS: [(i64, i64); 5] = [(3600, 1), (-3600, 2), (37, 2), (-800_000_000, 1), (0, 1)];

/// The original is changed again within one step of the server's clock.
#[test]
fn a_second_change_of_an_original_on_a_server_is_not_lost() {
    let mut tested = 0;
    for tells_changes in [true, false] {
        for (ahead, step) in CLOCKS {
            // Those that do not tell are treated alike, whatever their clock.
            if !tells_changes && ahead != 3600 {
                continue;
            }
            let server = Server {
                ahead,
                step,
                tells_changes,
            };
            let what = format!("{server:?}");
            let saved = Cell::new(0);
            let result = changed_after_copying(
                Some(server),
                |file| {
                    wait_for_an_odd_second();
                    server.save(file, "one", None);
                    saved.set(date_of(file));
                },
                |file| {
                    // Otherwise the time shows it anyway.
                    server.now() == saved.get() && {
                        server.save(file, "TWO", None);
                        true
                    }
                },
            );
            // On a very busy computer everything may take longer than such a step.
            let Some((out, (_t, d))) = result else {
                continue;
            };
            tested += 1;
            assert!(
                d.join("s/f").exists() && read(d.join("s/f")) == "TWO",
                "{what}: lost {out:?}"
            );
            assert_eq!(out.errors.len(), 1, "{what}: {out:?}");
        }
    }
    println!("{tested} of 6 kinds of servers tested");
}

/// Some servers give the date for the time of the last change: then only the contents can tell.
#[test]
fn servers_that_do_not_know_about_changes_are_not_believed() {
    let server = Server {
        ahead: 0,
        step: 1,
        tells_changes: false,
    };
    let old = server.now() - 1_000_000_000_007;
    let (out, (_t, d)) = changed_after_copying(
        Some(server),
        |file| server.save(file, "one", Some(old)),
        |file| {
            server.save(file, "TWO", Some(old));
            true
        },
    )
    .expect("never at the right moment");
    assert!(
        d.join("s/f").exists() && read(d.join("s/f")) == "TWO",
        "lost {out:?}"
    );
    assert_eq!(out.errors.len(), 1, "{out:?}");
}

/// Reading everything twice is only for doubtful cases.
#[test]
fn ordinary_moves_compare_nothing() {
    let (_t, d) = temp();
    let file = write(&d.join("s/f"), "x");
    let path = literal(&file).unwrap();
    if held::facts(&path, false).unwrap().changed == 0 {
        println!("this drive does not keep the time of the last change: not tested");
        return;
    }
    let compared = |file: &Path| same::COMPARED.lock().iter().any(|f| f == file);
    fs::create_dir(d.join("t")).unwrap();
    // Within one step of the clock another change would not show.
    std::thread::sleep(Duration::from_millis(100));
    let (out, _) = answered(mv(&[&file], &d.join("t"), false), true, |_| {
        Resolution::Skip
    });
    assert!(
        out.errors.is_empty() && !compared(&file) && !file.exists(),
        "{out:?}"
    );
    let (out, (_t, d)) = changed_after_copying(
        None,
        |_| {},
        |file| {
            disk::set_attributes(file, 0x22).unwrap();
            true
        },
    )
    .expect("never at the right moment");
    assert!(out.errors.is_empty() && compared(&d.join("s/f")), "{out:?}");
}

/// Same for a file that is to be replaced, between the question about it and the answer.
#[test]
fn a_second_change_of_a_target_on_a_server_is_noticed() {
    // Most of the time is spent waiting, so all at once.
    std::thread::scope(|scope| {
        for (i, (ahead, step)) in CLOCKS.into_iter().enumerate() {
            let (moving, far) = WAYS[i % WAYS.len()];
            scope.spawn(move || {
                let server = Server {
                    ahead,
                    step,
                    tells_changes: true,
                };
                let (_t, d) = temp();
                let _server = server.holds(&d);
                let source = write(&d.join("s/f"), "new");
                let target = write(&d.join("t/f"), "");
                wait_for_an_odd_second();
                server.save(&target, "old", None);
                let asked = Cell::new(0);
                let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
                    asked.set(asked.get() + 1);
                    if asked.get() > 1 {
                        return Resolution::Skip;
                    }
                    server.save(&target, "OLD", None);
                    Resolution::Replace
                });
                let what = format!("{server:?} moving {moving} far {far}: {out:?}");
                assert_eq!(asked.get(), 2, "{what}");
                assert_eq!((read(&target), read(&source)), ("OLD".into(), "new".into()));
            });
        }
    });
}

/// Same with its date put back.
#[test]
fn a_target_with_its_date_put_back_is_asked_about_again() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let source = write(&d.join("s/f"), "new");
        let target = write(&d.join("t/f"), "old");
        if held::facts(&literal(&target).unwrap(), false)
            .unwrap()
            .changed
            == 0
        {
            println!("not tested: this drive does not keep the time of the last change");
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
        let asked = Cell::new(0);
        let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
            asked.set(asked.get() + 1);
            if asked.get() > 1 {
                return Resolution::Skip;
            }
            let date = date_of(&target);
            fs::write(&target, "OLD").unwrap();
            stamp(&target, date, 0);
            Resolution::Replace
        });
        let what = format!("moving {moving} far {far}: {out:?}");
        assert_eq!(asked.get(), 2, "{what}");
        assert_eq!((read(&target), read(&source)), ("OLD".into(), "new".into()));
    }
}

/// Something that changes nothing but the attributes again and again does not keep the user busy.
#[test]
fn harmless_changes_of_a_target_are_asked_about_once() {
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let source = write(&d.join("s/f"), "new");
        let target = write(&d.join("t/f"), "old");
        std::thread::sleep(Duration::from_millis(100));
        let asked = Cell::new(0u32);
        let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
            asked.set(asked.get() + 1);
            disk::set_attributes(&target, 0x20 + asked.get() % 2 * 2).unwrap();
            Resolution::Replace
        });
        let what = format!("moving {moving} far {far}: asked {} {out:?}", asked.get());
        assert!((1..=2).contains(&asked.get()), "{what}");
        assert!(out.errors.is_empty() && read(&target) == "new", "{what}");
    }
}

/// Another program is just deleting the file. Until it has finished the system denies all access, even to look at it.
#[test]
fn a_target_that_is_being_deleted_is_waited_for() {
    use windows::Win32::Storage::FileSystem::*;
    for (moving, far) in WAYS {
        let (_t, d) = temp();
        let source = write(&d.join("s/f"), "new");
        let target = write(&d.join("t/f"), "old");
        std::thread::sleep(Duration::from_millis(100));
        let (out, _) = answered(transfer(moving, &[&source], &d.join("t")), far, |_| {
            let file = disk::open(&target, DELETE.0, 0).unwrap();
            let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
            // SAFETY: structure and size match the class.
            unsafe {
                let size = size_of_val(&info) as u32;
                let info = (&raw const info).cast();
                SetFileInformationByHandle(disk::handle(&file), FileDispositionInfo, info, size)
            }
            .unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                drop(file);
            });
            Resolution::Replace
        });
        let what = format!("moving {moving} far {far}: {out:?}");
        assert!(out.errors.is_empty() && read(&target) == "new", "{what}");
    }
}

/// Before the originals go the names of the copies must be on the disk. If that cannot be had, the originals stay.
#[test]
fn originals_stay_if_the_names_of_the_copies_may_not_last() {
    if missing(RIGHTS) {
        return;
    }
    for strict in [false, true] {
        let (_t, d) = temp();
        let (file, into) = (d.join("s/f"), d.join("t"));
        fs::create_dir(d.join("s")).unwrap();
        fs::create_dir(&into).unwrap();
        if strict {
            may_not_delete_in(&into);
        }
        // Large enough to have a temporary name first.
        fs::write(&file, vec![5; 3 << 20]).unwrap();
        let (arrived, at_the_stop) = channel();
        let (go_on, wait) = channel();
        STOPS.lock().push((file.clone(), arrived, wait));
        let handle = start_engine(mv(&[&file], &into, false), 0, quiet(), true);
        at_the_stop.recv_timeout(PATIENCE).unwrap();
        // From now on nobody can open anything there for writing.
        for path in [&into.join("f"), &into] {
            let path = path.to_str().unwrap();
            assert!(tool("icacls", &[path, "/deny", "*S-1-1-0:(WD,AD)"]));
        }
        go_on.send(()).unwrap();
        let out = handle.outcome.recv_timeout(PATIENCE).unwrap();
        tool("icacls", &[into.to_str().unwrap(), "/reset", "/T", "/C"]);
        assert!(into.join("f").exists());
        // Where that is to be expected, the file has been kept open for it.
        assert_eq!(file.exists(), !strict, "{out:?}");
        assert_eq!(out.errors.len(), usize::from(!strict), "{out:?}");
    }
}

/// The same where nobody knows in which order the drive writes: then every single name counts.
#[test]
fn every_name_has_to_last_where_the_order_is_not_known() {
    if missing(RIGHTS) {
        return;
    }
    let (_t, d) = temp();
    let (from, into) = (d.join("s"), d.join("t"));
    fs::create_dir(&from).unwrap();
    fs::create_dir(&into).unwrap();
    for name in ["a", "b", "c"] {
        fs::write(from.join(name), vec![5; 3 << 20]).unwrap();
    }
    let sources = ["a", "b", "c"].map(|name| from.join(name));
    let (arrived, at_the_stop) = channel();
    let (go_on, wait) = channel();
    STOPS.lock().push((sources[0].clone(), arrived, wait));
    let shared = Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()));
    let out = std::thread::scope(|scope| {
        let work = scope.spawn(|| {
            let mut engine = Engine::new(shared.clone(), 0, true);
            engine.no_order = true;
            engine.run(mv(&[&sources[0], &sources[1], &sources[2]], &into, false));
            shared.take_outcome()
        });
        at_the_stop.recv_timeout(PATIENCE).unwrap();
        let path = into.join("b");
        let path = path.to_str().unwrap();
        assert!(tool("icacls", &[path, "/deny", "*S-1-1-0:(WD,AD)"]));
        go_on.send(()).unwrap();
        let out = work.join().unwrap();
        tool("icacls", &[path, "/reset"]);
        out
    });
    assert_eq!(names(&from), ["b"], "{out:?}");
    assert_eq!(names(&into), ["a", "b", "c"], "{out:?}");
    assert_eq!(out.errors.len(), 1, "{out:?}");
}

/// A sync tool or another program writes to the copy while other files are still being moved.
#[test]
fn an_original_stays_if_its_copy_has_been_changed() {
    let server = |tells_changes| Server {
        ahead: 3600,
        step: 2,
        tells_changes,
    };
    for server in [None, Some(server(true)), Some(server(false))] {
        for case in ["rewritten", "another file", "date put back", "only touched"] {
            // A drive that tells nothing about changes cannot tell about this one either.
            if case == "date put back" && server.is_some_and(|s| !s.tells_changes) {
                continue;
            }
            let hour_ago = clock::now() as i64 - 36_000_000_000;
            let (out, (_t, d)) = changed_after_copying(
                server,
                |file| stamp(file, hour_ago, hour_ago),
                |file| {
                    let copy = file.parent().unwrap().with_file_name("t").join("f");
                    let date = date_of(&copy);
                    if case == "another file" {
                        fs::remove_file(&copy).unwrap();
                    }
                    let text = if case == "only touched" { "one" } else { "two" };
                    match server {
                        Some(server) => server.save(&copy, text, None),
                        None => fs::write(&copy, text).unwrap(),
                    }
                    if case == "date put back" {
                        stamp(&copy, date, 0);
                    }
                    true
                },
            )
            .expect("never at the right moment");
            let what = format!("{server:?} {case}: {out:?}");
            let is_moved = case == "only touched";
            assert_eq!(d.join("s/f").exists(), !is_moved, "{what}");
            assert_eq!(out.errors.is_empty(), is_moved, "{what}");
            assert_eq!(read(d.join("t/f")), if is_moved { "one" } else { "two" });
        }
    }
}

/// Where no file can be written to any more, the folder itself serves for that.
#[test]
fn names_in_a_folder_can_be_made_to_last() {
    let (_t, d) = temp();
    write(&d.join("f"), "x");
    if missing(RIGHTS) {
        println!("not tested: this drive may not be able to do that");
    } else {
        disk::flush_folder(&d).unwrap();
    }
    assert!(disk::flush_folder(&d.join("nothing")).is_err());
}

/// Every file created with lent rights in these folders is read for a moment, like by a virus scanner. The number: what others
/// may do with it meanwhile.
static VISITORS: Mutex<Vec<(PathBuf, u32)>> = Mutex::new(Vec::new());

pub fn created(path: &Path) {
    let path = crate::util::plain(path);
    let visitors = VISITORS.lock();
    if let Some((_, share)) = visitors.iter().find(|v| path.starts_with(&v.0)) {
        let mut options = fs::OpenOptions::new();
        let file = options.read(true).share_mode(*share).open(&path).unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(file);
        });
    }
}

/// A folder where nothing may be deleted, with such a visitor.
fn visited(d: &Path, share: u32) -> PathBuf {
    let strict = d.join("strict");
    fs::create_dir(&strict).unwrap();
    may_not_delete_in(&strict);
    VISITORS.lock().push((strict.clone(), share));
    strict
}

/// A virus scanner that looks at a new file does not make a copy fail, and does not cost a folder its protection.
#[test]
fn scanners_are_waited_for_where_nothing_may_be_deleted() {
    if missing(RIGHTS) {
        return;
    }
    // Reading and deleting, but not writing. Everybody has to share the deletion while our first handle is open.
    let (_t, d) = temp();
    let strict = visited(&d, 5);
    let kind = held::unfinished_in(&literal(&strict).unwrap());
    let is_protected = matches!(kind, held::Unfinished::WithLentRights(_));
    let from = write(&d.join("s/f"), "one");
    let out = run(copy(&[&from], &strict, false));
    assert!(out.errors.is_empty(), "{out:?}");
    assert_eq!(
        (names(&strict), read(strict.join("f"))),
        (vec!["f".into()], "one".into())
    );
    assert!(is_protected, "{kind:?}");
}

/// Only the file that was created gets the place, not one that has taken its name.
#[test]
fn a_file_put_in_the_place_of_a_new_one_is_noticed() {
    if missing(RIGHTS) {
        return;
    }
    let (_t, d) = temp();
    let strict = d.join("strict");
    fs::create_dir(&strict).unwrap();
    may_not_delete_in(&strict);
    let held::Unfinished::WithLentRights(lent) = held::unfinished_in(&literal(&strict).unwrap())
    else {
        panic!("not protected");
    };
    let path = literal(&strict.join(held::temporary_name())).unwrap();
    let id = held::id_of(&lent.create(&path).unwrap()).unwrap();
    fs::rename(&path, strict.join("away")).unwrap();
    fs::write(&path, "other").unwrap();
    assert!(held::Temporary::adopt_lent(path.clone(), &id).is_err());
    assert_eq!(read(&path), "other");
}

/// Comparing large files takes long. It must not look as if nothing happened, and can be cancelled.
#[test]
fn comparing_shows_its_progress_and_can_be_cancelled() {
    if elsewhere() {
        println!("not tested: writing such large files could take minutes on this drive");
        return;
    }
    let size: u64 = 400 << 20;
    for cancel in [false, true] {
        let (_t, d) = temp();
        let (file, into) = (d.join("s/f"), d.join("t"));
        fs::create_dir(d.join("s")).unwrap();
        fs::create_dir(&into).unwrap();
        fs::write(&file, vec![3; size as usize]).unwrap();
        // Only by comparing can it be told whether the original is still the same.
        let server = Server {
            ahead: 0,
            step: 1,
            tells_changes: false,
        };
        let _server = server.holds(&d);
        let (arrived, at_the_stop) = channel();
        let (go_on, wait) = channel();
        STOPS.lock().push((file.clone(), arrived, wait));
        let handle = start_engine(mv(&[&file], &into, false), 0, quiet(), true);
        at_the_stop.recv_timeout(PATIENCE).unwrap();
        let before = handle.progress.lock().clone();
        go_on.send(()).unwrap();
        let mut seen = Vec::new();
        let start = Instant::now();
        let out = loop {
            if let Ok(out) = handle.outcome.recv_timeout(Duration::from_millis(1)) {
                break out;
            }
            assert!(start.elapsed() < PATIENCE);
            let p = handle.progress.lock().clone();
            if (p.done, p.total) != (before.done, before.total) {
                seen.push((p.done, p.total, p.in_bytes));
                if cancel && p.done > 0 {
                    handle.control.cancel();
                }
            }
        };
        seen.dedup();
        let halfway = |p: &(u64, u64, bool)| p.0 > 0 && p.0 < p.1 && p.1 == size && p.2;
        assert!(seen.iter().any(halfway), "{seen:?}");
        assert_eq!((file.exists(), out.aborted), (cancel, cancel), "{out:?}");
        assert!(out.errors.is_empty() && into.join("f").exists(), "{out:?}");
    }
}

const KILLED_DIR: &str = "FX_KILLED_COPY_DIR";

#[test]
fn copy_to_be_killed() {
    if let Some(dir) = std::env::var_os(KILLED_DIR).map(PathBuf::from) {
        fs::write(dir.join("started"), "").unwrap();
        run(copy(&[&dir.join("s/F")], &dir.join("t"), false));
    }
}

fn may_not_delete_in(folder: &Path) {
    assert!(tool(
        "icacls",
        &[
            folder.to_str().unwrap(),
            "/deny",
            "*S-1-1-0:(OI)(CI)(DE,DC)"
        ]
    ));
}

/// Whoever may create files in a folder but not delete them could not even remove such a file.
#[test]
fn a_killed_copy_is_not_taken_for_a_file_where_nothing_may_be_deleted() {
    if missing(RIGHTS) {
        return;
    }
    let mut problems = Vec::new();
    // One large file, or many small ones of which some are always under way.
    let mut kinds = vec![(1, 400 << 20)];
    kinds.resize(9, (100, 300 << 10));
    for (count, len) in kinds {
        let (_t, d) = temp();
        let from = d.join("s/F");
        fs::create_dir_all(&from).unwrap();
        fs::create_dir(d.join("t")).unwrap();
        let data = vec![0xAB; len];
        for i in 0..count {
            fs::write(from.join(format!("f{i}")), &data).unwrap();
        }
        may_not_delete_in(&d.join("t"));
        let begun = || {
            let into = d.join("t/F");
            into.exists()
                && names(&into)
                    .iter()
                    .any(|n| fs::metadata(into.join(n)).is_ok_and(|m| m.len() > 0))
        };
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "ops::change_tests::copy_to_be_killed"])
            .env(KILLED_DIR, &d)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !begun() && start.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(20));
        child.kill().unwrap();
        child.wait().unwrap();
        let left = names(&d.join("t/F"));
        let bad: Vec<_> = left
            .iter()
            .filter(|n| {
                !n.starts_with("~copy-") && fs::read(d.join("t/F").join(n)).unwrap() != data
            })
            .collect();
        println!("{} files, incomplete: {bad:?}", left.len());
        // What is left is removed by the next copy, although nobody may delete anything here.
        fs::create_dir(d.join("s2")).unwrap();
        write(&d.join("s2/F/new"), "new");
        let out = run(copy(&[&d.join("s2/F")], &d.join("t"), false));
        let after = names(&d.join("t/F"));
        tool("icacls", &[d.join("t").to_str().unwrap(), "/reset", "/T"]);
        if !bad.is_empty() || !out.errors.is_empty() || after.iter().any(|n| n.starts_with('~')) {
            problems.push(format!(
                "{count} files: incomplete {bad:?}, then {after:?} {out:?}"
            ));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Ways to say that files may be created but not deleted.
const NO_DELETING: [(&str, &[&str]); 4] = [
    ("denied", &["/deny", "*S-1-1-0:(OI)(CI)(DE,DC)"]),
    (
        "denied, rights of the older kind",
        &["/deny", "*S-1-1-0:(OI)(CI)(DE,DC)"],
    ),
    (
        "not even its owner may do as he likes",
        &[
            "/deny",
            "*S-1-1-0:(OI)(CI)(DE,DC)",
            "/grant",
            "*S-1-3-4:(OI)(CI)(RX)",
        ],
    ),
    (
        "only creating is allowed",
        &[
            "/inheritance:r",
            "/grant",
            "*S-1-1-0:(CI)(RX,WD,AD)",
            "*S-1-1-0:(OI)(IO)(R)",
        ],
    ),
];

/// The way in which such files are copied leaves no traces: they are like any other copy, with the rights of any other file
/// created there.
#[test]
fn copies_are_as_usual_where_nothing_may_be_deleted() {
    if missing(RIGHTS | STREAMS | LINKS) {
        return;
    }
    for (kind, args) in NO_DELETING {
        for moving in [false, true] {
            let what = format!("{kind}, moving {moving}");
            let (_t, d) = temp();
            let started = std::time::SystemTime::now();
            std::thread::sleep(Duration::from_millis(20));
            let from = d.join("s");
            fs::create_dir(&from).unwrap();
            fidelity::build(&from);
            fs::remove_dir(from.join("links/cycle")).unwrap();
            fs::remove_dir(from.join("links/junction")).unwrap();
            // Only moves take that along.
            fs::remove_file(format!("{}:note", from.join("folder stream").display())).unwrap();
            fs::write(from.join("huge.bin"), vec![7; 70 << 20]).unwrap();
            let (plain, strict) = (d.join("plain"), d.join("strict"));
            fs::create_dir(&plain).unwrap();
            fs::create_dir(&strict).unwrap();
            if kind.ends_with("kind") {
                fidelity::old_style_rights(&strict);
            }
            assert!(tool(
                "icacls",
                &[&[strict.to_str().unwrap()], args].concat()
            ));
            assert!(run(copy(&[&from], &plain, false)).errors.is_empty());
            let (out, _) = answered(transfer(moving, &[&from], &strict), true, |_| {
                Resolution::Skip
            });

            let (mut plain, mut there) = (
                fidelity::describe(&plain, started),
                fidelity::describe(&strict, started),
            );
            let mut wrong = Vec::new();
            for (name, line) in &mut there {
                let path = strict.join(name);
                if path.is_file() {
                    let usual = path.with_file_name("usual");
                    if !usual.exists() {
                        fs::write(&usual, "").unwrap();
                    }
                    if sddl(&path) != sddl(&usual) {
                        wrong.push(format!("{name} {} {}", sddl(&path), sddl(&usual)));
                    }
                }
                assert!(!name.contains("~copy-"), "{what}: {name}");
                *line = without_rights(line);
            }
            plain
                .values_mut()
                .for_each(|line| *line = without_rights(line));
            if kind == "only creating is allowed" {
                // Nobody can give folders their attributes and dates there.
                there.retain(|name, _| strict.join(name).is_file());
                plain.retain(|name, _| there.contains_key(name));
            }
            tool("icacls", &[strict.to_str().unwrap(), "/reset", "/T", "/C"]);
            let differences = fidelity::differences(&there, &plain);
            assert!(differences.is_empty(), "{what}: {differences}");
            assert!(wrong.is_empty(), "{what}: {wrong:#?}");
            assert!(there.len() > 19 && out.errors.is_empty(), "{what}: {out:?}");
            assert_eq!(from.exists(), !moving, "{what}");
        }
    }
}

fn without_rights(line: &str) -> String {
    let (before, rest) = line.split_once(" acl ").unwrap();
    let after = rest.rfind(" hash ").map_or("", |i| &rest[i..]);
    format!("{before}{after}")
}
