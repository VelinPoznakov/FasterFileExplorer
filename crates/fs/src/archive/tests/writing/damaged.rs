//! Archives with bytes changed at random: whatever is in them, reading must neither crash nor hang, and nothing may be
//! written outside of the chosen folder.
use super::*;
use std::time::Instant;

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % sides.max(1)
    }
    /// Mostly the headers at the start and the directory at the end, where the damage matters.
    fn place(&mut self, len: usize) -> usize {
        match self.roll(4) {
            0 => self.roll(len),
            1 => self.roll(len.min(80)),
            _ => len - 1 - self.roll(len.min(400)),
        }
    }
    fn damage(&mut self, data: &mut Vec<u8>) {
        for _ in 0..=self.roll(5) {
            if data.is_empty() {
                return;
            }
            let at = self.place(data.len());
            match self.roll(9) {
                0..=2 => data[at] = self.roll(256) as u8,
                3 => data[at] ^= 1 << self.roll(8),
                4 | 5 => {
                    let extreme = [0u32, 1, 0xFFFF, 0x7FFF_FFFF, 0xFFFF_FFFE, u32::MAX];
                    let value = extreme[self.roll(extreme.len())].to_le_bytes();
                    let size = [2, 4][self.roll(2)].min(data.len() - at);
                    data[at..at + size].copy_from_slice(&value[..size]);
                }
                6 => data.truncate(at),
                7 => {
                    let end = (at + self.roll(60)).min(data.len());
                    data.drain(at..end);
                }
                _ => {
                    let part = data[at..(at + self.roll(200)).min(data.len())].to_vec();
                    let to = self.roll(data.len());
                    data.splice(to..to, part);
                }
            }
        }
    }
}

fn read_everything(zip: &Path, inner: &str, left: &mut usize) {
    let Ok(entries) = list(zip, inner) else {
        return;
    };
    for e in entries {
        *left = left.saturating_sub(1);
        if e.is_dir() && *left > 0 {
            let below = format!("{inner}/{}", e.name);
            read_everything(zip, below.trim_start_matches('/'), left);
        }
    }
}

#[test]
fn damaged_archives_do_no_harm() {
    let text = "some text that packs well ".repeat(300);
    let good = [
        zip_bytes(&[
            ("a.txt", b"hello"),
            ("dir/b.txt", text.as_bytes()),
            ("dir/empty/", b""),
            ("Снимка.txt", b"x"),
        ]),
        zip_bytes(&[
            ("../up.txt", b"1"),
            ("C:/abs.txt", b"2"),
            ("a/../../b", b"3"),
            ("nul", b"4"),
            ("x:y", b"5"),
            ("same", b"6"),
            ("SAME", b"7"),
            ("same/below", b"8"),
        ]),
        zip_bytes(&[]),
    ];
    do_no_harm(&good, |_, _| {});
}

/// Every file that was planned is there or has an error.
fn nothing_is_missing(zip: &Path, dest: &Path, outcome: &OpOutcome, seed: usize) {
    let failed = |path: &Path| outcome.errors.iter().any(|e| e.path == path);
    let only_a_notice = |message: &str| message.contains("several items of the same name");
    let gave_up =
        |e: &fx_core::ops::OpError| e.path == dest || e.path == zip && !only_a_notice(&e.message);
    if outcome.errors.iter().any(gave_up) {
        return;
    }
    let index = index::open(zip).unwrap();
    let in_any_order = matches!(index.content, index::Content::Zip(_));
    let plan = plan::plan(
        &index.items,
        None,
        Default::default(),
        in_any_order,
        &|| false,
    );
    let there = |path: &Path| crate::list::stat(path).is_ok();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in &plan.dirs {
        let parent = dir.parent.map_or(dest, |p| &dirs[p]);
        let path = parent.join(&dir.name);
        assert!(
            there(&path) || !there(parent) || failed(&zip.join(extract::shown(&dir.name))),
            "seed {seed}: {path:?} is missing"
        );
        dirs.push(path);
    }
    for file in &plan.files {
        let parent = file.parent.map_or(dest, |p| &dirs[p]);
        let path = parent.join(&file.name);
        let name = &index.items[file.item].name;
        assert!(
            there(&path) || !there(parent) || failed(&zip.join(extract::shown(name))),
            "seed {seed}: {path:?} is missing"
        );
    }
}

/// `FX_ROUNDS` = how many files, `FX_SEED` = where to begin. `finish` gets the damaged archives and something random.
pub(super) fn do_no_harm(good: &[Vec<u8>], finish: impl Fn(&mut Vec<u8>, usize)) {
    let number = |name: &str, usual: usize| {
        let set = std::env::var(name).ok();
        set.and_then(|v| v.parse().ok()).unwrap_or(usual)
    };
    let first = number("FX_SEED", 1);
    let (mut slowest, mut opened) = ((Duration::ZERO, 0), 0);
    for seed in first..first + number("FX_ROUNDS", 150) {
        let mut dice = Dice((seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut data = good[dice.roll(good.len())].clone();
        dice.damage(&mut data);
        finish(&mut data, dice.roll(1000));
        let t = tempfile::tempdir().unwrap();
        let zip = t.path().join("bad.zip");
        fs::write(&zip, &data).unwrap();
        let cage = t.path().join("cage");
        let dest = cage.join("deep").join("dest");
        fs::create_dir_all(&dest).unwrap();
        fs::write(cage.join("mine.txt"), "mine").unwrap();
        let begin = Instant::now();
        read_everything(&zip, "", &mut 1000);
        let outcome = extract(&zip, &dest, None);
        let took = begin.elapsed();
        slowest = slowest.max((took, seed));
        opened += usize::from(!outcome.records.is_empty());
        assert!(took < Duration::from_secs(10), "seed {seed}: {took:?}");
        let crashed = |e: &fx_core::ops::OpError| e.message.starts_with("Internal error");
        assert!(
            !outcome.errors.iter().any(crashed),
            "seed {seed}: {outcome:?}"
        );
        let outside: Vec<String> = keys(&cage)
            .into_iter()
            .filter(|k| !k.starts_with("deep/dest"))
            .collect();
        assert_eq!(outside, ["deep", "mine.txt"], "seed {seed}");
        assert_eq!(fs::read(cage.join("mine.txt")).unwrap(), b"mine");
        assert_eq!(
            keys(t.path()).iter().filter(|k| !k.contains('/')).count(),
            2
        );
        for path in created(&outcome) {
            assert!(path.starts_with(&dest), "seed {seed}: {path:?}");
            let there = crate::list::stat(&path);
            assert!(there.is_ok(), "seed {seed}: {path:?} is not there");
        }
        assert_eq!(fs::read(&zip).unwrap(), data, "seed {seed}");
        nothing_is_missing(&zip, &dest, &outcome, seed);
    }
    println!("slowest: {slowest:?}; something came out of {opened}");
}
