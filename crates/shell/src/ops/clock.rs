//! What the times of a file tell about later changes. They count in steps, which are long on some drives, and on a server
//! they follow the server's clock instead of ours. A file changed twice within one step looks the same after both.
use super::disk::{self, handle};
use super::held;
use fx_core::format::now_filetime;
use parking_lot::Mutex;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_BASIC_INFO, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
    SetFileInformationByHandle,
};

/// All in units of 100 ns. FAT and exFAT keep times in steps of two seconds.
const COARSE: u64 = 20_000_000;
/// Many servers and older file systems keep whole seconds,
const SECOND: u64 = 10_000_000;
/// and some tenths of them.
const TENTH: u64 = 1_000_000;
/// The clock of Windows itself advances every 15.6 ms or more often, however fine the times look. That of Linux every
/// 10 ms or more often.
const TICK: u64 = 200_000;

/// The longest step that a drive giving such a time may have.
fn step(time: u64) -> u64 {
    if time.is_multiple_of(SECOND) {
        COARSE
    } else if time.is_multiple_of(TENTH) {
        TENTH
    } else {
        TICK
    }
}

/// How long it takes until any further change must show in a time that says `time`, if that is not so already.
/// `earliest`, `latest`: between them it is now, by the clock the time comes from.
fn unsettled(time: u64, earliest: u64, latest: u64) -> Option<Duration> {
    let step = step(time);
    // Drivers may round up, so the time can be a little ahead.
    let recent = time <= latest.saturating_add(COARSE) && earliest <= time.saturating_add(step);
    (time != 0 && recent).then(|| Duration::from_nanos((time + step - earliest) * 100 + 5_000_000))
}

pub fn now() -> u64 {
    now_filetime()
}

/// What is known about the times on a drive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    /// How far its clock is ahead of ours: at least so much,
    least: i64,
    /// and at most so much. They differ by as long as it took to answer.
    most: i64,
    /// It keeps the time of the last change separately from the date, which any program may set as it likes.
    tells_changes: bool,
}

impl Clock {
    /// Ours.
    pub(super) const OWN: Self = Self {
        least: 0,
        most: 0,
        tells_changes: true,
    };

    /// Of the drive with the item `path`. `volume`: from its identity.
    pub fn of(path: &Path, volume: u64) -> Self {
        /// For so long: somebody could set the clock.
        const KEEP: Duration = Duration::from_secs(60);
        type Known = Vec<(u64, Option<OsString>, Instant, Clock)>;
        static KNOWN: Mutex<Known> = Mutex::new(Vec::new());
        let Some(folder) = path.parent() else {
            return Self::OWN;
        };
        #[cfg(test)]
        if let Some((_, clock)) = simulated(folder) {
            return clock;
        }
        // Copies of a drive have the same number.
        let drive = held::drive(path).map(|d| d.as_os_str());
        KNOWN.lock().retain(|known| known.2.elapsed() < KEEP);
        let known = KNOWN
            .lock()
            .iter()
            .find(|known| known.0 == volume && known.1.as_deref() == drive)
            .map(|known| known.3);
        // Not while holding the lock: a server may take its time, and others need not wait for that.
        known.unwrap_or_else(|| {
            let clock = if disk::uses_our_clock(folder) {
                Self::OWN
            } else {
                Self::ask(folder)
            };
            let drive = drive.map(OsString::from);
            KNOWN.lock().push((volume, drive, Instant::now(), clock));
            clock
        })
    }

    /// Whoever cannot be asked cannot be relied on.
    pub(super) fn ask(folder: &Path) -> Self {
        /// Drives with long steps are not known any better than that.
        const PRECISE: i64 = (COARSE + SECOND) as i64;
        let vague = |clock: &Self| clock.most - clock.least;
        let first = Self::probe(folder);
        // It may only have been busy, or a disk had to start first.
        let again = first.filter(|c| vague(c) > PRECISE);
        let second = again.and_then(|_| Self::probe(folder));
        let best = first.into_iter().chain(second).min_by_key(vague);
        best.unwrap_or(Self {
            tells_changes: false,
            ..Self::OWN
        })
    }

    /// The only way that works with every kind of server: create a file, see what time it gets, and give it another date.
    fn probe(folder: &Path) -> Option<Self> {
        const DAY: u64 = 86_400 * SECOND;
        let path = folder.join(held::temporary_name());
        let before = now();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0)
            .open(&path)
            .ok()?;
        let look = || {
            #[cfg(test)]
            {
                simulate(&file, folder);
                if folder.ends_with("slow") {
                    std::thread::sleep(Duration::from_secs(3));
                }
            }
            let created = held::facts_of(&file).ok()?.modified;
            // The file got that time at some moment between the two, and it may be rounded down.
            let least = created as i64 - now() as i64;
            let most = (created + step(created)) as i64 - before as i64;
            let mut tells_changes = false;
            // Exactly the time of creation may also be all that this drive ever says, so a later one has to be seen.
            for wait in [0, step(created)] {
                std::thread::sleep(Duration::from_nanos(wait * 100));
                set_date(&file, created.checked_sub(DAY)?)?;
                #[cfg(test)]
                simulate(&file, folder);
                let changed = held::facts_of(&file).ok()?.changed;
                tells_changes = changed > created;
                if changed != created {
                    break;
                }
            }
            Some(Self {
                least,
                most,
                tells_changes,
            })
        };
        let clock = look();
        let _ = disk::dispose(&path, &file);
        clock
    }

    /// Whether every change after the moment `now` (by our clock) shows in the time of the last change, if that has been
    /// `changed` until then. If so, a file whose time is still the same has not been changed.
    pub fn would_show(&self, changed: u64, now: u64) -> bool {
        changed != 0 && self.tells_changes && self.wait(changed, now).is_none()
    }

    /// How long to wait before any further change must show in `time`; it was read after the moment `now`.
    pub fn wait(&self, time: u64, now: u64) -> Option<Duration> {
        let by_it = |ahead| now.saturating_add_signed(ahead);
        unsettled(time, by_it(self.least), by_it(self.most))
    }
}

fn set_date(file: &std::fs::File, modified: u64) -> Option<()> {
    // Zero leaves the others as they are.
    let info = FILE_BASIC_INFO {
        LastWriteTime: modified as i64,
        ..Default::default()
    };
    // SAFETY: structure and size match the class.
    unsafe {
        let size = size_of_val(&info) as u32;
        let info = (&raw const info).cast();
        SetFileInformationByHandle(handle(file), FileBasicInfo, info, size)
    }
    .ok()
}

/// Plays a server with a clock of its own: everything in this folder is on it, and so are the folders below.
#[cfg(test)]
pub static SERVER: Mutex<Vec<(std::path::PathBuf, super::change_tests::Server, Clock)>> =
    Mutex::new(Vec::new());

#[cfg(test)]
fn simulated(folder: &Path) -> Option<(super::change_tests::Server, Clock)> {
    let folder = crate::util::plain(folder);
    let servers = SERVER.lock();
    let found = servers.iter().find(|(dir, ..)| folder.starts_with(dir));
    found.map(|(_, server, clock)| (*server, *clock))
}

/// Gives a file that has just been created or changed the times it would have there.
#[cfg(test)]
fn simulate(file: &std::fs::File, folder: &Path) {
    if let (Some((server, _)), Ok(facts)) = (simulated(folder), held::facts_of(file)) {
        server.stamp_open(file, facts.modified);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_waited_for_as_long_as_they_may_repeat() {
        const NOW: u64 = 134_000_000_000_000_000;
        let ms = |d: Option<Duration>| d.map(|d| d.as_millis() as u64);
        let unsettled = |time, now| super::unsettled(time, now, now);
        // Whole seconds: up to two of them, also if rounded up. Others: a tick of the clock.
        assert_eq!(ms(unsettled(NOW, NOW)), Some(2005));
        assert_eq!(ms(unsettled(NOW, NOW + SECOND)), Some(1005));
        assert_eq!(ms(unsettled(NOW + SECOND, NOW)), Some(3005));
        assert_eq!(unsettled(NOW, NOW + COARSE + 1), None);
        assert_eq!(ms(unsettled(NOW + 3 * TENTH, NOW + 3 * TENTH)), Some(105));
        assert_eq!(ms(unsettled(NOW + 7, NOW + 7)), Some(25));
        assert_eq!(unsettled(NOW + 7, NOW + 8 + TICK), None);
        // Not known exactly: what is on the safe side counts.
        let vague = |from, to| ms(super::unsettled(NOW, from, to));
        assert_eq!(vague(NOW - 8 * SECOND, NOW + 8 * SECOND), Some(10_005));
        assert_eq!(vague(NOW + SECOND, NOW + 9 * SECOND), Some(1005));
        assert_eq!(vague(NOW - 9 * SECOND, NOW - SECOND), Some(11_005));
        assert_eq!(vague(NOW + 3 * SECOND, NOW + 9 * SECOND), None);
        // No time at all, or one that no clock has given.
        assert_eq!((unsettled(0, 0), unsettled(NOW, SECOND)), (None, None));
        assert_eq!(unsettled(NOW, NOW / 2), None);

        let clock = |ahead, tells_changes| Clock {
            least: ahead,
            most: ahead,
            tells_changes,
        };
        let hour = 3600 * SECOND;
        // Changed just now by a clock that is an hour ahead, which looks like the future to us.
        assert!(!clock(hour as i64, true).would_show(NOW + hour, NOW));
        assert!(clock(hour as i64, true).would_show(NOW + hour, NOW + COARSE + 1));
        assert!(!clock(-(hour as i64), true).would_show(NOW - hour + 9, NOW));
        assert!(clock(0, true).would_show(NOW - hour, NOW));
        assert!(!clock(0, false).would_show(NOW - hour, NOW) && !clock(0, true).would_show(0, NOW));
    }

    /// The answer about a file may come long after it got its time.
    #[test]
    fn a_server_that_answers_late_is_not_taken_for_one_with_another_clock() {
        let (_t, d) = crate::ops::tests::temp();
        let slow = d.join("slow");
        std::fs::create_dir(&slow).unwrap();
        let clock = Clock::ask(&slow);
        if !clock.tells_changes {
            println!("this drive does not keep the time of the last change: not tested");
            return;
        }
        // Whole seconds are the worst: changed in this very one, looked at soon after.
        let changed = (now() / SECOND + 100) * SECOND;
        let soon = changed + 3 * TENTH;
        assert!(!clock.would_show(changed, soon), "{clock:?}");
        assert!(clock.wait(changed, soon) >= Clock::OWN.wait(changed, soon));
        // But it does not go on for ever.
        assert!(clock.would_show(changed, changed + 10 * SECOND));
    }

    /// Two changes in quick succession do have the same time, on every drive.
    #[test]
    fn our_own_clock_is_not_asked_for() {
        let (_t, d) = crate::ops::tests::temp();
        let file = crate::ops::tests::write(&d.join("f"), "x");
        let path = crate::util::literal(&file).unwrap();
        let facts = held::facts(&path, false).unwrap();
        if facts.changed == 0 {
            println!("this drive does not keep the time of the last change: not tested");
            return;
        }
        assert_eq!(Clock::of(&path, facts.id.volume), Clock::OWN);
        // Asking gives the same, and leaves nothing behind.
        let asked = Clock::ask(path.parent().unwrap());
        assert!(
            asked.tells_changes && asked.least <= 0 && asked.most >= 0,
            "{asked:?}"
        );
        assert!(asked.least > -(10 * SECOND as i64) && asked.most < 10 * SECOND as i64);
        assert_eq!(crate::ops::tests::names(&d), ["f"]);
        assert!(!Clock::ask(&d.join("nothing")).tells_changes);
    }
}
