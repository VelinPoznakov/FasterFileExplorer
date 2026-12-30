//! Replaces and brings back real programs in temporary folders. The programs are copies of this test itself: a few bytes at
//! their end tell which version they pretend to be and how they behave. No window, no network, nothing outside the folder.
use fx_update::{Config, Notice, Start, Version, config::Step, manifest};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

#[path = "../../src/testing.rs"]
mod testing;
use testing::{DOWNLOADS, Signer};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::GetShortPathNameW;
use windows::Win32::System::Threading::CreateEventW;
use windows::core::HSTRING;

const MARK: &str = "FFE-FAKE:";
const DIR: &str = "FFE_FAKE_DIR";
const SCOPE: &str = "FFE_FAKE_SCOPE";
const LINKS: &str = "FFE_FAKE_LINKS";
/// "Step@version": where that version is killed.
const STOP: &str = "FFE_FAKE_STOP";
/// Seconds.
const TRIAL: &str = "FFE_FAKE_TRIAL";
const PROBATION: &str = "FFE_FAKE_PROBATION";
const PAUSE: &str = "FFE_FAKE_PAUSE";
const KILLED: i32 = 77;
/// For everything that must happen some time. Only reached when a test fails, so it can be very generous.
const PATIENCE: Duration = Duration::from_secs(180);

pub fn main() {
    let exe = Config::running_program();
    if let Some((version, behaviour)) = disguise(&exe) {
        pretend(exe, version, &behaviour);
        return;
    }
    let filter = std::env::args().nth(1).filter(|a| !a.starts_with('-'));
    let mut failed = 0;
    let tests: Vec<_> = TESTS
        .iter()
        .filter(|(name, _)| filter.as_ref().is_none_or(|f| name.contains(f.as_str())))
        .collect();
    let next = AtomicU32::new(0);
    std::thread::scope(|s| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    let mut failed = 0;
                    while let Some((name, test)) =
                        tests.get(next.fetch_add(1, Ordering::Relaxed) as usize)
                    {
                        let start = Instant::now();
                        let ok = std::panic::catch_unwind(test).is_ok();
                        let word = if ok { "ok" } else { "FAILED" };
                        // The same form as the usual test harness, which .github/test.ps1 looks for.
                        println!("test {name} ... {word}");
                        if start.elapsed() > Duration::from_secs(10) {
                            println!("     {name} took {:?}", start.elapsed());
                        }
                        failed += u32::from(!ok);
                    }
                    failed
                })
            })
            .collect();
        failed = workers.into_iter().map(|w| w.join().unwrap()).sum();
    });
    println!("\ntest result: {} tests, {failed} failed", tests.len());
    std::process::exit(i32::from(failed > 0));
}

// ---- The fake program ----

fn program(version: &str, behaviour: &str) -> Vec<u8> {
    let mut bytes = fs::read(std::env::current_exe().unwrap()).unwrap();
    let tail = format!("{MARK}{version}:{behaviour}");
    bytes.extend_from_slice(tail.as_bytes());
    bytes.push(tail.len() as u8);
    bytes
}

fn disguise(exe: &Path) -> Option<(Version, String)> {
    let bytes = fs::read(exe).ok()?;
    let (len, rest) = bytes.split_last()?;
    let tail = std::str::from_utf8(rest.get(rest.len().checked_sub(*len as usize)?..)?).ok()?;
    let (version, behaviour) = tail.strip_prefix(MARK)?.split_once(':')?;
    Some((version.parse().ok()?, behaviour.to_owned()))
}

fn world_dir() -> PathBuf {
    std::env::var_os(DIR).unwrap().into()
}

fn log(line: &str) {
    let mut file = OpenOptions::new()
        .append(true)
        .create(true)
        .open(world_dir().join("log.txt"))
        .unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
}

fn reached(step: Step) {
    if step == Step::Copied && world_dir().join("lock while replacing").exists() {
        // May still be read and started, but not renamed or replaced.
        let exe = std::env::current_exe().unwrap();
        let lock = OpenOptions::new().read(true).share_mode(1).open(exe);
        std::mem::forget(lock.unwrap());
    }
    if std::env::var(STOP).is_ok_and(|s| s == format!("{step:?}@{}", SELF.get().unwrap())) {
        log(&format!("killed {step:?}"));
        std::process::exit(KILLED);
    }
}

static SELF: std::sync::OnceLock<Version> = std::sync::OnceLock::new();

fn number(name: &str) -> u64 {
    std::env::var(name).unwrap().parse().unwrap()
}

fn config(dir: &Path, exe: PathBuf, version: Version) -> Config {
    Config {
        url: String::new(),
        downloads: DOWNLOADS.into(),
        keys: vec![Signer::new("a", 1).public()],
        dir: dir.join("update"),
        exe,
        version,
        settings: Some(dir.join("settings.json")),
        scope: std::env::var(SCOPE).unwrap_or_default(),
        inactive: None,
        trial: Duration::from_secs(number(TRIAL)),
        probation: Duration::from_secs(number(PROBATION)),
        pause: Duration::from_secs(number(PAUSE)),
        first_check: Duration::ZERO,
        first_check_overdue: Duration::ZERO,
        first_check_after_crash: Duration::ZERO,
        links: std::env::var(LINKS).is_ok_and(|l| l == "1"),
        reached,
    }
}

fn pretend(exe: PathBuf, version: Version, behaviour: &str) {
    let dir = world_dir();
    SELF.set(version).unwrap();
    if behaviour == "crash early" {
        std::process::exit(3);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let notice = match fx_update::switch::at_start(&config(&dir, exe, version), &args) {
        Start::Exit => return log(&format!("{version} handed over")),
        Start::Continue(notice) => notice,
    };
    match behaviour {
        "crash" => std::process::exit(4),
        "quit" => std::process::exit(0),
        "hang" => std::thread::sleep(Duration::from_secs(600)),
        // Ends when the test wants it, but only the one that the old version is waiting for.
        "hang, then crash" => {
            log(&format!("{version} hangs"));
            while !(dir.join("crash now").exists()
                && args
                    .iter()
                    .any(|a| a.to_string_lossy().starts_with("--update-trial=")))
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::process::exit(4);
        }
        _ => {}
    }
    let later = fx_update::first_frame();
    let args: Vec<_> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .filter(|a| !a.starts_with("--update-trial="))
        .collect();
    log(&match notice {
        None => format!("{version} window {args:?}"),
        Some(Notice::Updated { version: v, notes }) => {
            format!("{version} window {args:?} updated to {v} {notes:?}")
        }
        Some(Notice::RolledBack { failed }) => {
            format!("{version} window {args:?} went back from {failed}")
        }
    });
    let wait_while = |name: &str| {
        while dir.join(name).exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    if behaviour == "crash later" {
        std::process::exit(5);
    }
    wait_while("window stays");
    if let Some(later) = later {
        later.join().unwrap();
    }
    fx_update::window_closed();
    log(&format!("{version} closed"));
    wait_while("process lingers");
}

// ---- The world around it ----

struct World {
    dir: tempfile::TempDir,
    exe: PathBuf,
    scope: String,
    links: bool,
    /// Seconds. Generous, because virus scanners look at every new program.
    trial: u32,
    probation: u32,
    pause: u32,
    read: usize,
    /// Output of the programs that were started. Every program they start inherits it, so it ends when the last one has ended.
    running: Vec<ChildStdout>,
}

const OLD: &str = "0.2.0";
const NEW: &str = "0.3.0";

impl World {
    fn new(links: bool) -> Self {
        Self::called("FasterFileExplorer.exe", links)
    }
    fn called(name: &str, links: bool) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Програми и др");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(dir.path().join("update")).unwrap();
        let exe = folder.join(name);
        fs::write(&exe, program(OLD, "ok")).unwrap();
        Self {
            dir,
            exe,
            scope: format!(
                "FFE-Test-{}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::Relaxed)
            ),
            links,
            trial: PATIENCE.as_secs() as u32,
            // Only closing the window counts, unless a test wants something else.
            probation: 3600,
            pause: 0,
            read: 0,
            running: Vec::new(),
        }
    }
    fn ours(&self, name: &str) -> PathBuf {
        self.dir.path().join("update").join(name)
    }
    fn beside(&self, end: &str) -> PathBuf {
        let stem = self.exe.file_stem().unwrap().to_str().unwrap();
        self.exe.with_file_name(format!("{stem}{end}"))
    }
    fn stage(&self, serial: u64, version: &str, program: &[u8]) {
        let envelope = Signer::new("a", 1).seal(&testing::manifest(serial, version, program));
        fs::write(self.ours("envelope.json"), &envelope).unwrap();
        fs::write(self.ours("staged.json"), &envelope).unwrap();
        fs::write(self.ours("staged.exe"), program).unwrap();
    }
    fn command(&self, program: &Path, stop: &str) -> Command {
        let mut c = Command::new(program);
        c.env(DIR, self.dir.path())
            .env(SCOPE, &self.scope)
            .env(LINKS, if self.links { "1" } else { "0" })
            .env(TRIAL, self.trial.to_string())
            .env(PROBATION, self.probation.to_string())
            .env(PAUSE, self.pause.to_string())
            .env(STOP, stop)
            .stdout(Stdio::piped());
        c
    }
    fn spawn(&mut self) -> Child {
        let command = self.command(&self.exe, "");
        self.launch(command)
    }
    fn launch(&mut self, mut command: Command) -> Child {
        let mut child = command.spawn().unwrap();
        self.running.extend(child.stdout.take());
        child
    }
    /// Start, wait until all processes are gone, and return what has happened.
    fn run(&mut self, stop: &str) -> Vec<String> {
        self.run_program(&self.exe.clone(), stop)
    }
    fn run_program(&mut self, program: &Path, stop: &str) -> Vec<String> {
        let mut command = self.command(program, stop);
        command.arg("C:\\a b");
        self.launch(command).wait().unwrap();
        self.settle();
        self.news()
    }
    /// Wait until every program has ended, also those that were started by others.
    fn settle(&mut self) {
        for mut output in self.running.drain(..) {
            let (done, wait) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = output.read_to_end(&mut Vec::new());
                let _ = done.send(());
            });
            wait.recv_timeout(PATIENCE).expect("still running");
        }
    }
    fn news(&mut self) -> Vec<String> {
        let all = fs::read_to_string(self.dir.path().join("log.txt")).unwrap_or_default();
        let new = all.lines().skip(self.read).map(str::to_owned).collect();
        self.read = all.lines().count();
        new
    }
    fn wait_for_news(&mut self) -> Vec<String> {
        let mut news = Vec::new();
        wait_until("news", || {
            news = self.news();
            !news.is_empty()
        });
        news
    }
    /// Everything up to this line.
    fn wait_for(&mut self, line: &str) -> Vec<String> {
        let mut news = Vec::new();
        wait_until(line, || {
            news.extend(self.news());
            contains(&news, line)
        });
        news
    }
    fn version(&self) -> String {
        disguise(&self.exe).unwrap().0.to_string()
    }
    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.exe.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
    fn only_the_program(&self) -> bool {
        self.files() == [self.exe.file_name().unwrap().to_str().unwrap()]
    }
    fn state(&self) -> String {
        fs::read_to_string(self.ours("state.json")).unwrap_or_default()
    }
    /// Starts until this version is there. Normally that is the first time, but a virus scanner may hold one of the files.
    fn installs(&mut self, version: &str) {
        let mut news = Vec::new();
        while self.version() != version {
            assert!(news.len() < 20, "{version} does not come: {news:?}");
            news.push(self.run(""));
        }
        if news.len() > 1 {
            println!("{version} came late: {news:?}");
        }
    }
    /// Two more normal starts: only this version, no more messages, nothing left behind.
    fn is_calm(&mut self, version: &str) {
        let mut starts = 0;
        // A virus scanner may hold what is to be removed; then the start after that removes it.
        while starts < 2 || (!self.only_the_program() && starts < 20) {
            let news = self.run("");
            let state = self.state().replace(char::is_whitespace, "");
            // In one line, as only the beginning of a message can be read on GitHub.
            assert!(
                news == window_and_close(version, ""),
                "start {starts} of {version}: {news:?}, files {:?}, {state}",
                self.files()
            );
            starts += 1;
        }
        assert_eq!(self.version(), version);
        assert!(self.only_the_program(), "{:?}", self.files());
        assert!(!self.state().contains("\"change\": {"), "{}", self.state());
    }
}

/// A program that has just ended can still be open for a moment, for example in a virus scanner.
fn overwrite(program: &Path, contents: &[u8]) {
    wait_until("the program can be written to", || {
        fs::write(program, contents).is_ok()
    });
}
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < PATIENCE, "waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn window(version: &str, message: &str) -> String {
    format!(r#"{version} window ["C:\\a b"]{message}"#)
}
fn window_and_close(version: &str, message: &str) -> Vec<String> {
    vec![window(version, message), format!("{version} closed")]
}
const UPDATED: &str = r#" updated to 0.3.0 ["First", "Second"]"#;
const WENT_BACK: &str = " went back from 0.3.0";

fn contains(news: &[String], line: &str) -> bool {
    news.iter().any(|l| l == line)
}

// ---- The tests ----

type Test = (&'static str, fn());
const TESTS: &[Test] = &[
    ("nothing_to_do", nothing_to_do),
    ("updates_and_tidies_up", updates_and_tidies_up),
    ("never_without_a_program", never_without_a_program),
    (
        "goes_back_when_the_new_version_fails",
        goes_back_when_the_new_version_fails,
    ),
    ("killed_after_every_step", killed_after_every_step),
    (
        "killed_after_every_step_on_fat",
        killed_after_every_step_on_fat,
    ),
    ("killed_while_going_back", killed_while_going_back),
    (
        "two_bad_starts_without_the_old_process",
        two_bad_starts_without_the_old_process,
    ),
    (
        "goes_back_while_the_new_version_runs_twice",
        goes_back_while_the_new_version_runs_twice,
    ),
    ("started_by_its_short_name", started_by_its_short_name),
    ("dies_after_its_first_picture", dies_after_its_first_picture),
    ("proves_itself_by_running", proves_itself_by_running),
    (
        "repaired_version_after_a_crash",
        repaired_version_after_a_crash,
    ),
    (
        "slow_version_gets_a_second_chance",
        slow_version_gets_a_second_chance,
    ),
    (
        "locked_file_is_not_the_fault_of_the_version",
        locked_file_is_not_the_fault_of_the_version,
    ),
    (
        "hidden_argument_used_by_others",
        hidden_argument_used_by_others,
    ),
    ("names_owned_by_somebody_else", names_owned_by_somebody_else),
    ("waits_for_other_windows", waits_for_other_windows),
    (
        "does_not_wait_for_a_lingering_process",
        does_not_wait_for_a_lingering_process,
    ),
    (
        "foreign_files_are_not_touched",
        foreign_files_are_not_touched,
    ),
    ("only_the_genuine_program", only_the_genuine_program),
    (
        "published_under_a_wrong_number",
        published_under_a_wrong_number,
    ),
    ("locked_or_read_only_program", locked_or_read_only_program),
    ("unusual_names", unusual_names),
    ("switched_off", switched_off),
    ("old_version_started_by_hand", old_version_started_by_hand),
    (
        "replaced_by_the_user_meanwhile",
        replaced_by_the_user_meanwhile,
    ),
    (
        "gives_up_after_three_attempts",
        gives_up_after_three_attempts,
    ),
    ("damaged_state", damaged_state),
];

fn nothing_to_do() {
    let mut w = World::new(true);
    w.is_calm(OLD);
    // A normal start leaves nothing on the disk.
    assert_eq!(w.state(), "");
}

fn updates_and_tidies_up() {
    for links in [true, false] {
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "ok"));
        let news = w.run("");
        assert_eq!(news.len(), 3, "{news:?}");
        assert!(contains(&news, &window(NEW, UPDATED)), "{news:?}");
        assert!(contains(&news, "0.2.0 handed over"));
        assert_eq!(w.version(), NEW);
        // Kept for this one time, in case the new version has other faults.
        assert_eq!(
            disguise(&w.beside(".previous.exe")).unwrap().0.to_string(),
            OLD
        );
        assert!(!w.ours("staged.exe").exists() && !w.ours("staged.json").exists());
        w.is_calm(NEW);
        // And once more.
        w.stage(2, "0.4.0", &program("0.4.0", "ok"));
        w.run("");
        w.is_calm("0.4.0");
    }
}

fn never_without_a_program() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "crash"));
    let exe = w.exe.clone();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let watcher = s.spawn(|| {
            let mut looks = 0u32;
            while !done.load(Ordering::Relaxed) {
                assert!(fs::symlink_metadata(&exe).is_ok(), "gone after {looks}");
                looks += 1;
            }
            looks
        });
        w.run("");
        w.stage(2, "0.4.0", &program("0.4.0", "ok"));
        w.run("");
        done.store(true, Ordering::Relaxed);
        assert!(watcher.join().unwrap() > 100);
    });
    w.is_calm("0.4.0");
}

fn goes_back_when_the_new_version_fails() {
    let behaviours = [
        (true, "crash early"),
        (true, "crash"),
        (true, "quit"),
        (true, "hang"),
        (false, "crash"),
    ];
    for (links, behaviour) in behaviours {
        let mut w = World::new(links);
        let usual = w.trial;
        if behaviour == "hang" {
            w.trial = 1;
        }
        w.stage(1, NEW, &program(NEW, behaviour));
        assert_eq!(w.run(""), window_and_close(OLD, WENT_BACK), "{behaviour}");
        assert_eq!(w.version(), OLD);
        assert!(w.only_the_program(), "{behaviour}: {:?}", w.files());
        w.trial = usual;
        w.stage(2, NEW, &program(NEW, "ok"));
        if behaviour == "hang" {
            // Perhaps the PC was only busy: tried once more, see `slow_version_gets_a_second_chance`.
            w.installs(NEW);
            w.is_calm(NEW);
            continue;
        }
        // The same version is not tried again, the next one is.
        w.is_calm(OLD);
        w.stage(3, "0.3.1", &program("0.3.1", "ok"));
        w.installs("0.3.1");
        w.is_calm("0.3.1");
    }
    // Not a program at all.
    let mut w = World::new(true);
    w.stage(1, NEW, b"MZ this is nothing that Windows could start");
    assert_eq!(w.run(""), window_and_close(OLD, WENT_BACK));
    w.is_calm(OLD);
}

fn killed_at(links: bool, steps: &[&str]) {
    for stop in steps {
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "ok"));
        let news = w.run(stop);
        let step = stop.split('@').next().unwrap();
        assert!(
            contains(&news, &format!("killed {step}")),
            "{stop}: {news:?}"
        );
        let mut all = Vec::new();
        if step == "MovedAway" {
            // The only moment without a program; the old one brings itself back.
            assert!(!w.exe.exists());
            let previous = w.beside(".previous.exe");
            all.extend(w.run_program(&previous, ""));
        }
        assert!(w.exe.exists(), "{stop}: {:?}", w.files());
        for _ in 0..2 {
            all.extend(w.run(""));
        }
        assert!(
            contains(&all, &window(NEW, UPDATED)) || contains(&news, &window(NEW, UPDATED)),
            "{stop}: {news:?} {all:?}"
        );
        w.is_calm(NEW);
    }
}

fn killed_after_every_step() {
    killed_at(
        true,
        &[
            "Noted@0.2.0",
            "Created@0.2.0",
            "Copied@0.2.0",
            "Linked@0.2.0",
            "Replaced@0.2.0",
            "Started@0.2.0",
            "Confirming@0.3.0",
        ],
    );
}

fn killed_after_every_step_on_fat() {
    killed_at(
        false,
        &[
            "Noted@0.2.0",
            "Created@0.2.0",
            "Copied@0.2.0",
            "MovedAway@0.2.0",
            "Replaced@0.2.0",
            "Started@0.2.0",
            "Confirming@0.3.0",
        ],
    );
}

fn killed_while_going_back() {
    // Only the new version is killed: the old one takes over again.
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    let news = w.run("Counted@0.3.0");
    assert!(contains(&news, &window(OLD, WENT_BACK)), "{news:?}");
    w.is_calm(OLD);

    for links in [true, false] {
        for step in ["UndoNoted", "Restored"] {
            let mut w = World::new(links);
            w.stage(1, NEW, &program(NEW, "crash"));
            let news = w.run(&format!("{step}@0.2.0"));
            assert!(contains(&news, &format!("killed {step}")), "{news:?}");
            assert!(w.exe.exists());
            let news = w.run("");
            assert!(contains(&news, &window(OLD, WENT_BACK)), "{step}: {news:?}");
            w.is_calm(OLD);
        }
    }
}

fn two_bad_starts_without_the_old_process() {
    for links in [true, false] {
        // Killed right after starting the new version, as if the power had failed.
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "crash"));
        w.run("Started@0.2.0");
        assert_eq!(w.version(), NEW);
        // The second bad start.
        assert_eq!(w.run(""), Vec::<String>::new());
        let mut news = w.run("");
        news.sort();
        let mut wanted = window_and_close(OLD, WENT_BACK);
        wanted.push("0.3.0 handed over".into());
        wanted.sort();
        assert_eq!(news, wanted);
        w.is_calm(OLD);

        // Killed while the new version puts the old one back.
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "crash"));
        w.run("Started@0.2.0");
        w.run("");
        w.run("UndoNoted@0.3.0");
        assert_eq!(w.version(), NEW);
        let news = w.run("Restored@0.3.0");
        assert_eq!(news, ["killed Restored"]);
        assert_eq!(w.run(""), window_and_close(OLD, WENT_BACK));
        w.is_calm(OLD);

        // Without the old version the new one has to stay.
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "crash"));
        w.run("Started@0.2.0");
        w.run("");
        fs::remove_file(w.beside(".previous.exe")).unwrap();
        overwrite(&w.exe, &program(NEW, "ok"));
        w.run("");
        w.is_calm(NEW);
    }
}

fn goes_back_while_the_new_version_runs_twice() {
    for links in [true, false] {
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "hang, then crash"));
        let mut old = w.spawn();
        w.wait_for("0.3.0 hangs");
        // The user is impatient and clicks again; this one hangs, too, and nobody ends it.
        let mut second = w.spawn();
        w.wait_for("0.3.0 hangs");
        fs::write(w.dir.path().join("crash now"), "").unwrap();
        w.wait_for("0.2.0 window [] went back from 0.3.0");
        old.wait().unwrap();
        assert_eq!(w.version(), OLD);
        assert!(second.try_wait().unwrap().is_none());
        second.kill().unwrap();
        second.wait().unwrap();
        w.settle();
        w.news();
        w.is_calm(OLD);
    }
}

fn started_by_its_short_name() {
    let mut w = World::called("FasterFileExplorer (1).exe", true);
    let mut buffer = vec![0u16; 1024];
    // SAFETY: the buffer is passed with its length.
    let len =
        unsafe { GetShortPathNameW(&HSTRING::from(w.exe.as_path()), Some(&mut buffer)) as usize };
    let short = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
    if short.file_name() == w.exe.file_name() || len == 0 {
        println!("     skipped: this drive has no short names");
        return;
    }
    // The state has to be found under both names: two bad starts count together.
    w.stage(1, NEW, &program(NEW, "crash"));
    w.run("Started@0.2.0");
    assert_eq!(w.run_program(&short, ""), Vec::<String>::new());
    let news = w.run("");
    assert!(contains(&news, &window(OLD, WENT_BACK)), "{news:?}");
    w.is_calm(OLD);
}

fn dies_after_its_first_picture() {
    for links in [true, false] {
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "crash later"));
        let news = w.run("");
        assert!(contains(&news, &window(NEW, UPDATED)), "{news:?}");
        // Not proved yet, so the way back is still open.
        assert_eq!(
            disguise(&w.beside(".previous.exe")).unwrap().0.to_string(),
            OLD
        );
        w.run("");
        let news = w.run("");
        assert!(contains(&news, &window(OLD, WENT_BACK)), "{news:?}");
        w.is_calm(OLD);
    }
}

fn proves_itself_by_running() {
    let mut w = World::new(true);
    w.probation = 0;
    let stays = w.dir.path().join("window stays");
    fs::write(&stays, "").unwrap();
    w.stage(1, NEW, &program(NEW, "ok"));
    let mut old = w.spawn();
    old.wait().unwrap();
    wait_until("the proof", || {
        let state = w.state();
        !state.contains("\"change\": {") && state.contains("\"leftovers\": true")
    });
    fs::remove_file(&stays).unwrap();
    w.settle();
    w.news();
    w.is_calm(NEW);
}

/// The version dies when it has already proved itself. The repaired one has been downloaded in the short time it ran.
fn repaired_version_after_a_crash() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "crash later"));
    w.run("");
    fs::write(w.ours("state.json"), "{}").unwrap();
    fs::remove_file(w.beside(".previous.exe")).unwrap();
    w.stage(2, "0.3.1", &program("0.3.1", "ok"));
    w.run("");
    w.is_calm("0.3.1");

    // Or while it has not: then the old version comes back and installs the repaired one.
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "crash later"));
    w.run("");
    w.stage(2, "0.3.1", &program("0.3.1", "ok"));
    w.run("");
    let news = w.run("");
    assert!(contains(&news, &window(OLD, WENT_BACK)), "{news:?}");
    w.run("");
    w.is_calm("0.3.1");
}

fn slow_version_gets_a_second_chance() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "hang"));
    w.trial = 1;
    for _ in 0..2 {
        assert_eq!(w.run(""), window_and_close(OLD, WENT_BACK));
        assert_eq!(w.version(), OLD);
    }
    w.trial = PATIENCE.as_secs() as u32;
    w.is_calm(OLD);
    assert!(w.state().contains("\"refused\": [\n    \"0.3.0\""));
}

/// Something holds the program longer than anybody waits, at more starts than a crashing version would get.
fn locked_file_is_not_the_fault_of_the_version() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    let lock = w.dir.path().join("lock while replacing");
    fs::write(&lock, "").unwrap();
    for _ in 0..4 {
        assert_eq!(w.run(""), window_and_close(OLD, ""));
        assert!(w.only_the_program(), "{:?}", w.files());
        assert!(w.state().contains("\"paused\": 1"), "{}", w.state());
        assert!(!w.state().contains("\"change\": {"), "{}", w.state());
    }
    fs::remove_file(&lock).unwrap();
    w.run("");
    w.is_calm(NEW);

    // After such a failure there is a pause, so that not every start is slow.
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    // Without short names, as the program itself writes it.
    let path = w.exe.canonicalize().unwrap();
    let path = serde_json::to_string(path.to_str().unwrap().trim_start_matches(r"\\?\")).unwrap();
    let state = |paused: u64| format!(r#"{{"installs":[{{"exe":{path},"paused":{paused}}}]}}"#);
    let now = fx_update::state::now();
    w.pause = 3600;
    fs::write(w.ours("state.json"), state(now - 60)).unwrap();
    assert_eq!(w.run(""), window_and_close(OLD, ""));
    // The pause is over, or the clock was wrong.
    for paused in [now - 3700, now + 1_000_000] {
        overwrite(&w.exe, &program(OLD, "ok"));
        w.stage(1, NEW, &program(NEW, "ok"));
        fs::write(w.ours("state.json"), state(paused)).unwrap();
        w.run("");
        w.is_calm(NEW);
    }
}

fn hidden_argument_used_by_others() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    let mut command = w.command(&w.exe.clone(), "");
    command.arg(format!("--update-trial={}", "a".repeat(32)));
    w.launch(command).wait().unwrap();
    w.settle();
    assert_eq!(w.news(), ["0.2.0 window []", "0.2.0 closed"]);
    w.run("");
    w.is_calm(NEW);
}

/// Another program of the user can stop updates this way, but nothing worse.
fn names_owned_by_somebody_else() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    let name = HSTRING::from(format!("Local\\{}-window", w.scope));
    // SAFETY: valid name; the handle is closed below.
    let handle = unsafe { CreateEventW(None, true, false, &name) }.unwrap();
    assert_eq!(w.run(""), window_and_close(OLD, ""));
    // SAFETY: from above and not used any more.
    unsafe { CloseHandle(handle) }.unwrap();
    w.run("");
    w.is_calm(NEW);
}

fn waits_for_other_windows() {
    let mut w = World::new(true);
    let stays = w.dir.path().join("window stays");
    fs::write(&stays, "").unwrap();
    let mut first = w.spawn();
    assert_eq!(w.wait_for_news(), ["0.2.0 window []"]);
    w.stage(1, NEW, &program(NEW, "ok"));
    let mut second = w.spawn();
    assert_eq!(w.wait_for_news(), ["0.2.0 window []"]);
    assert_eq!(w.version(), OLD);
    fs::remove_file(&stays).unwrap();
    first.wait().unwrap();
    second.wait().unwrap();
    w.settle();
    w.news();
    w.run("");
    w.is_calm(NEW);
}

fn does_not_wait_for_a_lingering_process() {
    for links in [true, false] {
        let mut w = World::new(links);
        let lingers = w.dir.path().join("process lingers");
        fs::write(&lingers, "").unwrap();
        let mut first = w.spawn();
        w.wait_for("0.2.0 closed");
        w.stage(1, NEW, &program(NEW, "ok"));
        let mut second = w.spawn();
        let wanted = r#"0.3.0 window [] updated to 0.3.0 ["First", "Second"]"#;
        let news = w.wait_for("0.3.0 closed");
        assert!(contains(&news, wanted), "{news:?}");
        second.wait().unwrap();
        // The old program is still running, so it cannot be deleted yet. That must disturb nothing.
        let mut third = w.spawn();
        w.wait_for("0.3.0 closed");
        assert!(first.try_wait().unwrap().is_none());
        fs::remove_file(&lingers).unwrap();
        first.wait().unwrap();
        third.wait().unwrap();
        w.settle();
        w.news();
        w.is_calm(NEW);
    }
}

fn foreign_files_are_not_touched() {
    for end in [".previous.exe", ".new.exe"] {
        // A folder, and a second name of some other program.
        let mut w = World::new(true);
        w.stage(1, NEW, &program(NEW, "ok"));
        fs::create_dir(w.beside(end)).unwrap();
        assert_eq!(w.run(""), window_and_close(OLD, ""));
        fs::remove_dir(w.beside(end)).unwrap();
        let other = w.dir.path().join("other.exe");
        fs::write(&other, program("9.9.9", "ok")).unwrap();
        fs::hard_link(&other, w.beside(end)).unwrap();
        assert_eq!(w.run(""), window_and_close(OLD, ""));
        assert!(w.beside(end).exists() && other.exists());

        let mut w = World::new(true);
        w.stage(1, NEW, &program(NEW, "ok"));
        let mine = w.beside(end);
        fs::write(&mine, "my own file").unwrap();
        assert_eq!(w.run(""), window_and_close(OLD, ""));
        assert_eq!(fs::read(&mine).unwrap(), b"my own file");
        assert_eq!(w.version(), OLD);
        fs::remove_file(&mine).unwrap();
        w.run("");
        w.is_calm(NEW);
    }
}

fn only_the_genuine_program() {
    let good = program(NEW, "ok");
    let evil = {
        let mut p = good.clone();
        p[100] ^= 1;
        p
    };
    let seal = |key: u8, serial: u64, version: &str, p: &[u8]| {
        Signer::new("a", key).seal(&testing::manifest(serial, version, p))
    };
    type Attack<'a> = (&'a str, Box<dyn Fn(&World) + 'a>);
    let attacks: Vec<Attack> = vec![
        (
            "changed program",
            Box::new(|w| fs::write(w.ours("staged.exe"), &evil).unwrap()),
        ),
        (
            "longer program",
            Box::new(|w| {
                fs::write(w.ours("staged.exe"), [&good[..], b"x"].concat()).unwrap();
            }),
        ),
        (
            "shorter program",
            Box::new(|w| {
                fs::write(w.ours("staged.exe"), &good[..good.len() - 1]).unwrap();
            }),
        ),
        (
            "no program",
            Box::new(|w| fs::remove_file(w.ours("staged.exe")).unwrap()),
        ),
        (
            "signed by somebody else",
            Box::new(|w| {
                fs::write(w.ours("staged.exe"), &evil).unwrap();
                fs::write(w.ours("staged.json"), seal(2, 1, NEW, &evil)).unwrap();
                fs::write(w.ours("envelope.json"), seal(2, 1, NEW, &evil)).unwrap();
            }),
        ),
        (
            "signed for another purpose",
            Box::new(|w| {
                let manifest = testing::manifest(1, NEW, &good);
                let sealed = Signer::new("a", 1).seal_without_context(&manifest);
                fs::write(w.ours("staged.json"), sealed).unwrap();
            }),
        ),
        (
            "withdrawn by a later text",
            Box::new(|w| {
                fs::write(w.ours("envelope.json"), seal(1, 2, OLD, b"")).unwrap();
            }),
        ),
        (
            "an old version",
            Box::new(|w| {
                let old = program("0.1.0", "ok");
                fs::write(w.ours("staged.exe"), &old).unwrap();
                fs::write(w.ours("staged.json"), seal(1, 9, "0.1.0", &old)).unwrap();
            }),
        ),
        (
            "junk",
            Box::new(|w| fs::write(w.ours("staged.json"), b"{\"payload\":3}").unwrap()),
        ),
        (
            "state that names other files",
            Box::new(|w| {
                let target = w.dir.path().join("precious.exe");
                fs::write(&target, "precious").unwrap();
                fs::write(w.ours("staged.json"), "").unwrap();
                let path = serde_json::to_string(&target).unwrap();
                let change = r#"{"from":"0.2.0","to":"0.3.0","attempts":9,"starts":9,"undo":true}"#;
                fs::write(
                    w.ours("state.json"),
                    format!(
                        r#"{{"installs":[{{"exe":{path},"change":{change},"leftovers":true}}]}}"#
                    ),
                )
                .unwrap();
            }),
        ),
    ];
    for (name, attack) in &attacks {
        let mut w = World::new(true);
        w.stage(1, NEW, &good);
        attack(&w);
        assert_eq!(w.run(""), window_and_close(OLD, ""), "{name}");
        assert_eq!(w.version(), OLD, "{name}");
        assert!(w.only_the_program(), "{name}");
        let precious = w.dir.path().join("precious.exe");
        assert!(!precious.exists() || fs::read(&precious).unwrap() == b"precious");
    }
}

fn published_under_a_wrong_number() {
    let mut w = World::new(true);
    // Signed as 0.3.0, but really the same old version.
    w.stage(1, NEW, &program(OLD, "ok"));
    w.run("");
    w.stage(1, NEW, &program(OLD, "ok"));
    w.is_calm(OLD);
}

fn locked_or_read_only_program() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    // A virus scanner that does not let go.
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&w.exe)
        .unwrap();
    assert_eq!(w.run(""), window_and_close(OLD, ""));
    assert_eq!(w.version(), OLD);
    drop(lock);
    w.run("");
    w.is_calm(NEW);

    for links in [true, false] {
        let mut w = World::new(links);
        let mut rights = fs::metadata(&w.exe).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&w.exe, rights).unwrap();
        w.stage(1, NEW, &program(NEW, "ok"));
        w.run("");
        w.is_calm(NEW);
    }

    // The new file is held for a moment right after it was written.
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    let new = w.beside(".new.exe");
    std::thread::scope(|s| {
        s.spawn(|| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10) {
                if let Ok(file) = File::open(&new) {
                    std::thread::sleep(Duration::from_millis(300));
                    drop(file);
                    return;
                }
            }
        });
        w.run("");
    });
    w.is_calm(NEW);
}

fn unusual_names() {
    for name in [
        "FasterFileExplorer (1).exe",
        "Проводник.EXE",
        "a.b.c.exe",
        "program",
    ] {
        let mut w = World::called(name, true);
        w.stage(1, NEW, &program(NEW, "ok"));
        w.run("");
        w.is_calm(NEW);
    }
}

fn switched_off() {
    let mut w = World::new(true);
    let settings = w.dir.path().join("settings.json");
    w.stage(1, NEW, &program(NEW, "ok"));
    for text in [r#"{"auto_update":false}"#, "damaged"] {
        fs::write(&settings, text).unwrap();
        w.is_calm(OLD);
    }
    fs::write(&settings, r#"{"auto_update":false}"#).unwrap();
    // The user has clicked "Download now".
    fs::write(w.ours("state.json"), r#"{"asked":"0.3.0"}"#).unwrap();
    w.run("");
    w.is_calm(NEW);
}

fn old_version_started_by_hand() {
    // The new version does not even get as far as our code, and the old process was killed.
    for links in [true, false] {
        let mut w = World::new(links);
        w.stage(1, NEW, &program(NEW, "crash early"));
        w.run("Started@0.2.0");
        w.run("");
        assert_eq!(w.version(), NEW);
        let previous = w.beside(".previous.exe");
        let news = w.run_program(&previous, "");
        assert!(contains(&news, "0.2.0 handed over"), "{news:?}");
        assert!(contains(&news, &window(OLD, WENT_BACK)), "{news:?}");
        w.is_calm(OLD);
    }
    // After a good update it is just a copy.
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    w.run("");
    let previous = w.beside(".previous.exe");
    let news = w.run_program(&previous, "");
    assert_eq!(news, window_and_close(OLD, ""));
    w.is_calm(NEW);
}

fn replaced_by_the_user_meanwhile() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    w.run("Copied@0.2.0");
    overwrite(&w.exe, &program("0.5.0", "ok"));
    w.is_calm("0.5.0");
}

fn gives_up_after_three_attempts() {
    let mut w = World::new(true);
    w.stage(1, NEW, &program(NEW, "ok"));
    for _ in 0..3 {
        assert!(contains(&w.run("Copied@0.2.0"), "killed Copied"));
    }
    w.is_calm(OLD);
    assert!(
        w.state().contains("\"refused\": [\n    \"0.3.0\""),
        "{}",
        w.state()
    );
}

fn damaged_state() {
    for (step, version) in [("Copied@0.2.0", OLD), ("Started@0.2.0", NEW)] {
        let mut w = World::new(true);
        w.stage(1, NEW, &program(NEW, "ok"));
        w.run(step);
        fs::write(w.ours("state.json"), "\0\0\0").unwrap();
        // Whatever is left behind then, there is a program that works.
        let news = w.run("");
        assert!(contains(&news, &window(version, "")), "{step}: {news:?}");
    }
}
