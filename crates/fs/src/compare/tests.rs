use super::*;
use crate::testing::junction;
use fx_core::compare::Group;
use std::fs::{self, File};
use std::time::{Duration, SystemTime};

struct Two {
    _dir: tempfile::TempDir,
    left: PathBuf,
    right: PathBuf,
}

impl Two {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        fs::create_dir(&left).unwrap();
        fs::create_dir(&right).unwrap();
        Self {
            _dir: dir,
            left,
            right,
        }
    }
    /// `age`: in seconds.
    fn write(&self, side: Side, name: &str, text: &str, age: u64) {
        let root = match side {
            Side::Left => &self.left,
            Side::Right => &self.right,
        };
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 - age);
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
    }
    fn both(&self, name: &str, left: (&str, u64), right: (&str, u64)) {
        self.write(Side::Left, name, left.0, left.1);
        self.write(Side::Right, name, right.0, right.1);
    }
    fn compare(&self, contents: bool) -> Comparison {
        let progress = Progress::default();
        let cancel = CancelToken::new();
        let clock = Clock::default();
        compare(&self.left, &self.right, clock, contents, &progress, &cancel).unwrap()
    }
}

/// `path: state` of every row.
fn rows(all: &Comparison) -> Vec<String> {
    let row = |&n: &u32| {
        let path = all.relative(n, Side::Left).display().to_string();
        format!("{}: {:?}", path.replace('\\', "/"), all.get(n).state)
    };
    all.rows().iter().map(row).collect()
}

#[test]
fn all_kinds_of_differences() {
    let two = Two::new();
    two.both("same", ("abc", 5), ("abc", 5));
    two.both("sub/newer left", ("abc", 1), ("abc", 5));
    two.both("sub/newer right", ("abc", 5), ("abcd", 1));
    two.both("sub/size", ("abc", 5), ("abcd", 5));
    two.write(Side::Left, "only/deep/er/file", "12345", 5);
    fs::create_dir_all(two.left.join("only/empty")).unwrap();
    two.write(Side::Right, "right.txt", "1", 5);
    two.write(Side::Left, "clash", "1", 5);
    two.write(Side::Right, "clash/file", "1", 5);
    two.write(Side::Left, "Letters.TXT", "1", 5);
    two.write(Side::Right, "letters.txt", "1", 5);
    // Belongs to the drive.
    two.write(Side::Right, "$RECYCLE.BIN/file", "1", 5);
    let all = two.compare(false);
    assert_eq!(
        rows(&all),
        [
            "clash: Clash",
            "Letters.TXT: Same",
            "only: OnlyLeft",
            "right.txt: OnlyRight",
            "same: Same",
            "sub/newer left: Different(Left)",
            "sub/newer right: Different(Right)",
            "sub/size: Different(Neither)",
        ]
    );
    let only = all.amount(Group::OnlyLeft);
    assert_eq!((only.files, only.folders, only.bytes), (1, 4, 5));
}

#[test]
fn contents_decide_when_they_are_read() {
    let two = Two::new();
    let long = "x".repeat(BUFFER + 10);
    let other = format!("{}y", "x".repeat(BUFFER + 9));
    two.both("date", (&long, 1), (&long, 9));
    two.both("late", (&long, 5), (&other, 5));
    two.both("late and newer", (&long, 1), (&other, 5));
    two.both("empty", ("", 1), ("", 5));
    two.both("size", ("1", 5), ("12", 5));
    assert_eq!(
        rows(&two.compare(false)),
        [
            "date: Different(Left)",
            "empty: Different(Left)",
            "late: Same",
            "late and newer: Different(Left)",
            "size: Different(Neither)",
        ]
    );
    assert_eq!(
        rows(&two.compare(true)),
        [
            "date: Same",
            "empty: Same",
            "late: Different(Neither)",
            "late and newer: Different(Left)",
            "size: Different(Neither)",
        ]
    );
}

#[test]
fn links_are_reported_and_not_followed() {
    let two = Two::new();
    two.write(Side::Left, "real/file", "1", 5);
    junction(&two.left.join("link"), &two.left.join("real"));
    junction(&two.left.join("real/loop"), &two.left);
    two.write(Side::Right, "link/file", "1", 5);
    let all = two.compare(true);
    assert_eq!(
        rows(&all),
        [
            "link: Unknown(Link)",
            "real: OnlyLeft",
            "real/loop: Unknown(Link)",
        ]
    );
    let real = all.rows()[1];
    assert!(all.is_partial(real) && all.contents(real).files == 1);
}

/// Takes away the right to read a folder, for as long as it exists.
struct Locked(PathBuf);

impl Locked {
    fn new(path: PathBuf) -> Self {
        Self::set(&path, true);
        Self(path)
    }
    #[cfg(windows)]
    fn set(path: &Path, lock: bool) {
        let change = if lock {
            ["/deny", "*S-1-1-0:(RD)"]
        } else {
            ["/remove:d", "*S-1-1-0"]
        };
        let mut command = std::process::Command::new("icacls");
        let output = command.arg(path).args(change).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    #[cfg(not(windows))]
    fn set(path: &Path, lock: bool) {
        use std::os::unix::fs::PermissionsExt;
        let mode = if lock { 0o300 } else { 0o700 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        Self::set(&self.0, false);
    }
}

#[test]
fn an_unreadable_folder_is_not_an_empty_one() {
    let two = Two::new();
    two.both("shared/file", ("1", 5), ("1", 5));
    two.write(Side::Left, "shared/more", "1", 5);
    two.write(Side::Left, "only/locked/file", "1", 5);
    let locks = [
        Locked::new(two.right.join("shared")),
        Locked::new(two.left.join("only/locked")),
    ];
    let all = two.compare(false);
    assert_eq!(
        rows(&all),
        [
            "only: OnlyLeft",
            "only/locked: Unknown(Unreadable)",
            "shared: Unknown(Unreadable)",
        ]
    );
    assert!(all.is_partial(all.rows()[0]));
    drop(locks);

    let _lock = Locked::new(two.right.clone());
    let (progress, cancel) = (Progress::default(), CancelToken::new());
    let clock = Clock::default();
    let result = compare(&two.left, &two.right, clock, false, &progress, &cancel);
    assert!(
        matches!(result, Err(Refusal::Unreadable(Side::Right, _))),
        "{result:?}"
    );
}

#[test]
fn a_locked_file_is_not_a_different_one() {
    let two = Two::new();
    two.both("file", ("123", 5), ("123", 5));
    #[cfg(windows)]
    let _open = {
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = File::options();
        let options = options.read(true).share_mode(0);
        options.open(two.left.join("file")).unwrap()
    };
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let none = fs::Permissions::from_mode(0o000);
        fs::set_permissions(two.left.join("file"), none).unwrap();
    }
    assert_eq!(rows(&two.compare(true)), ["file: Unknown(Unreadable)"]);
}

#[test]
fn refuses_the_same_folder_and_one_inside_the_other() {
    let two = Two::new();
    let inner = two.left.join("inner");
    fs::create_dir(&inner).unwrap();
    let link = two.right.join("link");
    junction(&link, &inner);
    let file = two.right.join("file");
    fs::write(&file, "1").unwrap();
    let refusal = |left: &Path, right: &Path| {
        let (progress, cancel) = (Progress::default(), CancelToken::new());
        let result = compare(left, right, Clock::default(), false, &progress, &cancel);
        result.unwrap_err()
    };
    assert!(matches!(refusal(&two.left, &two.left), Refusal::Same));
    assert!(matches!(refusal(&inner, &link), Refusal::Same));
    assert!(matches!(
        refusal(&two.left, &link),
        Refusal::Inside(Side::Right)
    ));
    assert!(matches!(
        refusal(&inner, &two.left),
        Refusal::Inside(Side::Left)
    ));
    assert!(matches!(
        refusal(&two.left, &two.right.join("nothing")),
        Refusal::Unreadable(Side::Right, _)
    ));
    assert!(matches!(
        refusal(&file, &two.left),
        Refusal::Unreadable(Side::Left, _)
    ));
}

#[test]
fn stops_when_told_to() {
    let two = Two::new();
    two.both("file", ("1", 5), ("1", 5));
    let (progress, cancel) = (Progress::default(), CancelToken::new());
    cancel.cancel();
    let clock = Clock::default();
    let result = compare(&two.left, &two.right, clock, true, &progress, &cancel);
    assert!(matches!(result, Err(Refusal::Cancelled)), "{result:?}");
}

#[test]
fn many_folders() {
    let two = Two::new();
    for n in 0..60 {
        for m in 0..5 {
            two.both(&format!("f{n}/{m}"), ("1", 5), ("1", 5));
        }
        two.write(Side::Left, &format!("f{n}/new/file"), "1", 5);
    }
    let all = two.compare(true);
    assert_eq!(all.amount(Group::Same).files, 300);
    assert_eq!(all.amount(Group::OnlyLeft).rows, 60);
    assert_eq!(all.rows().len(), 360);
    let first = all.get(all.rows()[0]).state;
    assert_eq!(first, State::Same);
}

/// Through a link as an example of a path that does not show it.
#[test]
fn folders_are_recognised_by_more_than_their_paths() {
    let two = Two::new();
    fs::create_dir_all(two.left.join("a/b")).unwrap();
    let link = two.right.join("link");
    junction(&link, &two.left.join("a"));
    assert!(is_known_to_be_in(&link.join("b"), &two.left.join("a")));
    assert!(is_known_to_be_in(&two.left.join("a/b"), &link));
    assert!(is_known_to_be_in(&link, &two.left.join("a")));
    assert!(!is_known_to_be_in(&two.left.join("a"), &link.join("b")));
    assert!(!is_known_to_be_in(&two.left, &two.right));
}

/// The clone of a drive has the same numbers.
#[cfg(windows)]
#[test]
fn identities_are_only_used_over_the_network() {
    let tells = |a: &str, b: &str| identities_tell(Path::new(a), Path::new(b));
    assert!(!tells(r"\\?\C:\data", r"\\?\C:\copy"));
    assert!(!tells(r"C:\data", r"\\?\Volume{12-ab}\data"));
    assert!(tells(r"\\?\UNC\pc\share\data", r"\\?\C:\data"));
    assert!(tells(r"C:\data", r"\\pc\share"));
}

#[test]
fn marks_that_were_left_behind_are_not_compared() {
    let two = Two::new();
    let name = "~copy-000000ab-1234-000001dc00000000-1.tmp";
    fs::write(two.left.join(name), "").unwrap();
    fs::write(two.right.join(".~compare-00112233aabbccdd-0.tmp"), "").unwrap();
    // This may be what is left of something.
    fs::write(two.right.join(name), "text").unwrap();
    let all = two.compare(false);
    assert_eq!(all.rows().len(), 1);
    assert_eq!(all.get(all.rows()[0]).state, State::OnlyRight);
}
