//! Changes that are hard to notice while files are copied or moved, and copies that end in the middle.
use super::fidelity::tool;
use super::safety_tests::{WAYS, has_stopped, transfer, wait_for_an_odd_second};
use super::tests::{
    HARD_LINKS, PATIENCE, RIGHTS, STREAMS, elsewhere, missing, mv, quiet, read, temp, write,
};
use super::transfer_tests::answered;
use super::*;
use fx_core::ops::Resolution;
use std::cell::Cell;
use std::fs;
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
        fs::write(path, text).unwrap();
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

/// Moves `s/f` to another drive (from this server), and calls `change` when it has been copied but not yet deleted.
fn changed_after_copying(
    server: Option<Server>,
    prepare: impl Fn(&Path),
    change: impl Fn(&Path) -> bool,
) -> (OpOutcome, TempTree) {
    for _ in 0..20 {
        let (guard, d) = temp();
        let file = write(&d.join("s/f"), "one");
        // Keeps the engine busy for a while.
        fs::write(
            d.join("s/big"),
            vec![1; if elsewhere() { 8 << 20 } else { 60 << 20 }],
        )
        .unwrap();
        fs::create_dir(d.join("t")).unwrap();
        let _server = server.map(|s| s.holds(&d));
        prepare(&file);
        let handle = start_engine(
            mv(&[&file, &d.join("s/big")], &d.join("t"), false),
            0,
            quiet(),
            true,
        );
        let start = Instant::now();
        while fs::read(d.join("t/f")).ok().as_deref() != Some(b"one") && handle.outcome.is_empty() {
            assert!(start.elapsed() < PATIENCE);
            std::thread::yield_now();
        }
        handle.control.set_paused(true);
        let hit = has_stopped(&handle) && file.exists() && change(&file);
        handle.control.set_paused(false);
        let out = handle.outcome.recv_timeout(PATIENCE).unwrap();
        if hit {
            return (out, (guard, d));
        }
    }
    panic!("never at the right moment");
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
        );
        assert!(d.join("s/f").exists(), "stream {stream}: lost {out:?}");
        assert_eq!(read(part(&d.join("s/f"))), "TWO", "{out:?}");
        assert_eq!(out.errors.len(), 1, "{out:?}");
        assert!(!d.join("s/big").exists(), "{out:?}");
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
        );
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
    for tells_changes in [true, false] {
        for (ahead, step) in CLOCKS {
            let server = Server {
                ahead,
                step,
                tells_changes,
            };
            let what = format!("{server:?}");
            let saved = Cell::new(0);
            let (out, (_t, d)) = changed_after_copying(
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
            assert!(
                d.join("s/f").exists() && read(d.join("s/f")) == "TWO",
                "{what}: lost {out:?}"
            );
            assert_eq!(out.errors.len(), 1, "{what}: {out:?}");
        }
    }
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
    );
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
    );
    assert!(out.errors.is_empty() && compared(&d.join("s/f")), "{out:?}");
}

/// Same for a file that is to be replaced, between the question about it and the answer.
#[test]
fn a_second_change_of_a_target_on_a_server_is_noticed() {
    for (ahead, step) in CLOCKS {
        for (moving, far) in WAYS {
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
        }
    }
}
