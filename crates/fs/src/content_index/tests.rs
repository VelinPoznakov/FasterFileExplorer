use super::build::{Trust, UNFINISHED};
use super::*;
use crate::content::Buffers;
use crate::index::Known;
use crate::search::{SearchOptions, search_in};
use fx_core::CancelToken;
use fx_core::query::Query;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: Arc<Store>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        let store = Self::store(&tmp.path().join("index"), &root);
        // With the rights of an administrator, as on GitHub, it would not be made.
        fs::create_dir(&store.dir).unwrap();
        choose(&store.dir, None, std::slice::from_ref(&root));
        Self {
            _tmp: tmp,
            root,
            store,
        }
    }

    /// As another window has it.
    fn store(dir: &Path, root: &Path) -> Arc<Store> {
        Arc::new(Store {
            too_fresh: 0,
            ..Store::new(dir.into(), vec![root.into()])
        })
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn build(&self, trust: Trust) {
        self.build_without(0, trust);
    }

    /// So many files are open. Others may be so for a moment, because a virus scanner is looking at them.
    fn build_without(&self, open: u64, mut trust: Trust) {
        let turn = self.store.turn().unwrap();
        let folder = &self.store.folders[0];
        for _ in 0..100 {
            self.store
                .build(folder, trust, &CancelToken::new(), &turn)
                .unwrap();
            if self.header().skipped <= open {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            trust = Trust::Changes;
        }
    }

    fn header(&self) -> Header {
        let place = system::place(&self.root).unwrap();
        self.store.open(place).unwrap().header
    }

    /// How many files are not read.
    fn ruled_out(&self, needle: &str) -> usize {
        let wanted = Wanted::new(Needles::new([needle]).folded()).unwrap();
        let folder = &self.store.folders[0];
        self.store
            .rule_out(folder, &wanted, &|| false)
            .map_or(0, |r| r.files.len())
    }

    fn find_with(&self, store: Option<&Arc<Store>>, below: &Path, needles: &[&str]) -> Vec<String> {
        let mut query = Query::parse("content:x", 0, 0);
        query.content = needles.iter().map(|n| (*n).into()).collect();
        let opts = SearchOptions {
            include_hidden: true,
            include_system: true,
            max_results: usize::MAX,
        };
        let found = Mutex::new(Vec::new());
        search_in(
            |roots, numbered| match numbered {
                true => Known::numbered(roots),
                false => Known::below(roots),
            },
            |roots, needles| Filter::with(store?, roots, needles, true),
            &[below.into()],
            &query,
            opts,
            &CancelToken::new(),
            &AtomicU64::new(0),
            &|batch| found.lock().extend(batch),
        );
        let mut found: Vec<String> = found
            .into_inner()
            .iter()
            .map(|e| e.path(Path::new("")).to_string_lossy().into_owned())
            .collect();
        found.sort();
        found
    }

    /// Checks that the index makes no difference, and returns the names of what has been found.
    fn find(&self, needle: &str) -> Vec<String> {
        let with = self.find_with(Some(&self.store), &self.root, &[needle]);
        assert_eq!(
            with,
            self.find_with(None, &self.root, &[needle]),
            "{needle}"
        );
        with.iter()
            .map(|p| Path::new(p).file_name().unwrap().to_string_lossy().into())
            .collect()
    }
}

/// The same numbers every time.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }
    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }

    /// Letters whose small ones are shorter, longer, the same as others or not there, and a few plain ones, so that words
    /// repeat.
    fn text(&mut self, len: usize) -> String {
        const LETTERS: &str = "abcABC  \nжукЖУКйЙİıςΣσKkſßẞȺⱥéÉ€日本😀𐐀\u{FFFD}\u{301}";
        let letters: Vec<char> = LETTERS.chars().collect();
        let some = 2 + self.below(letters.len() - 2);
        let from = self.below(letters.len());
        (0..len)
            .map(|_| letters[(from + self.below(some)) % letters.len()])
            .collect()
    }

    /// The text in one of the ways in which files have it, sometimes damaged.
    fn file(&mut self) -> Vec<u8> {
        let len = self.of(&[0, 1, 2, 3, 10, 100, 1000, 5000]);
        let mut text = self.text(len);
        if self.below(30) == 0 {
            // Something on the border between two pieces.
            text = format!("{}{text}", ".".repeat((256 << 10) - self.below(len + 9)));
        }
        let mut bytes: Vec<u8> = match self.below(6) {
            0 => format!("\u{FEFF}{text}")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect(),
            1 => format!("\u{FEFF}{text}")
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect(),
            2 => format!("\u{FEFF}{text}").into_bytes(),
            3 => text
                .chars()
                .map(|c| u32::from(c) as u8)
                .map(|b| b.max(1))
                .collect(),
            _ => text.into_bytes(),
        };
        for _ in 0..self.of(&[0, 0, 0, 1, 5]) {
            if !bytes.is_empty() {
                let at = self.below(bytes.len());
                match self.below(3) {
                    0 => bytes[at] = self.below(256) as u8,
                    1 => drop(bytes.remove(at)),
                    _ => bytes.insert(at, self.of(b"\xC3\xE2\xFF\x80\xD0\x00a")),
                }
            }
        }
        bytes
    }

    /// A part of the text as one of the ways to read it shows it, or something else.
    fn needle(&mut self, file: &[u8]) -> String {
        let text = match self.below(8) {
            0 => self.text(20),
            1 => crate::text::ansi().decode(file),
            _ => match crate::text::Bom::detect(file) {
                Some((bom, 2)) => crate::text::decode_utf16(&file[2..], bom),
                _ => String::from_utf8_lossy(file).into_owned(),
            },
        };
        let chars: Vec<char> = text.chars().collect();
        // Often near the end, which is where the pieces of long files meet.
        let from = match self.below(2) {
            0 => self.below(chars.len() + 1),
            _ => chars.len() - self.below(chars.len().min(1200) + 1),
        };
        let part = chars[from..].iter().take(1 + self.below(9));
        part.flat_map(|&c| match self.below(3) {
            0 => c.to_uppercase().collect::<Vec<_>>(),
            1 => c.to_lowercase().collect(),
            _ => vec![c],
        })
        .collect()
    }
}

/// The most important one: no file that contains the needles is ever ruled out.
#[test]
fn random_texts_and_needles() {
    let f = Fixture::new();
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let files: Vec<(PathBuf, Vec<u8>)> = (0..400)
        .map(|i| {
            let content = random.file();
            (f.write(&format!("{}/{i}", i % 7), &content), content)
        })
        .collect();
    f.build(Trust::Nothing);
    assert_eq!(f.header().files, 400);
    let mut known = HashMap::new();
    let mut index = f.store.open(system::place(&f.root).unwrap()).unwrap();
    index
        .read(&|| false, &mut |r| {
            known.insert(r.id, r.bits.unwrap().to_vec());
        })
        .unwrap();
    let known: Vec<&Vec<u8>> = files
        .iter()
        .map(|(path, _)| &known[&system::id(&File::open(path).unwrap()).unwrap()])
        .collect();
    let (mut cases, mut hits, mut avoided) = (0, 0, 0);
    let mut buffers = Buffers::new();
    for round in 0..4000 {
        let from = random.below(files.len());
        let mut texts = vec![random.needle(&files[from].1)];
        if random.below(4) == 0 {
            texts.push(random.needle(&files[from].1));
        }
        let needles = Needles::new(texts.iter().map(String::as_str));
        let Some(wanted) = Wanted::new(needles.folded()) else {
            continue;
        };
        // The file they were taken from, and some others.
        for at in std::iter::once(from).chain((round % 100..files.len()).step_by(100)) {
            let (path, content) = &files[at];
            let found = needles.all_in(path, &mut buffers, &|| false).unwrap();
            let is_out = !wanted.may_be_in(known[at]);
            assert!(!(found && is_out), "{texts:?} in {path:?}: {content:?}");
            cases += 1;
            hits += usize::from(found);
            avoided += usize::from(is_out);
        }
    }
    println!("{cases} cases, {hits} hits, {avoided} files not read");
    assert!(cases > 8000 && hits > 500 && avoided > cases / 2);
}

#[test]
fn searches_find_the_same() {
    let f = Fixture::new();
    let mut random = Random(77);
    let files: Vec<Vec<u8>> = (0..150)
        .map(|i| {
            let content = random.file();
            f.write(&format!("{}/{}/{i}.txt", i % 3, i % 11), &content);
            content
        })
        .collect();
    f.build(Trust::Nothing);
    let mut found = 0;
    for _ in 0..60 {
        let of = &files[random.below(files.len())];
        let needles = [random.needle(of), random.needle(of)];
        let needles: Vec<&str> = needles[..1 + random.below(2)]
            .iter()
            .map(String::as_str)
            .filter(|n| !n.is_empty())
            .collect();
        if needles.is_empty() {
            continue;
        }
        // Also from a folder below, and from one above.
        for below in [&f.root, &f.root.join("1"), f.root.parent().unwrap()] {
            let with = f.find_with(Some(&f.store), below, &needles);
            assert_eq!(with, f.find_with(None, below, &needles), "{needles:?}");
            found += with.len();
        }
    }
    assert!(found > 200, "{found}");
}

/// Change a file and set its date to what it was.
fn change_secretly(path: &Path, content: &[u8]) {
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    let before = file.metadata().unwrap();
    assert_eq!(before.len(), content.len() as u64);
    file.write_all(content).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
}

#[test]
fn changes_are_noticed() {
    let f = Fixture::new();
    let names = ["same", "longer", "moved", "gone", "one", "two", "a/still"];
    let paths = names.map(|n| f.write(n, format!("this is number {n:7}")));
    let date = SystemTime::now() - Duration::from_secs(100_000);
    for path in &paths {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(date).unwrap();
    }
    f.build(Trust::Nothing);
    assert_eq!(f.header().files, 7);
    assert_eq!(f.ruled_out("elephant"), 7);
    assert!(f.find("elephant").is_empty());

    let content = |n: &str| format!("this is elephant{n:6}").into_bytes();
    // The same size and date.
    change_secretly(&paths[0], &content("s"));
    fs::write(&paths[1], "there is an elephant in this one").unwrap();
    fs::rename(&paths[2], f.root.join("a/moved")).unwrap();
    fs::remove_file(&paths[3]).unwrap();
    // Two files change places. They have the same size and date.
    fs::rename(&paths[4], f.root.join("other")).unwrap();
    fs::rename(&paths[5], &paths[4]).unwrap();
    fs::rename(f.root.join("other"), &paths[5]).unwrap();
    f.write("a/new", "a new elephant");
    assert_eq!(f.find("elephant"), ["new", "longer", "same"]);
    assert_eq!(f.find("number one"), ["two"]);
    assert_eq!(f.find("a/still"), ["still"]);

    // Another file with the name, size and date of the old one.
    let new = f.write("temporary", content("o"));
    let file = OpenOptions::new().write(true).open(&new).unwrap();
    file.set_modified(date).unwrap();
    drop(file);
    fs::rename(&new, &paths[4]).unwrap();
    assert_eq!(f.find("elephant"), ["new", "longer", "one", "same"]);

    // Another window begins with the file, and with the changes since.
    let other = Fixture::store(&f.store.dir, &f.root);
    let found = f.find_with(Some(&other), &f.root, &["elephant"]);
    assert_eq!(found.len(), 4);

    for trust in [Trust::Changes, Trust::Nothing] {
        f.build(trust);
        assert_eq!(f.header().files, 7, "{trust:?}");
        assert_eq!(f.ruled_out("elephant"), 3, "{trust:?}");
        assert_eq!(f.find("elephant"), ["new", "longer", "one", "same"]);
        assert_eq!(f.find("number two").len(), 0);
        assert_eq!(f.find("number moved"), ["moved"]);
        assert_eq!(
            f.store.folders[0]
                .state
                .lock()
                .as_ref()
                .unwrap()
                .changed
                .len(),
            0
        );
    }
}

#[test]
fn a_file_with_two_names() {
    let f = Fixture::new();
    let one = f.write("one", "some words");
    let two = f.root.join("a").join("two");
    fs::create_dir(two.parent().unwrap()).unwrap();
    fs::hard_link(&one, &two).unwrap();
    f.write("three", "others");
    f.build(Trust::Nothing);
    assert_eq!(f.find("words"), ["two", "one"]);
    assert!(f.find("elephant").is_empty());
    change_secretly(&two, b"elephants!");
    assert_eq!(f.find("elephant"), ["two", "one"]);
    // A name from the time after the index.
    let three = f.root.parent().unwrap().join("outside");
    fs::hard_link(f.root.join("three"), &three).unwrap();
    change_secretly(&three, b"3rdone");
    assert_eq!(f.find("3rdone"), ["three"]);
}

/// Programs keep logs open for days. Their sizes and dates in the folder may be old ones.
#[test]
fn files_that_stay_open() {
    // Elsewhere it does not matter that they are.
    let open = |n| if system::FOLLOWS { n } else { 0 };
    let f = Fixture::new();
    f.write("other", "quiet");
    let path = f.write("before", "first line\n");
    let mut before = OpenOptions::new().append(true).open(path).unwrap();
    before.write_all(b"second line\n").unwrap();
    let path = f.write("after", "first line\n");
    f.build_without(open(1), Trust::Nothing);
    before.write_all(b"an elephant\n").unwrap();
    assert_eq!(f.find("elephant"), ["before"]);
    let mut after = OpenOptions::new().append(true).open(path).unwrap();
    after.write_all(b"an elephant\n").unwrap();
    assert_eq!(f.find("elephant"), ["after", "before"]);
    f.build_without(open(2), Trust::Changes);
    after.write_all(b"a tiger\n").unwrap();
    before.seek(SeekFrom::Start(0)).unwrap();
    before.write_all(b"a tiger\n").unwrap();
    assert_eq!(f.find("tiger"), ["after", "before"]);
    if system::FOLLOWS {
        assert_eq!((f.header().files, f.header().skipped), (1, 2));
    }
    drop((before, after));
    f.build(Trust::Changes);
    assert_eq!((f.header().files, f.header().skipped), (3, 0));
    assert_eq!(f.find("tiger"), ["after", "before"]);
    assert_eq!(f.ruled_out("tiger"), 1);
}

/// Looking at files is never a reason for others to fail.
#[test]
fn others_are_not_disturbed() {
    let f = Fixture::new();
    let path = f.write("busy", "content");
    let stop = AtomicBool::new(false);
    let looks = AtomicU64::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let _ = system::look(&path);
                looks.fetch_add(1, Ordering::Relaxed);
            }
        });
        let mut failed = None;
        for i in 0..3000 {
            let result = fs::write(&path, format!("content {i}"))
                .and_then(|()| fs::read(&path))
                .map(|read| assert_eq!(read, format!("content {i}").as_bytes()));
            failed = failed.or(result.err());
        }
        stop.store(true, Ordering::Relaxed);
        assert!(failed.is_none(), "{failed:?}");
    });
    assert!(looks.into_inner() > 100);
}

#[test]
fn just_changed_files_are_left_for_later() {
    let f = Fixture::new();
    let path = f.write("a", "some words");
    // Still new when a busy computer takes long to get to it.
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(600))
        .unwrap();
    drop(file);
    let store = Store::new(f.store.dir.clone(), vec![f.root.clone()]);
    let turn = store.turn().unwrap();
    let folder = &store.folders[0];
    store
        .build(folder, Trust::Nothing, &CancelToken::new(), &turn)
        .unwrap();
    assert_eq!((f.header().files, f.header().skipped), (0, 1));
    assert!(f.find("elephant").is_empty());
}

#[test]
fn very_large_files_are_read() {
    let f = Fixture::new();
    let path = f.write("large", "word ".repeat(3000));
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_len((64 << 20) + 1).unwrap();
    drop(file);
    f.write("binary", b"\0elephant");
    f.write("empty", b"");
    f.build(Trust::Nothing);
    // On the large one there is a note at most.
    let files = if system::FOLLOWS { 3 } else { 2 };
    assert_eq!((f.header().files, f.header().skipped), (files, 0));
    assert_eq!(f.find("word word"), ["large"]);
    assert!(f.find("elephant").is_empty());
}

/// Texts with too many different parts are read by every search, and not tried again before they change.
#[test]
fn what_is_of_no_use_is_not_tried_again() {
    let f = Fixture::new();
    let mut random = Random(5);
    let mut strange = || -> String {
        let letter = |c: u64| char::from_u32(0x4E00 + (c % 20_000) as u32).unwrap();
        (0..700_000)
            .map(|_| letter(random.below(20_000) as u64))
            .collect()
    };
    let path = f.write("strange", strange());
    f.write("other", "some words");
    f.build(Trust::Nothing);
    let known = |f: &Fixture| {
        f.find("some words");
        let state = f.store.folders[0].state.lock();
        let state = state.as_ref().unwrap();
        (
            state.files.len(),
            state.always.len(),
            state.changed.len() + state.new.len(),
        )
    };
    assert_eq!(known(&f), (1, 1, 0));
    f.build(Trust::Changes);
    f.build(Trust::Nothing);
    assert_eq!(known(&f), (1, 1, 0));
    // Nobody needs a new index because of it.
    fs::write(&path, strange() + "elephant").unwrap();
    assert_eq!(known(&f), (1, 1, 0));
    assert_eq!(f.find("elephant"), ["strange"]);
    fs::write(&path, "short").unwrap();
    assert_eq!(f.find("short"), ["strange"]);
    f.build(Trust::Changes);
    assert_eq!(known(&f), (2, 0, 0));
    assert_eq!(f.find("short"), ["strange"]);
}

/// However often it is made anew, and whatever comes from the one before.
#[test]
fn all_index_files_have_one_limit() {
    const ROOM: u64 = 20_000;
    let f = Fixture::new();
    let store = |f: &Fixture| {
        Arc::new(Store {
            room: ROOM,
            too_fresh: 0,
            ..Store::new(f.store.dir.clone(), vec![f.root.clone()])
        })
    };
    let mut random = Random(6);
    let mut f = Fixture {
        store: store(&f),
        ..f
    };
    let mut write = |f: &Fixture, i: usize| {
        let text = random.text(900);
        f.write(&format!("{i}"), format!("{text} number {i} end"));
    };
    (0..60).for_each(|i| write(&f, i));
    let mut sizes = Vec::new();
    for round in 0..6 {
        f.build(if round % 3 == 0 {
            Trust::Nothing
        } else {
            Trust::Changes
        });
        sizes.push(f.store.size(None));
        // Those with a record change, or others do.
        (round * 7..round * 7 + 20).for_each(|i| write(&f, i));
        for i in [0, 30, 59] {
            assert_eq!(f.find(&format!("number {i} end")).len(), 1);
        }
    }
    assert!(
        sizes.iter().all(|s| (ROOM / 2..=ROOM).contains(s)),
        "{sizes:?}"
    );
    // The index of another folder leaves less.
    let other = f.root.join("0-other");
    fs::create_dir(&other).unwrap();
    let place = system::place(&other).unwrap();
    fs::write(f.store.path(place), vec![0; 15_000]).unwrap();
    f.store = store(&f);
    for trust in [Trust::Changes, Trust::Nothing] {
        f.build(trust);
        assert!(f.store.size(None) <= ROOM, "{}", f.store.size(None));
    }
    assert_eq!(f.find("number 59 end").len(), 1);
}

#[test]
fn folders_of_the_program_are_left_out() {
    let f = Fixture::new();
    f.write("a", "some words");
    f.write("Program/settings", "an elephant");
    f.write("other/program/b", "other words");
    let store = Arc::new(Store {
        too_fresh: 0,
        own: vec![f.root.join("Program")],
        ..Store::new(f.store.dir.clone(), vec![f.root.clone()])
    });
    let f = Fixture { store, ..f };
    f.build(Trust::Nothing);
    assert_eq!(f.header().files, 2);
    assert_eq!(f.find("elephant"), ["settings"]);
    f.write("Program/settings", "a tiger");
    assert_eq!(f.find("tiger"), ["settings"]);
    let state = f.store.folders[0].state.lock();
    assert!(state.as_ref().unwrap().new.is_empty());
}

/// Another window takes the folder from the list while the index is being made.
#[test]
fn an_index_that_is_not_wanted_any_more() {
    let f = Fixture::new();
    f.write("a", "some words");
    f.build(Trust::Nothing);
    let place = system::place(&f.root).unwrap();
    let build = || {
        let turn = f.store.turn().unwrap();
        let folder = &f.store.folders[0];
        f.store
            .build(folder, Trust::Nothing, &CancelToken::new(), &turn)
    };
    let other = f.root.with_file_name("other");
    fs::create_dir(&other).unwrap();
    choose(
        &f.store.dir,
        Some(std::slice::from_ref(&f.root)),
        std::slice::from_ref(&other),
    );
    assert!(!f.store.path(place).exists());
    assert_eq!(build().unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(!f.store.path(place).exists() && !f.store.dir.join(UNFINISHED).exists());
    assert_eq!(f.find("some words"), ["a"]);
}

#[test]
fn a_damaged_or_foreign_index_is_made_again() {
    let f = Fixture::new();
    f.write("a", "some words");
    f.write("b", "other words");
    f.build(Trust::Nothing);
    let path = f.store.path(system::place(&f.root).unwrap());
    let good = fs::read(&path).unwrap();
    for bad in [
        [&good[..good.len() - 9], &[0; 9]].concat(),
        good[..100].to_vec(),
        Vec::new(),
        b"something else that is long enough to be a header, but is not one, whatever it may look like".to_vec(),
    ] {
        fs::write(&path, &bad).unwrap();
        // Both for a window that has seen the good one and for a new one.
        for store in [&f.store, &Fixture::store(&f.store.dir, &f.root)] {
            assert_eq!(f.find_with(Some(store), &f.root, &["some words"]).len(), 1);
            assert!(f.find_with(Some(store), &f.root, &["elephant"]).is_empty());
        }
        f.build(Trust::Changes);
        assert_eq!(f.ruled_out("elephant"), 2);
    }
    // For another folder.
    let other = Fixture::new();
    other.write("a", "elephant");
    let place = system::place(&other.root).unwrap();
    fs::write(other.store.path(place), &good).unwrap();
    assert_eq!(other.find("elephant"), ["a"]);
    assert_eq!(other.ruled_out("something"), 0);
}

#[test]
fn nothing_is_left_of_one_that_was_given_up() {
    let f = Fixture::new();
    f.write("a", "some words");
    f.build(Trust::Nothing);
    let before = f.header();
    f.write("b", "elephant");
    let cancel = CancelToken::new();
    cancel.cancel();
    let turn = f.store.turn().unwrap();
    assert!(f.store.turn().is_none(), "one at a time");
    for trust in [Trust::Changes, Trust::Nothing] {
        let result = f.store.build(&f.store.folders[0], trust, &cancel, &turn);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!f.store.dir.join(UNFINISHED).exists());
        assert_eq!(f.header(), before);
    }
    assert_eq!(f.find("elephant"), ["b"]);
}

#[test]
fn only_searches_that_it_can_help_use_it() {
    let f = Fixture::new();
    f.write("a", "some words");
    f.build(Trust::Nothing);
    let filter = |root: &Path, needles: &[&str]| {
        let needles = Needles::new(needles.iter().copied());
        Filter::with(&f.store, &[root.into()], &needles, true).is_some()
    };
    assert!(filter(&f.root, &["words"]) && filter(&f.root, &["wo", "wor"]));
    assert!(
        filter(&f.root.join("a/b"), &["words"])
            && filter(f.store.dir.parent().unwrap(), &["words"])
    );
    assert!(
        !filter(&f.root, &["wo"]) && !filter(&f.root, &[]) && !filter(&f.store.dir, &["words"])
    );
    assert!(!filter(&f.root.with_file_name("root2"), &["words"]));
}

#[cfg(windows)]
mod windows;

/// `cargo test -p fx_fs --release -- --ignored --nocapture --test-threads 1 bench_content_index`, with a folder in
/// `FX_BENCH_DIR`, or the sources of all libraries that cargo has loaded. Nothing in it is changed.
#[test]
#[ignore = "benchmark"]
fn bench_content_index() {
    let root = std::env::var_os("FX_BENCH_DIR").map(PathBuf::from);
    let root = root.unwrap_or_else(|| std::env::home_dir().unwrap().join(".cargo/registry/src"));
    let tmp = tempfile::tempdir().unwrap();
    choose(tmp.path(), None, std::slice::from_ref(&root));
    let store = Fixture::store(tmp.path(), &root);
    let f = Fixture {
        _tmp: tmp,
        root,
        store,
    };
    // Everything comes from the cache of the system from here on.
    f.find_with(None, &f.root, &["something that is nowhere"]);
    for (what, trust) in [
        ("made", Trust::Nothing),
        ("looked at every file again", Trust::Nothing),
        ("updated", Trust::Changes),
    ] {
        let start = Instant::now();
        f.build(trust);
        println!("{what} in {:?}", start.elapsed());
    }
    let place = system::place(&f.root).unwrap();
    let (header, len) = f.store.open(place).map(|i| (i.header, i.len)).unwrap();
    println!(
        "{} files, {} skipped, {:.1} MB",
        header.files,
        header.skipped,
        len as f64 / 1e6
    );
    for needles in [
        &["something that is nowhere"][..],
        &["zyzzyva"],
        &["FSCTL_REQUEST_FILTER_OPLOCK"],
        &["memchr_iter"],
        &["utf-16 surrogate"],
        &["страница"],
        &["unsafe"],
        &["fn main"],
        &["the"],
    ] {
        let mut times = [Vec::new(), Vec::new()];
        let mut found = [0, 0];
        for _ in 0..7 {
            for (i, store) in [None, Some(&f.store)].into_iter().enumerate() {
                let start = Instant::now();
                found[i] = f.find_with(store, &f.root, needles).len();
                times[i].push(start.elapsed());
            }
        }
        assert_eq!(found[0], found[1]);
        let [without, with] = times.map(|mut t| {
            t.sort();
            t[3].as_secs_f64() * 1000.0
        });
        println!(
            "{:<30} {:>6} hits, not read {:>6}: {without:>8.1} ms -> {with:>8.1} ms, {:.1}x",
            needles[0],
            found[0],
            f.ruled_out(needles[0]),
            without / with
        );
    }
}
