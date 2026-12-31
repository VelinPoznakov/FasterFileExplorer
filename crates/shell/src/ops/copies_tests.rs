//! A folder takes the place of the Recycle Bin here.
#[cfg(windows)]
use super::copies::IN_USE;
use super::copies::{CHANGED, NOTHING_STAYS, ROUND_FILES, compared};
use super::tests::{quiet, temp};
use super::*;
use fx_core::ops::{Compared, EqualFiles};
use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};

const REFUSED: &str = "The item cannot be moved to the Recycle Bin.";
const GONE: &str = "It is gone, but it has not arrived in the Recycle Bin.";
const FOREVER: &str = "It was deleted for good instead of being moved to the Recycle Bin.";

/// The clock of some computers moves on only every 16 ms. The date does not tell apart what happens to a file within that time.
fn wait_for_clock() {
    std::thread::sleep(std::time::Duration::from_millis(40));
}

/// What the engine calls instead of recycling. Items get into trouble that is named at the beginning of their names.
pub(super) fn recycle(shared: &Shared, paths: &[PathBuf], bin: &Path) {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    for path in paths {
        if !shared.step(path) {
            return;
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        if name.starts_with("late") {
            fs::write(path, "written at the last moment").unwrap();
        }
        if name.starts_with("cancel") {
            shared.control().cancel();
        }
        #[cfg(windows)]
        if name.starts_with("guarded") {
            let kept = path.with_file_name("kept");
            assert!(fs::OpenOptions::new().write(true).open(&kept).is_err());
            assert!(fs::remove_file(&kept).is_err());
            assert!(fs::rename(&kept, path.with_file_name("other")).is_err());
        }
        // Windows prevents this, see "guarded".
        #[cfg(not(windows))]
        if name.starts_with("rewrite") {
            fs::write(path.with_file_name("kept"), "another").unwrap();
        } else if name.starts_with("remove") {
            // The engine asks once more about what is left.
            let _ = fs::remove_file(path.with_file_name("kept"));
        }
        if shared.expected.allows(Some(path)).is_err() || name.starts_with("refused") {
            if name.starts_with("refused") {
                shared.error(path, REFUSED);
            }
            // As Windows does it: all others are left out without a word.
            return;
        }
        if name.starts_with("vanish") {
            fs::remove_file(path).unwrap();
            continue;
        }
        if name.starts_with("forever") {
            fs::remove_file(path).unwrap();
            shared.record(OpRecord::DeletedForever { path: path.clone() });
            continue;
        }
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let physical = bin.join(format!("{number} {name}"));
        fs::rename(path, &physical).unwrap();
        shared.record(OpRecord::Recycled {
            original: path.clone(),
            physical,
        });
    }
}

struct Test {
    _dir: tempfile::TempDir,
    dir: PathBuf,
    bin: PathBuf,
}

/// Files that went, and those that did not with the reason; both by name.
type Result = (Vec<String>, Vec<(String, String)>);

impl Test {
    fn new() -> Self {
        let (guard, path) = temp();
        let [dir, bin] = ["files", "bin"].map(|n| path.join(n));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&bin).unwrap();
        Self {
            _dir: guard,
            dir,
            bin,
        }
    }
    fn file(&self, name: &str, content: &[u8]) -> Compared {
        let path = self.dir.join(name);
        if path.exists() {
            wait_for_clock();
        }
        fs::write(&path, content).unwrap();
        compared(&path)
    }
    /// "kept" and these, all equal.
    fn group(&self, names: &[&str]) -> EqualFiles {
        let group = EqualFiles {
            keep: vec![self.file("kept", b"content")],
            remove: names.iter().map(|n| self.file(n, b"content")).collect(),
        };
        wait_for_clock();
        group
    }
    fn has(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    fn outcome(&self, groups: Vec<EqualFiles>) -> OpOutcome {
        let request = OpRequest::RecycleCopies(groups);
        #[cfg(windows)]
        {
            let shared = Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()));
            outcome_of(&shared, || {
                let mut engine = Engine::new(shared.clone(), 0, false);
                engine.bin = Some(self.bin.clone());
                engine.run(request);
            })
        }
        #[cfg(not(windows))]
        {
            let knobs = Knobs {
                bin: Some(self.bin.clone()),
                ..Knobs::default()
            };
            start_with(request, quiet(), knobs).outcome.recv().unwrap()
        }
    }

    fn run(&self, groups: Vec<EqualFiles>) -> Result {
        let outcome = self.outcome(groups);
        let name = |p: &Path| p.file_name().unwrap().to_str().unwrap().to_owned();
        let went = outcome.records.iter().map(|r| match r {
            OpRecord::Recycled { original, physical } => {
                assert!(!original.exists() && physical.exists());
                name(original)
            }
            other => panic!("{other:?}"),
        });
        let stayed = outcome
            .errors
            .iter()
            .map(|e| (name(&e.path), e.message.clone()));
        (went.collect(), stayed.collect())
    }
}

fn because(names: &[&str], why: &str) -> Vec<(String, String)> {
    names
        .iter()
        .map(|n| ((*n).to_owned(), why.to_owned()))
        .collect()
}

#[test]
fn copies_go_and_one_stays() {
    let t = Test::new();
    let large: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    let more = EqualFiles {
        keep: vec![t.file("large", &large)],
        remove: vec![t.file("large 2", &large)],
    };
    let result = t.run(vec![t.group(&["guarded a", "b"]), more]);
    assert_eq!(result.0, ["guarded a", "b", "large 2"]);
    assert_eq!(result.1, []);
    assert!(t.has("kept") && t.has("large"));
}

/// As after writing through a memory mapping: dates and sizes are the same.
#[test]
fn different_content_is_noticed_whatever_the_dates_say() {
    let t = Test::new();
    let size = 2_500_000;
    for at in [0, 1_048_575, 1_048_576, size - 1] {
        let mut content = vec![7u8; size];
        let kept = t.file("kept", &content);
        content[at] = 8;
        let copy = t.file("copy", &content);
        let group = EqualFiles {
            keep: vec![kept],
            remove: vec![copy],
        };
        assert_eq!(t.run(vec![group]), (vec![], because(&["copy"], CHANGED)));
        assert!(t.has("copy"));
    }
}

#[test]
fn what_has_changed_or_is_gone_stays() {
    let t = Test::new();
    let group = t.group(&["a", "new", "missing", "replaced", "folder"]);
    t.file("new", b"CONTENT");
    fs::remove_file(t.dir.join("missing")).unwrap();
    // The same content, but another file.
    t.file("x", b"content");
    fs::rename(t.dir.join("x"), t.dir.join("replaced")).unwrap();
    fs::remove_file(t.dir.join("folder")).unwrap();
    fs::create_dir(t.dir.join("folder")).unwrap();
    let (went, stayed) = t.run(vec![group]);
    assert_eq!(went, ["a"]);
    let names: Vec<&str> = stayed.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(names, ["new", "missing", "replaced", "folder"]);
    assert_eq!(stayed[0].1, CHANGED);
    assert!(t.has("new") && t.has("replaced") && t.has("folder"));
}

#[test]
fn nothing_goes_if_nothing_would_stay() {
    let t = Test::new();
    let nothing = || (vec![], because(&["a", "b"], NOTHING_STAYS));
    let group = t.group(&["a", "b"]);
    fs::remove_file(t.dir.join("kept")).unwrap();
    assert_eq!(t.run(vec![group]), nothing());

    let group = t.group(&["a", "b"]);
    t.file("kept", b"another");
    assert_eq!(t.run(vec![group]), nothing());

    let mut group = t.group(&["a", "b"]);
    group.keep.clear();
    assert_eq!(t.run(vec![group]), nothing());

    // One that is to go does not count as one that stays, under whatever name.
    let mut group = t.group(&["a", "b"]);
    group.keep = group.remove[1..].to_vec();
    assert_eq!(t.run(vec![group.clone()]), nothing());
    group.keep[0].path = t.dir.join("B");
    assert_eq!(t.run(vec![group]), nothing());

    // The second one that was to stay is still there.
    let mut group = t.group(&["a", "b"]);
    group.keep.push(t.file("kept 2", b"content"));
    fs::remove_file(t.dir.join("kept")).unwrap();
    assert_eq!(t.run(vec![group]).0, ["a", "b"]);
}

/// Through a link to the folder. The second time with a wrong identity, as some servers tell.
#[cfg(windows)]
#[test]
fn the_same_file_by_another_way_is_noticed() {
    let t = Test::new();
    let kept = t.file("kept", b"content");
    let link = t.dir.with_file_name("link");
    super::safety_tests::junction(&link, &t.dir);
    let mut again = compared(&link.join("kept"));
    let mut run = |id: u128| {
        again.id = id;
        t.run(vec![EqualFiles {
            keep: vec![kept.clone()],
            remove: vec![again.clone()],
        }])
    };
    assert_eq!(run(kept.id), (vec![], because(&["kept"], NOTHING_STAYS)));
    assert_eq!(run(kept.id ^ 1), (vec![], because(&["kept"], IN_USE)));
    assert!(t.has("kept"));
}

#[cfg(windows)]
#[test]
fn files_in_use_stay() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = Test::new();
    let group = t.group(&["a", "b"]);
    let open = |name: &str, share: u32| {
        let mut options = fs::OpenOptions::new();
        let options = options.read(true).share_mode(share);
        options.open(t.dir.join(name)).unwrap()
    };
    let used = open("a", 3);
    assert_eq!(
        t.run(vec![group]),
        (vec!["b".into()], because(&["a"], IN_USE))
    );
    drop(used);
    let group = t.group(&["a", "b"]);
    let _used = open("kept", 0);
    assert_eq!(
        t.run(vec![group]),
        (vec![], because(&["a", "b"], NOTHING_STAYS))
    );
}

#[test]
fn asks_once_more_right_before_a_file_goes() {
    let t = Test::new();
    // The others are not forgotten because of it.
    let (went, stayed) = t.run(vec![t.group(&["a", "late", "b"])]);
    assert_eq!(went, ["a"]);
    assert_eq!(stayed[0], ("late".into(), CHANGED.into()));
    assert!(t.has("late") && t.has("b"));

    let result = t.run(vec![t.group(&["a", "refused 1", "b", "refused 2", "c"])]);
    assert_eq!(result.0, ["a", "b", "c"]);
    assert_eq!(result.1, because(&["refused 1", "refused 2"], REFUSED));

    let result = t.run(vec![t.group(&["a", "vanish", "b"])]);
    assert_eq!(result.0, ["a", "b"]);
    assert_eq!(result.1, because(&["vanish"], GONE));
}

/// What Windows' engine is told right before it deletes something. It is not asked to do anything here.
#[cfg(windows)]
#[test]
fn windows_is_stopped_at_the_last_moment() {
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_PATH_NOT_FOUND_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
        TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    let t = Test::new();
    let [a, b] = ["a", "b"].map(|n| t.file(n, b"content"));
    let _com = Apartment::ole();
    let mut items = Items::default();
    let [item_a, item_b] = [&a, &b].map(|f| items.get(&f.path).unwrap());
    let shared = Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()));
    let job = Job::new(
        [(a.path.as_path(), &item_a), (b.path.as_path(), &item_b)],
        None,
    );
    shared.begin(job);
    let sink: IFileOperationProgressSink = sink::Sink::new(shared.clone()).into();
    let to_bin = TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32;
    // SAFETY: live items; the sink only looks at them.
    let ask = |flags: u32, item: &IShellItem| {
        unsafe { sink.PreDeleteItem(flags, item) }.map_err(|e| e.code())
    };

    // Everything else is as it was.
    assert_eq!(ask(0, &item_a), Ok(()));
    shared.only_recycle(true);
    assert_eq!(ask(0, &item_a), Err(COPYENGINE_E_RECYCLE_BIN_NOT_FOUND));
    assert_eq!(ask(to_bin, &item_a), Ok(()));

    let kept = t.file("kept", b"content");
    shared.expected.set(&[(&a, &kept)]);
    assert_eq!(ask(to_bin, &item_a), Ok(()));
    assert_eq!(shared.error_count(), 0);
    // Not one of those that are to go.
    let refused = Err(COPYENGINE_E_PATH_NOT_FOUND_SRC);
    assert_eq!(ask(to_bin, &item_b), refused);
    t.file("a", b"CONTENT");
    assert_eq!(ask(to_bin, &item_a), refused);
    // Windows passes the refusal on. It counts once.
    unsafe { sink.PostDeleteItem(to_bin, &item_a, COPYENGINE_E_PATH_NOT_FOUND_SRC, None) }.unwrap();
    let errors = shared.take_outcome().errors;
    let errors: Vec<_> = errors
        .iter()
        .map(|e| (&e.path, e.message.as_str()))
        .collect();
    assert_eq!(errors, [(&b.path, CHANGED), (&a.path, CHANGED)]);
}

/// During a pause, which may last for hours, the file is changed.
#[cfg(windows)]
#[test]
fn a_change_during_a_pause_is_noticed() {
    use windows::Win32::UI::Shell::{
        COPYENGINE_E_PATH_NOT_FOUND_SRC, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    let t = Test::new();
    let [a, kept] = ["a", "kept"].map(|n| t.file(n, b"content"));
    let _com = Apartment::ole();
    let item = Items::default().get(&a.path).unwrap();
    let control = Arc::new(fx_core::ops::OpControl::default());
    let shared = Arc::new(Shared::new(Arc::default(), control.clone(), quiet()));
    shared.begin(Job::new([(a.path.as_path(), &item)], None));
    shared.expected.set(&[(&a, &kept)]);
    control.set_paused(true);
    let path = a.path.clone();
    let other = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        fs::write(path, b"CONTENT").unwrap();
        control.set_paused(false);
    });
    let sink: IFileOperationProgressSink = sink::Sink::new(shared.clone()).into();
    // SAFETY: a live item; the sink only looks at it.
    let answer = unsafe { sink.PreDeleteItem(TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32, &item) };
    other.join().unwrap();
    let code = answer.map_err(|e| e.code());
    assert_eq!(code, Err(COPYENGINE_E_PATH_NOT_FOUND_SRC));
}

#[test]
fn the_one_that_stays_is_looked_at_again_as_well() {
    let t = Test::new();
    let [a, b, kept] = ["a", "b", "kept"].map(|n| t.file(n, b"content"));
    wait_for_clock();
    let expected = copies::Expected::default();
    assert_eq!(expected.allows(Some(&b.path)), Ok(()));
    expected.set(&[(&a, &kept)]);
    assert_eq!(expected.allows(Some(&a.path)), Ok(()));
    assert_eq!(expected.allows(Some(&b.path)), Err(CHANGED));
    assert_eq!(expected.allows(None), Err(CHANGED));
    t.file("kept", b"CONTENT");
    assert_eq!(expected.allows(Some(&a.path)), Err(NOTHING_STAYS));
    fs::remove_file(&kept.path).unwrap();
    assert_eq!(expected.allows(Some(&a.path)), Err(NOTHING_STAYS));
    // The same content under the same name, but it is another file.
    t.file("other", b"content");
    fs::rename(t.dir.join("other"), &kept.path).unwrap();
    assert_eq!(expected.allows(Some(&a.path)), Err(NOTHING_STAYS));
    t.file("a", b"CONTENT");
    assert_eq!(expected.allows(Some(&a.path)), Err(CHANGED));
}

#[cfg(not(windows))]
#[test]
fn copies_stay_if_the_last_one_is_lost_at_the_last_moment() {
    for trouble in ["rewrite", "remove"] {
        let t = Test::new();
        let (went, stayed) = t.run(vec![t.group(&["a", trouble, "b"])]);
        assert_eq!(went, ["a"]);
        assert_eq!(stayed, because(&[trouble, "b"], NOTHING_STAYS));
        assert!(t.has(trouble) && t.has("b"));
    }
}

#[test]
fn what_was_deleted_for_good_is_reported() {
    let t = Test::new();
    let outcome = t.outcome(vec![t.group(&["a", "forever", "b"])]);
    let forever = t.dir.join("forever");
    let errors: Vec<_> = (outcome.errors.iter())
        .map(|e| (&e.path, e.message.as_str()))
        .collect();
    assert_eq!(errors, [(&forever, FOREVER)]);
    // Undo has to know that it cannot bring this one back.
    let gone = OpRecord::DeletedForever { path: forever };
    assert!(outcome.records.len() == 3 && outcome.records.contains(&gone));
}

/// With Windows' engine: one of three is changed at the last moment.
#[cfg(windows)]
#[test]
#[ignore = "uses the user's Recycle Bin"]
fn the_real_recycle_bin() {
    super::tests::allow_windows();
    let t = Test::new();
    let group = t.group(&["a", "b", "c"]);
    let shared = Arc::new(Shared::new(Arc::default(), Arc::default(), quiet()));
    *shared.expected.hook.lock() = Some(Box::new(|path| {
        if path.ends_with("b") {
            fs::write(path, "CONTENT").unwrap();
        }
    }));
    let request = OpRequest::RecycleCopies(vec![group]);
    let outcome = outcome_of(&shared, || {
        Engine::new(shared.clone(), 0, false).run(request);
    });
    let left = ["a", "b", "c", "kept"].map(|n| t.has(n));
    let went = outcome.records.iter().filter_map(|r| match r {
        OpRecord::Recycled { original, physical } => Some((physical.clone(), original.clone())),
        _ => None,
    });
    let back = super::tests::run(OpRequest::Restore {
        items: went.collect(),
    });
    // Whatever has gone wrong, nothing of this may stay in there.
    let rest = super::tests::bin_items_of(&t.dir);
    let rescue = (rest.iter().enumerate()).map(|(i, p)| (p.clone(), t.dir.join(format!("r{i}"))));
    super::tests::run(OpRequest::Restore {
        items: rescue.collect(),
    });
    assert!(rest.is_empty(), "{outcome:?} {back:?}");
    assert_eq!(left, [false, true, false, true], "{outcome:?}");
    let errors: Vec<_> = (outcome.errors.iter())
        .map(|e| (&e.path, e.message.as_str()))
        .collect();
    assert_eq!(errors, [(&t.dir.join("b"), CHANGED)]);
    assert!(!outcome.aborted && back.errors.is_empty(), "{back:?}");
    let text = |n: &str| fs::read_to_string(t.dir.join(n)).unwrap();
    assert_eq!(
        ["a", "b", "c", "kept"].map(text),
        ["content", "CONTENT", "content", "content"]
    );
}

#[test]
fn stops_when_cancelled() {
    let t = Test::new();
    let outcome = t.outcome(vec![t.group(&["a", "cancel", "b"])]);
    assert!(outcome.aborted && outcome.errors.is_empty());
    assert_eq!(outcome.records.len(), 2);
    assert!(t.has("b") && t.has("kept"));
}

/// Groups and rounds overlap in every way.
#[test]
fn several_rounds() {
    let t = Test::new();
    let mut groups = Vec::new();
    let mut expected = Vec::new();
    for (g, count) in [1, ROUND_FILES, 3, 2 * ROUND_FILES + 5, 1]
        .into_iter()
        .enumerate()
    {
        let content = format!("group {g}");
        let names: Vec<String> = (0..count).map(|n| format!("{g}-{n:04}")).collect();
        let copy = |n: &String| t.file(n, content.as_bytes());
        groups.push(EqualFiles {
            keep: vec![t.file(&format!("kept {g}"), content.as_bytes())],
            remove: names.iter().map(copy).collect(),
        });
        expected.extend(names);
    }
    assert_eq!(t.run(groups), (expected, vec![]));
    assert_eq!(fs::read_dir(&t.dir).unwrap().count(), 5);
}

#[test]
#[ignore = "benchmark"]
fn bench_copies() {
    let t = Test::new();
    let content = vec![3u8; 64 * 1024];
    let groups: Vec<EqualFiles> = (0..4000)
        .map(|n| EqualFiles {
            keep: vec![t.file(&format!("{n}"), &content)],
            remove: vec![t.file(&format!("{n} copy"), &content)],
        })
        .collect();
    // As the search has done before. The first time takes long, as virus scanners look at new files then.
    for file in groups.iter().flat_map(|g| g.keep.iter().chain(&g.remove)) {
        assert_eq!(fs::read(&file.path).unwrap().len(), content.len());
    }
    let start = std::time::Instant::now();
    assert_eq!(t.run(groups).0.len(), 4000);
    println!(
        "4000 copies of 64 KB compared and moved: {:?}",
        start.elapsed()
    );
}
