use super::*;
use fx_core::ops::OpError;

fn recycled(paths: &[&Path]) -> OpOutcome {
    let record = |path: &&Path| OpRecord::Recycled {
        original: path.to_path_buf(),
        physical: PathBuf::new(),
    };
    OpOutcome {
        records: paths.iter().map(record).collect(),
        ..Default::default()
    }
}

fn finish(map: &mut DriveMap, ctx: &egui::Context) {
    let start = Instant::now();
    while map.scan.is_some() {
        map.pump(ctx);
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn temp() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a", "b", "c"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join(name).join("file"), "12345").unwrap();
    }
    dir
}

#[test]
fn starts_where_the_user_is() {
    let folder = PathBuf::from("place");
    let zip = folder.join("some.zip");
    let cases = [
        (Location::Folder(folder.clone()), Some(folder.clone())),
        (
            Location::Archive {
                zip,
                inner: "x".into(),
            },
            Some(folder),
        ),
        (Location::ThisPc, None),
        (Location::Home, None),
        (Location::RecycleBin, None),
    ];
    for (location, expected) in cases {
        assert_eq!(start_folder(&location), expected, "{location:?}");
    }
}

#[test]
fn what_is_deleted_during_a_scan_is_not_on_the_map() {
    let ctx = egui::Context::default();
    let dir = temp();
    let mut map = DriveMap::default();
    map.scan(&ctx, dir.path().to_path_buf());
    // The scan may have seen it already.
    map.op_finished(&recycled(&[&dir.path().join("a")]));
    finish(&mut map, &ctx);
    let usage = map.usage.as_ref().unwrap();
    assert_eq!(usage.find(&dir.path().join("a")), None);
    assert_eq!(usage.total(ROOT).bytes, 10);
}

#[test]
fn a_new_scan_of_the_same_folder_keeps_the_place() {
    let ctx = egui::Context::default();
    let dir = temp();
    let mut map = DriveMap::default();
    map.scan(&ctx, dir.path().to_path_buf());
    finish(&mut map, &ctx);
    let find = |map: &DriveMap, name: &str| {
        let usage = map.usage.as_ref().unwrap();
        usage.find(&dir.path().join(name)).unwrap()
    };
    let Item::Folder(b) = find(&map, "b") else {
        panic!();
    };
    map.view.show(map.usage.as_ref().unwrap(), b);
    map.view.selected = Some(find(&map, "b/file"));

    // Now "b" gets another number.
    for i in 0..20 {
        std::fs::create_dir(dir.path().join(format!("a{i}"))).unwrap();
    }
    map.scan(&ctx, dir.path().to_path_buf());
    assert!(map.usage.is_some(), "the old picture stays");
    finish(&mut map, &ctx);
    assert_eq!(Item::Folder(map.view.folder), find(&map, "b"));
    assert_eq!(map.view.selected, Some(find(&map, "b/file")));

    map.op_finished(&recycled(&[&dir.path().join("b")]));
    assert_eq!(map.view.folder, ROOT);
    assert_eq!(map.view.selected, None);

    // Another folder starts from nothing.
    map.scan(&ctx, dir.path().join("c"));
    assert!(map.usage.is_none());
}

#[test]
fn errors_are_shown_only_for_items_of_the_map() {
    let ctx = egui::Context::default();
    let dir = temp();
    let mut map = DriveMap::default();
    map.scan(&ctx, dir.path().to_path_buf());
    finish(&mut map, &ctx);
    let failed = |path: PathBuf| OpOutcome {
        errors: vec![OpError {
            path,
            message: "in use".into(),
        }],
        ..Default::default()
    };
    map.op_finished(&failed("elsewhere".into()));
    assert_eq!(map.problem, None);
    map.op_finished(&failed(dir.path().join("a")));
    assert_eq!(map.problem.as_deref(), Some("a: in use"));
}
