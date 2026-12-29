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
    let start = Instant::now();
    let out = run(req);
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
