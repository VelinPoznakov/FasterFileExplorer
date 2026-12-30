//! Looking for a new version and fetching it. Nothing here touches the program itself.
use crate::config::{Config, Inactive, Names};
use crate::http::{Error, Fetch};
use crate::manifest::{self, Decision, MAX_ENVELOPE, Manifest, Version, decide};
use crate::state::{Kept, State, highest_serial, now};
use crate::win::{self, Drive, Token};
use fx_core::cancel::CancelToken;
use sha2::Digest;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    UpToDate,
    /// Downloaded and checked; installed at the next start.
    Ready(Version),
    /// Not downloaded, because the connection is metered or automatic updates are off.
    Available {
        version: Version,
        size: u64,
    },
    /// There is one, but it did not start here.
    Refused(Version),
    /// There is one, but it has to be fetched by hand.
    ByHand(Version, Obstacle),
    /// Another window is at it.
    Busy,
    Cancelled,
    Unavailable(Inactive),
    /// For the settings; nobody is interrupted because of it.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obstacle {
    /// The program is too old to change over by itself.
    TooOld,
    /// The user may not change files where the program is.
    NotWritable,
    /// A file that is not ours has a name we need.
    InTheWay(PathBuf),
}

/// What to do about the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    /// Only look at what is already on the disk.
    Nothing,
    /// Download unless the connection is metered.
    Unmetered,
    /// The user has asked for the download.
    Everything,
}

fn staged_program(config: &Config) -> PathBuf {
    config.dir.join("staged.exe")
}

/// How often a download goes on at once after the connection broke.
const MAX_BREAKS: u32 = 10;

/// What has been downloaded so far.
fn part(config: &Config) -> PathBuf {
    config.dir.join("download.part")
}

/// What a look for a new version needs.
pub struct Look<'a> {
    pub config: &'a Config,
    pub fetch: &'a dyn Fetch,
    pub metered: &'a dyn Fn() -> bool,
    pub cancel: &'a CancelToken,
    /// Version, bytes so far, bytes in all.
    pub progress: &'a dyn Fn(Version, u64, u64),
}

impl Look<'_> {
    /// Ask for the newest version and download it.
    pub fn check_and_stage(&self, permission: Permission) -> Outcome {
        self.with_turn(|| match self.check() {
            Ok(()) => self.evaluate(permission),
            Err(outcome) => outcome,
        })
    }

    /// Continue with the newest information that is on the disk, without asking for a newer one.
    pub fn resume(&self, permission: Permission) -> Outcome {
        if permission == Permission::Nothing {
            return match self.config.check_place() {
                Err(why) => Outcome::Unavailable(why),
                Ok(()) => self.evaluate(permission),
            };
        }
        self.with_turn(|| self.evaluate(permission))
    }

    fn with_turn(&self, work: impl FnOnce() -> Outcome) -> Outcome {
        let config = self.config;
        if let Err(why) = config.check_place() {
            return Outcome::Unavailable(why);
        }
        let Some(_turn) = Token::alone(&config.name("check")) else {
            return Outcome::Busy;
        };
        // Written before asking. If the window is closed meanwhile, the next start looks again without the pause.
        let begin = State::update(config, |s| (s.tried, s.interrupted) = (now(), true));
        if let Err(e) = begin {
            return failed(e);
        }
        let outcome = work();
        if outcome != Outcome::Cancelled {
            // If this cannot be written, the next start looks earlier than necessary.
            let _ = State::update(config, |s| {
                s.interrupted = false;
                s.failed = matches!(outcome, Outcome::Failed(_));
                if !s.failed {
                    s.checked = now();
                }
            });
        }
        outcome
    }

    /// Bring the newest envelope to the disk.
    fn check(&self) -> Result<(), Outcome> {
        let config = self.config;
        let mut envelope = Vec::new();
        let mut sink = |bytes: &[u8]| {
            envelope.extend_from_slice(bytes);
            Ok(())
        };
        self.fetch
            .get(&config.url, MAX_ENVELOPE, &mut sink, self.cancel)?;
        let manifest =
            manifest::verify(&envelope, &config.keys, &config.downloads).map_err(failed)?;
        if manifest.serial < highest_serial(config) {
            return Err(failed("GitHub delivered outdated update information"));
        }
        Kept::Newest.write(config, &envelope).map_err(failed)
    }

    fn evaluate(&self, permission: Permission) -> Outcome {
        let config = self.config;
        let Some(manifest) = Kept::Newest.read(config) else {
            return Outcome::UpToDate;
        };
        let state = match State::load(config) {
            Ok(state) => state,
            Err(e) => return failed(e),
        };
        let version = manifest.version;
        let decision = decide(&manifest, config.version, manifest.serial, &state.refused);
        if decision != Decision::Offer {
            // Whatever was downloaded has been withdrawn, installed or refused.
            discard(config);
        }
        match decision {
            Decision::UpToDate | Decision::Replayed => return Outcome::UpToDate,
            Decision::Refused => return Outcome::Refused(version),
            Decision::ByHand => return Outcome::ByHand(version, Obstacle::TooOld),
            Decision::Offer => {}
        }
        if let Some(obstacle) = obstacle(config, &state) {
            return Outcome::ByHand(version, obstacle);
        }
        match reuse(config, &manifest) {
            Ok(true) => return Outcome::Ready(version),
            Ok(false) => {}
            Err(e) => return failed(e),
        }
        let allowed = match permission {
            Permission::Nothing => false,
            Permission::Unmetered => !(self.metered)(),
            Permission::Everything => true,
        };
        if !allowed {
            let size = manifest.size;
            return Outcome::Available { version, size };
        }
        match self.download(&manifest) {
            Ok(()) => Outcome::Ready(version),
            Err(outcome) => outcome,
        }
    }

    fn download(&self, manifest: &Manifest) -> Result<(), Outcome> {
        let config = self.config;
        let newest = std::fs::read(Kept::Newest.file(config)).map_err(failed)?;
        // Nobody else can open the file until it has its final name.
        let mut file = win::patiently(|| win::go_on_with(&part(config))).map_err(failed)?;
        let known = State::update(config, |s| {
            std::mem::replace(&mut s.part, manifest.sha256.clone()) == manifest.sha256
        });
        if !known.map_err(failed)? {
            file.set_len(0).map_err(failed)?;
        }
        let mut finished = self.fetch_rest(manifest, &mut file);
        if let Ok(false) = finished {
            // What was there may have been damaged, for example by a power cut.
            file.set_len(0).map_err(failed)?;
            finished = self.fetch_rest(manifest, &mut file);
        }
        let wrong = match finished {
            Ok(true) => None,
            Ok(false) => Some(failed("the downloaded file is not the published one")),
            // Continued next time.
            Err(e @ (Error::Connection(_) | Error::TooSlow | Error::Cancelled)) => {
                return Err(e.into());
            }
            Err(e) => Some(e.into()),
        };
        if let Some(outcome) = wrong {
            drop(file);
            let _ = win::remove(&part(config));
            return Err(outcome);
        }
        file.sync_all().map_err(failed)?;
        // In between, the old envelope must not lie next to the new program.
        win::remove(&Kept::Staged.file(config)).map_err(failed)?;
        win::patiently(|| win::rename(&file, &staged_program(config), true)).map_err(failed)?;
        drop(file);
        Kept::Staged.write(config, &newest).map_err(failed)
    }

    /// Add to the file what is missing. `false`: it is complete now, but not the published one.
    fn fetch_rest(&self, manifest: &Manifest, file: &mut File) -> Result<bool, Error> {
        if file.metadata().map_err(Error::Sink)?.len() > manifest.size {
            file.set_len(0).map_err(Error::Sink)?;
        }
        let (mut sha, mut done) = win::begin_digest(file).map_err(Error::Sink)?;
        let mut breaks = 0;
        while done < manifest.size {
            let have = done;
            let mut sink = |bytes: &[u8]| {
                file.write_all(bytes)?;
                sha.update(bytes);
                done += bytes.len() as u64;
                (self.progress)(manifest.version, done, manifest.size);
                Ok(())
            };
            let (url, max) = (&manifest.url, manifest.size);
            match self.fetch.get_rest(url, have, max, &mut sink, self.cancel) {
                Ok(_) => break,
                // The connection broke, but it had brought something: go on at once.
                Err(Error::Connection(_)) if done > have && breaks < MAX_BREAKS => breaks += 1,
                Err(e) => return Err(e),
            }
        }
        Ok(done == manifest.size && win::hex(&sha.finalize()) == manifest.sha256)
    }
}

fn failed(what: impl ToString) -> Outcome {
    Outcome::Failed(what.to_string())
}

impl From<Error> for Outcome {
    fn from(e: Error) -> Self {
        match e {
            Error::Cancelled => Self::Cancelled,
            e => failed(e),
        }
    }
}

/// Found out before anything is downloaded.
fn obstacle(config: &Config, state: &State) -> Option<Obstacle> {
    if win::drive_of(&config.exe) == Drive::ReadOnly || !win::may_replace(&config.exe) {
        return Some(Obstacle::NotWritable);
    }
    foreign_file(config, state).map(Obstacle::InTheWay)
}

/// A file with one of the two names we need that no update has put there. It is never touched.
pub(crate) fn foreign_file(config: &Config, state: &State) -> Option<PathBuf> {
    if state
        .install(&config.exe)
        .is_some_and(|i| i.leftovers || i.change.is_some())
    {
        return None;
    }
    let names = Names::of(&config.exe);
    [names.previous, names.new]
        .into_iter()
        .find(|p| std::fs::symlink_metadata(p).is_ok())
}

/// The program that is already there may belong to the newest envelope, too.
fn reuse(config: &Config, manifest: &Manifest) -> io::Result<bool> {
    let Ok(mut file) = win::hold(&staged_program(config), false) else {
        return Ok(false);
    };
    if !fits(&mut file, manifest)? {
        return Ok(false);
    }
    if Kept::Staged.read(config).as_ref() != Some(manifest) {
        let newest = std::fs::read(Kept::Newest.file(config))?;
        Kept::Staged.write(config, &newest)?;
    }
    Ok(true)
}

fn fits(file: &mut File, manifest: &Manifest) -> io::Result<bool> {
    if file.metadata()?.len() != manifest.size {
        return Ok(false);
    }
    let (sha256, size) = win::digest(file)?;
    Ok(size == manifest.size && sha256 == manifest.sha256)
}

/// Forget the downloaded version if it is this one. A repaired one that has been fetched meanwhile stays.
pub fn discard_version(config: &Config, version: Version) {
    if Kept::Staged
        .read(config)
        .is_none_or(|m| m.version == version)
    {
        discard(config);
    }
}

/// Forget a downloaded version.
pub fn discard(config: &Config) {
    // Without its envelope the program is of no use to anybody, so this order is safe.
    let _ = win::remove(&Kept::Staged.file(config));
    let _ = win::remove(&staged_program(config));
    let _ = win::remove(&part(config));
}

/// A downloaded program that nobody can change as long as this exists.
pub struct Staged {
    pub manifest: Manifest,
    pub file: File,
}

/// The downloaded version, if it is genuine, complete and still wanted.
pub fn open_staged(config: &Config, state: &State) -> Option<Staged> {
    let manifest = Kept::Staged.read(config)?;
    let highest = highest_serial(config);
    if decide(&manifest, config.version, highest, &state.refused) != Decision::Offer {
        return None;
    }
    let mut file = win::patiently(|| win::hold(&staged_program(config), false)).ok()?;
    fits(&mut file, &manifest)
        .ok()?
        .then_some(Staged { manifest, file })
}

pub fn is_staged(config: &Config) -> bool {
    Kept::Staged.file(config).exists()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::server::Server;
    use crate::testing::{Signer, manifest};

    /// A program in a folder, its state and a server that publishes.
    pub(crate) struct World {
        pub(crate) config: Config,
        pub(crate) server: Server,
        signer: Signer,
        dir: tempfile::TempDir,
    }

    impl World {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let server = Server::start(Vec::new());
            let signer = Signer::new("a", 1);
            let exe = dir.path().join("X.exe");
            std::fs::write(&exe, "old").unwrap();
            let config = Config {
                url: server.url("/update.json"),
                downloads: server.url("/get/"),
                keys: vec![signer.public()],
                dir: dir.path().join("update"),
                exe,
                version: Version(0, 2, 0),
                settings: None,
                scope: format!("FFE-Test-{}", win::nonce().unwrap()),
                inactive: None,
                ..Config::of_this_program()
            };
            Self {
                config,
                server,
                signer,
                dir,
            }
        }
        fn describe(&self, serial: u64, version: &str, program: &[u8]) -> Manifest {
            let mut m = manifest(serial, version, program);
            m.url = self.server.url(&format!("/get/v{version}/X.exe"));
            m
        }
        fn publish_text(&self, manifest: &Manifest) {
            let envelope = self.signer.seal(manifest);
            self.server
                .add("/update.json", 200, String::new(), envelope);
        }
        pub(crate) fn publish(&self, serial: u64, version: &str, program: &[u8]) {
            let path = format!("/get/v{version}/X.exe");
            self.server.add(&path, 200, String::new(), program.to_vec());
            self.publish_text(&self.describe(serial, version, program));
        }
        pub(crate) fn publish_signed(&self, serial: u64, signed: u64) {
            let mut m = self.describe(serial, "0.2.0", b"old");
            m.signed = signed;
            self.publish_text(&m);
        }
        fn look_with(&self, metered: bool, permission: Permission) -> Outcome {
            Look {
                config: &self.config,
                fetch: &self.server.client(),
                metered: &|| metered,
                cancel: &CancelToken::new(),
                progress: &|_, _, _| (),
            }
            .check_and_stage(permission)
        }
        fn look(&self) -> Outcome {
            self.look_with(false, Permission::Unmetered)
        }
        pub(crate) fn asked_for(&self) -> Vec<String> {
            let requests = self.server.requests();
            let path = |r: &String| r.split(' ').nth(1).unwrap().to_owned();
            requests.iter().map(path).collect()
        }
        fn staged(&self) -> Option<Vec<u8>> {
            let state = State::load(&self.config).unwrap();
            let staged = open_staged(&self.config, &state)?;
            Some(std::fs::read(self.config.dir.join("staged.exe")).unwrap())
                .filter(|b| b.len() as u64 == staged.manifest.size)
        }
    }

    const V3: Version = Version(0, 3, 0);

    #[test]
    fn downloads_once() {
        let w = World::new();
        assert!(matches!(w.look(), Outcome::Failed(_)));
        let state = State::load(&w.config).unwrap();
        assert!(state.failed && state.tried > 0 && state.checked == 0);
        w.publish(1, "0.2.0", b"old");
        assert_eq!(w.look(), Outcome::UpToDate);
        assert!(!State::load(&w.config).unwrap().failed);
        w.publish(2, "0.3.0", b"new program");
        assert_eq!(w.look(), Outcome::Ready(V3));
        assert_eq!(w.staged().unwrap(), b"new program");
        let before = w.asked_for().len();
        assert_eq!(w.look(), Outcome::Ready(V3));
        assert_eq!(w.asked_for()[before..], ["/update.json"]);
        // Only the text has changed: nothing to download, but the newer text counts from now on.
        let mut m = w.describe(3, "0.3.0", b"new program");
        m.notes = vec!["Changed".into()];
        w.publish_text(&m);
        assert_eq!(w.look(), Outcome::Ready(V3));
        assert_eq!(w.asked_for()[before..], ["/update.json"; 2]);
        assert_eq!(Kept::Staged.read(&w.config).unwrap().serial, 3);
        assert!(w.staged().is_some());
        // The program itself has not been touched.
        assert_eq!(std::fs::read(&w.config.exe).unwrap(), b"old");
        let names: Vec<_> = std::fs::read_dir(w.dir.path()).unwrap().collect();
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn withdrawn_replayed_and_refused() {
        let w = World::new();
        w.publish(5, "0.3.0", b"new");
        assert_eq!(w.look(), Outcome::Ready(V3));
        w.publish(6, "0.2.0", b"old");
        assert_eq!(w.look(), Outcome::UpToDate);
        assert_eq!(w.staged(), None);
        assert!(!w.config.dir.join("staged.exe").exists());
        // Somebody plays back the older text, correctly signed.
        w.publish(5, "0.3.0", b"new");
        assert!(matches!(w.look(), Outcome::Failed(_)));
        assert_eq!(w.staged(), None);
        w.publish(7, "0.3.0", b"new");
        State::update(&w.config, |s| s.refuse(V3)).unwrap();
        assert_eq!(w.look(), Outcome::Refused(V3));
        assert_eq!(w.staged(), None);
    }

    #[test]
    fn metered_connection() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        let waits = Outcome::Available {
            version: V3,
            size: 3,
        };
        assert_eq!(w.look_with(true, Permission::Unmetered), waits);
        assert_eq!(w.look_with(false, Permission::Nothing), waits);
        assert_eq!(w.asked_for(), ["/update.json"; 2]);
        assert_eq!(
            w.look_with(true, Permission::Everything),
            Outcome::Ready(V3)
        );
    }

    #[test]
    fn wrong_or_broken_download() {
        let w = World::new();
        let get = "/get/v0.3.0/X.exe";
        w.publish(1, "0.3.0", b"new program");
        for (status, head, body) in [
            (200, "", &b"NEW program"[..]),
            (200, "", b"new program and more"),
            (200, "no length", b"new program and more"),
            (200, "", b"new"),
            (200, "Content-Length: 11\r\n", b"new"),
            (404, "", b""),
            (302, "Location: https://evil.example/X.exe\r\n", b""),
        ] {
            w.server.add(get, status, head.into(), body.to_vec());
            assert!(matches!(w.look(), Outcome::Failed(_)), "{status} {head}");
            assert_eq!(w.staged(), None);
            assert!(!w.config.dir.join("staged.exe").exists());
            // A part is kept if only the connection broke.
            let broke = head.contains("Content-Length");
            assert_eq!(w.config.dir.join("download.part").exists(), broke);
            assert!(State::load(&w.config).unwrap().failed);
        }
        // What was interrupted earlier does not matter.
        std::fs::write(w.config.dir.join("download.part"), vec![7; 100]).unwrap();
        std::fs::write(w.config.dir.join("staged.exe"), vec![7; 100]).unwrap();
        w.server
            .add(get, 200, String::new(), b"new program".to_vec());
        assert_eq!(w.look(), Outcome::Ready(V3));
        assert_eq!(w.staged().unwrap(), b"new program");
    }

    #[test]
    fn goes_on_where_it_stopped() {
        let get = "/get/v0.3.0/X.exe";
        let program = b"new program";
        let ranges = |w: &World, from: usize| -> Vec<String> {
            let line = |r: &String| {
                let mut lines = r.lines().filter_map(|l| l.strip_prefix("Range: "));
                lines.next().unwrap_or("all").to_owned()
            };
            let requests = w.server.requests();
            let gets = requests.iter().filter(|r| r.contains("/get/"));
            gets.map(line).skip(from).collect()
        };
        let part = |w: &World| std::fs::read(w.config.dir.join("download.part")).ok();
        let add = |w: &World, head: &str| w.server.add(get, 200, head.into(), program.to_vec());

        // The connection breaks after every 4 bytes.
        let w = World::new();
        w.publish(1, "0.3.0", program);
        add(&w, "ranges, cut after 4");
        assert_eq!(w.look(), Outcome::Ready(V3));
        assert_eq!(w.staged().unwrap(), program);
        assert_eq!(ranges(&w, 0), ["all", "bytes=4-", "bytes=8-"]);
        assert_eq!(part(&w), None);

        // It breaks for good, and the next start goes on.
        let w = World::new();
        w.publish(1, "0.3.0", program);
        add(&w, "cut after 4");
        assert!(matches!(w.look(), Outcome::Failed(_)));
        assert_eq!(part(&w).unwrap(), b"new ");
        add(&w, "ranges");
        assert_eq!(w.look(), Outcome::Ready(V3));
        assert_eq!(w.staged().unwrap(), program);
        assert_eq!(ranges(&w, 0), ["all", "bytes=4-", "bytes=4-"]);

        // A server that always sends everything, a damaged part, one that is too long, and one that is complete.
        for (head, kept, asked) in [
            ("", &b"new "[..], &["bytes=4-"][..]),
            ("ranges", b"bad ", &["bytes=4-", "all"]),
            ("", b"bad ", &["bytes=4-", "all"]),
            ("ranges", b"new program and more", &["all"]),
            ("ranges", program, &[]),
        ] {
            let w = World::new();
            w.publish(1, "0.3.0", program);
            add(&w, "cut after 4");
            assert!(matches!(w.look(), Outcome::Failed(_)));
            let before = ranges(&w, 0).len();
            std::fs::write(w.config.dir.join("download.part"), kept).unwrap();
            add(&w, head);
            assert_eq!(w.look(), Outcome::Ready(V3), "{head} {kept:?}");
            assert_eq!(w.staged().unwrap(), program);
            assert_eq!(ranges(&w, before), asked, "{head} {kept:?}");
        }
    }

    #[test]
    fn a_part_of_another_version_is_not_used() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new program");
        w.server.add(
            "/get/v0.3.0/X.exe",
            200,
            "cut after 4".into(),
            b"new program".to_vec(),
        );
        assert!(matches!(w.look(), Outcome::Failed(_)));
        w.publish(2, "0.3.1", b"new and better");
        assert_eq!(w.look(), Outcome::Ready(Version(0, 3, 1)));
        assert_eq!(w.staged().unwrap(), b"new and better");
        assert!(!w.server.requests().last().unwrap().contains("Range"));

        // Withdrawn: nothing stays behind.
        let w = World::new();
        w.publish(1, "0.3.0", b"new program");
        w.server.add(
            "/get/v0.3.0/X.exe",
            200,
            "cut after 4".into(),
            b"new program".to_vec(),
        );
        assert!(matches!(w.look(), Outcome::Failed(_)));
        assert!(w.config.dir.join("download.part").exists());
        w.publish(2, "0.2.0", b"old");
        assert_eq!(w.look(), Outcome::UpToDate);
        assert!(!w.config.dir.join("download.part").exists());
    }

    #[test]
    fn unsigned_text() {
        let w = World::new();
        let forged = Signer::new("a", 2).seal(&w.describe(1, "0.3.0", b"new"));
        for text in [forged, b"<html>".to_vec(), vec![b' '; 70_000]] {
            w.server.add("/update.json", 200, String::new(), text);
            assert!(matches!(w.look(), Outcome::Failed(_)));
            assert!(!w.config.dir.join("envelope.json").exists());
        }
        assert_eq!(w.asked_for(), ["/update.json"; 3]);
    }

    #[test]
    fn by_hand() {
        let mut w = World::new();
        let mut m = w.describe(1, "0.3.0", b"new");
        m.min_version = Version(0, 2, 1);
        w.publish_text(&m);
        assert_eq!(w.look(), Outcome::ByHand(V3, Obstacle::TooOld));
        w.publish(2, "0.3.0", b"new");
        let mine = w.dir.path().join("X.new.exe");
        std::fs::write(&mine, "mine").unwrap();
        let in_the_way = Outcome::ByHand(V3, Obstacle::InTheWay(mine.clone()));
        assert_eq!(w.look(), in_the_way);
        assert_eq!(std::fs::read(&mine).unwrap(), b"mine");
        std::fs::remove_file(&mine).unwrap();
        // Without a program there is nothing to rename.
        w.config.exe = w.dir.path().join("gone.exe");
        assert_eq!(w.look(), Outcome::Unavailable(Inactive::Place));
        assert_eq!(w.asked_for(), ["/update.json"; 2]);
    }

    #[test]
    fn folder_without_write_access() {
        let mut w = World::new();
        w.publish(1, "0.3.0", b"new");
        let folder = w.dir.path().join("Program Files");
        std::fs::create_dir(&folder).unwrap();
        w.config.exe = folder.join("X.exe");
        std::fs::write(&w.config.exe, "old").unwrap();
        let icacls = |args: &[&str]| {
            std::process::Command::new("icacls")
                .arg(&folder)
                .args(args)
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        // "Everyone" may not create files there.
        assert!(icacls(&["/deny", "*S-1-1-0:(WD,AD)"]));
        assert_eq!(w.look(), Outcome::ByHand(V3, Obstacle::NotWritable));
        assert!(icacls(&["/remove:d", "*S-1-1-0"]));
        assert_eq!(w.look(), Outcome::Ready(V3));
    }

    #[test]
    fn one_window_does_the_work() {
        let w = World::new();
        w.publish(1, "0.3.0", b"new");
        let other = Token::alone(&w.config.name("check"));
        assert!(other.is_some());
        assert_eq!(w.look(), Outcome::Busy);
        assert!(w.asked_for().is_empty());
        drop(other);
        assert_eq!(w.look(), Outcome::Ready(V3));
    }

    #[test]
    fn inactive_means_no_request() {
        let mut w = World::new();
        w.publish(1, "0.3.0", b"new");
        for why in [
            Inactive::NotSetUp,
            Inactive::Elevated,
            Inactive::Development,
        ] {
            w.config.inactive = Some(why);
            assert_eq!(w.look(), Outcome::Unavailable(why));
        }
        w.config.inactive = None;
        w.config.exe = r"\\server.invalid\share\X.exe".into();
        assert!(matches!(w.look(), Outcome::Unavailable(_)));
        assert!(w.asked_for().is_empty() && !w.config.dir.exists());
    }
}
