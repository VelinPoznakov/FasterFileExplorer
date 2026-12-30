//! cargo test --release -p fx_shell -- --ignored --nocapture --test-threads 1 speed_tests
use super::tests::{run, temp};
use super::*;
use std::fs;
use std::time::Instant;

fn many(dir: &Path, count: usize) {
    fs::create_dir_all(dir).unwrap();
    for i in 0..count {
        fs::write(
            dir.join(format!("{i}.txt")),
            vec![i as u8; 500 + (i * 37) % 20_000],
        )
        .unwrap();
    }
}

fn children(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

fn timed(req: OpRequest) -> f64 {
    timed_on(req, false)
}

/// `other_volume`: moves are done as if to another drive.
fn timed_on(req: OpRequest, other_volume: bool) -> f64 {
    let start = Instant::now();
    let handle = start_engine(req, 0, super::tests::quiet(), other_volume);
    let out = handle.outcome.recv().unwrap();
    assert!(out.errors.is_empty() && !out.aborted, "{out:?}");
    start.elapsed().as_secs_f64()
}

fn report(what: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    let all: Vec<_> = times.iter().map(|t| format!("{t:.3}")).collect();
    println!(
        "{what:28} median {:.3} s   {}",
        times[times.len() / 2],
        all.join(" ")
    );
}

#[test]
#[ignore = "measurement, takes minutes"]
fn speed() {
    let (_t, d) = temp();
    let source = d.join("many");
    many(&source, 5000);
    for i in 0..100 {
        many(&d.join(format!("tree/{}/{i}", i % 10)), 50);
    }
    let data: Vec<u8> = (0..64u32 << 20)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    let mut large = fs::File::create(d.join("large.bin")).unwrap();
    for _ in 0..16 {
        std::io::Write::write_all(&mut large, &data).unwrap();
    }
    drop(large);
    let dest = d.join("dest");
    let copy = |sources| OpRequest::Copy {
        sources,
        dest_dir: dest.clone(),
        keep_both: false,
    };
    let delete = |path: &Path| OpRequest::Delete {
        paths: vec![path.into()],
        permanent: true,
    };
    let mut times: Vec<(&str, Vec<f64>)> = Vec::new();
    let mut add = |what, time| match times.iter_mut().find(|t| t.0 == what) {
        Some(t) => t.1.push(time),
        None => times.push((what, vec![time])),
    };
    for _ in 0..5 {
        fs::create_dir(&dest).unwrap();
        add("copy 5000 files", timed(copy(children(&source))));
        add("move 5000 files", {
            fs::create_dir(d.join("moved")).unwrap();
            timed(OpRequest::Move {
                sources: children(&dest),
                dest_dir: d.join("moved"),
                keep_both: false,
            })
        });
        add("delete folder of 5000", timed(delete(&d.join("moved"))));
        add("copy folder of 5000", timed(copy(vec![source.clone()])));
        add(
            "copy tree of 5000 in 100",
            timed(copy(vec![d.join("tree")])),
        );
        add("copy 1 GB file", timed(copy(vec![d.join("large.bin")])));
        add("copy 1 small file", timed(copy(vec![source.join("7.txt")])));
        timed(delete(&dest));
    }
    for (what, times) in times {
        report(what, times);
    }
}

/// Leaves nothing behind: everything is restored from the Recycle Bin again.
#[test]
#[ignore = "measurement, uses the user's Recycle Bin"]
fn recycling_speed() {
    super::tests::allow_windows();
    let (_t, d) = temp();
    many(&d.join("many"), 300);
    let files = children(&d.join("many"));
    let start = Instant::now();
    let out = run(OpRequest::Delete {
        paths: files,
        permanent: false,
    });
    println!("300 files recycled in {:?}", start.elapsed());
    let items: Vec<_> = out
        .records
        .iter()
        .filter_map(|r| match r {
            OpRecord::Recycled { original, physical } => Some((physical.clone(), original.clone())),
            _ => None,
        })
        .collect();
    let start = Instant::now();
    let restored = run(OpRequest::Restore {
        items: items.clone(),
    });
    println!("and restored in {:?}", start.elapsed());
    assert!(out.errors.is_empty() && items.len() == 300, "{out:?}");
    assert!(
        restored.errors.is_empty() && restored.records.len() == 300,
        "{restored:?}"
    );
    assert!(super::tests::bin_items_of(&d).is_empty());
}

/// One measurement, for comparing two builds in turn: `FX_SPEED` = what, `FX_SPEED_DIR` = folder with the test files,
/// which are created if missing and stay for the next time.
#[test]
#[ignore = "measurement"]
fn one_measurement() {
    let (Ok(what), Some(d)) = (std::env::var("FX_SPEED"), std::env::var_os("FX_SPEED_DIR")) else {
        return;
    };
    let d = PathBuf::from(d);
    let (source, tree, big, work) = (
        d.join("many"),
        d.join("tree"),
        d.join("big.bin"),
        d.join("work"),
    );
    if !source.exists() {
        many(&source, 5000);
        for i in 0..100 {
            many(&tree.join(format!("{}/{i}", i % 10)), 50);
        }
        let data: Vec<u8> = (0..64u32 << 20)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let mut file = fs::File::create(&big).unwrap();
        for _ in 0..32 {
            std::io::Write::write_all(&mut file, &data).unwrap();
        }
    }
    let _ = fs::remove_dir_all(&work);
    let (from, to) = (work.join("from"), work.join("to"));
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    let copy = |sources, dest_dir: &Path| OpRequest::Copy {
        sources,
        dest_dir: dest_dir.into(),
        keep_both: false,
    };
    // Fewer files allow for more rounds.
    let count = std::env::var("FX_SPEED_COUNT")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(5000);
    let some = |dir: &Path| children(dir).into_iter().take(count).collect::<Vec<_>>();
    let request = match what.as_str() {
        "copy" => copy(some(&source), &to),
        "copy-strict" => {
            // Files may be created there but not deleted.
            let args = [to.to_str().unwrap(), "/deny", "*S-1-1-0:(OI)(CI)(DE,DC)"];
            assert!(super::fidelity::tool("icacls", &args));
            copy(some(&source), &to)
        }
        "copy-tree" => copy(vec![tree.clone()], &to),
        "big" => copy(vec![big], &to),
        "small" => copy(vec![source.join("7.txt")], &to),
        "delete" => {
            timed(copy(vec![tree.clone()], &from));
            OpRequest::Delete {
                paths: vec![from.join("tree")],
                permanent: true,
            }
        }
        _ => {
            timed(copy(some(&source), &from));
            if what == "move-rights" {
                let args = [to.to_str().unwrap(), "/grant", "*S-1-5-11:(OI)(CI)(M)"];
                assert!(super::fidelity::tool("icacls", &args));
            }
            OpRequest::Move {
                sources: children(&from),
                dest_dir: to.clone(),
                keep_both: false,
            }
        }
    };
    let time = if what == "bare" {
        let sources = children(&from);
        let start = Instant::now();
        for path in &sources {
            fs::rename(path, to.join(path.file_name().unwrap())).unwrap();
        }
        start.elapsed().as_secs_f64()
    } else {
        timed_on(request, what == "move-far")
    };
    if what == "copy-strict" {
        let args = [to.to_str().unwrap(), "/reset", "/T", "/C", "/Q"];
        assert!(super::fidelity::tool("icacls", &args));
    }
    fs::remove_dir_all(&work).unwrap();
    println!("RESULT {what} {:.1}", time * 1000.0);
}
