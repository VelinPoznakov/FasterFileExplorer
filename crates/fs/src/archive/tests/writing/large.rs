//! Files that several threads compress together.
use super::*;

const MB: usize = 1 << 20;

fn text(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 100);
    let mut i = 0u64;
    while out.len() < len {
        i += 1;
        let line = format!(
            "{i}: ред {} от {}\n",
            i.wrapping_mul(0x9E37_79B9) % 9973,
            i % 7
        );
        out.extend_from_slice(line.as_bytes());
    }
    out.truncate(len);
    out
}

/// Text, noise and zeros in turn, so that they change within the blocks.
fn mixture(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + MB);
    let (text, noise) = (text(700_001), noise(300_007));
    while out.len() < len {
        out.extend_from_slice(&text);
        out.extend_from_slice(&noise);
        out.resize(out.len() + 150_000, 0);
    }
    out.truncate(len);
    out
}

/// Read by the library, with everything it can check.
fn validate(zip: &Path) {
    let mut archive = zip::ZipArchive::new(File::open(zip).unwrap()).unwrap();
    archive.validate_header_consistency().unwrap();
}

/// Folder with files of all kinds around the sizes that matter.
fn fill_folder(src: &Path) {
    for dir in ["Папка с файлове/празна", "small"] {
        fs::create_dir_all(src.join(dir)).unwrap();
    }
    for i in 0..40 {
        fs::write(src.join(format!("small/{i}.txt")), text(i * 997)).unwrap();
    }
    type Make = fn(usize) -> Vec<u8>;
    let kinds: [(&str, Make); 4] = [
        ("нули.bin", |len| vec![0; len]),
        ("шум", noise),
        ("текст.txt", text),
        ("смес.dat", mixture),
    ];
    for (name, make) in kinds {
        let data = make(6 * MB + 1);
        for len in [
            4 * MB - 1,
            4 * MB,
            4 * MB + 1,
            5 * MB - 1,
            5 * MB,
            5 * MB + 1,
            6 * MB + 1,
        ] {
            let path = src.join(format!("Папка с файлове/{len} {name}"));
            fs::write(path, &data[..len]).unwrap();
        }
    }
    fs::write(src.join("филм.mp4"), mixture(9 * MB + 5)).unwrap();
    fs::write(src.join("long.log"), text(35 * MB + 17)).unwrap();
}

#[test]
fn round_trip_of_all_kinds() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fill_folder(&src);
    let zip = t.path().join("a.zip");
    let out = compress(std::slice::from_ref(&src), &zip);
    assert!(out.errors.is_empty() && !out.aborted, "{out:?}");
    validate(&zip);
    let mut archive = zip::ZipArchive::new(File::open(&zip).unwrap()).unwrap();
    for (name, method, most) in [
        ("src/филм.mp4", CompressionMethod::Stored, 9 * MB + 5),
        ("src/long.log", CompressionMethod::Deflated, 15 * MB),
        (
            "src/Папка с файлове/5242880 нули.bin",
            CompressionMethod::Deflated,
            20_000,
        ),
        (
            "src/Папка с файлове/5242880 шум",
            CompressionMethod::Deflated,
            5 * MB + 5_000,
        ),
    ] {
        let entry = archive.by_name(name).unwrap();
        assert_eq!(entry.compression(), method, "{name}");
        let size = entry.compressed_size();
        assert!(size <= most as u64, "{name}: {size}");
    }
    let dest = t.path().join("dest");
    let out = extract(&zip, &dest, None);
    assert!(out.errors.is_empty(), "{out:?}");
    assert!(tree(&dest.join("src")) == tree(&src));
}

#[test]
fn cancelled_anywhere() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    for i in 0..6 {
        fs::write(src.join(format!("{i}")), mixture(5 * MB + i * 700_000)).unwrap();
    }
    let zip = t.path().join("a.zip");
    let before = keys(t.path());
    for calls in 1..12 {
        let handle = Arc::new(std::sync::OnceLock::<Arc<fx_core::ops::OpControl>>::new());
        let (control, seen) = (handle.clone(), AtomicUsize::new(0));
        let wake: Wake = Arc::new(move || {
            // Makes the next report due at once.
            std::thread::sleep(Duration::from_millis(35));
            if seen.fetch_add(1, Ordering::Relaxed) == calls {
                control.wait().cancel();
            }
        });
        let running = start_compress(vec![src.clone()], zip.clone(), wake);
        assert!(handle.set(running.control.clone()).is_ok());
        let out = finish(&running);
        assert!(
            out.aborted && out.records.is_empty() && out.errors.is_empty(),
            "{calls}: {out:?}"
        );
        assert_eq!(keys(t.path()), before, "{calls}");
    }
}

#[test]
fn ends_even_if_every_thread_crashes() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join("big"), noise(60 * MB)).unwrap();
    let calls = AtomicUsize::new(0);
    let wake: Wake = Arc::new(move || {
        std::thread::sleep(Duration::from_millis(35));
        if calls.fetch_add(1, Ordering::Relaxed) > 0 {
            panic!("expected by the test");
        }
    });
    let sources = vec![t.path().join("big")];
    let out = finish(&start_compress(sources, t.path().join("a.zip"), wake));
    assert_eq!((out.records.len(), out.errors.len()), (0, 1), "{out:?}");
    assert_eq!(keys(t.path()), ["big"]);
}

/// Files that cannot be added are left out, wherever they are among the others.
#[test]
fn others_are_not_affected() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    for i in 0..5 {
        fs::write(src.join(format!("{i}")), mixture(5 * MB + i * 700_000)).unwrap();
    }
    for i in 0..5 {
        let path = src.join(format!("{i}"));
        let old = fs::read(&path).unwrap();
        let zip = t.path().join(format!("{i}.zip"));
        // The third call after the total is known: some file is in progress.
        let calls = AtomicUsize::new(0);
        let changed = path.clone();
        let wake: Wake = Arc::new(move || {
            std::thread::sleep(Duration::from_millis(35));
            if calls.fetch_add(1, Ordering::Relaxed) == i * 5 + 2 {
                let file = fs::OpenOptions::new().write(true).open(&changed).unwrap();
                file.set_len(4_500_000).unwrap();
            }
        });
        let out = finish(&start_compress(vec![src.clone()], zip.clone(), wake));
        validate(&zip);
        let dest = t.path().join(format!("dest {i}"));
        assert!(extract(&zip, &dest, None).errors.is_empty());
        let there = tree(&dest.join("src"));
        // Reported and left out, or read completely before or after the change.
        assert!(out.errors.iter().all(|e| e.path == path), "{out:?}");
        assert_eq!(there.len() + out.errors.len(), 5, "{out:?}");
        for (name, content) in there {
            let content = content.unwrap();
            let now = fs::read(src.join(&name)).unwrap();
            assert!(content == now || name == format!("{i}") && content == old);
        }
        fs::write(&path, old).unwrap();
    }
}

#[cfg(windows)]
fn run(program: &str, args: &[&std::ffi::OsStr]) {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{program}: {out:?}");
}

#[cfg(windows)]
#[test]
#[ignore = "slow: uses PowerShell and tar"]
fn other_programs_can_read_it() {
    let t = tempfile::tempdir().unwrap();
    let (src, plain) = (t.path().join("src"), t.path().join("plain"));
    fill_folder(&src);
    // The tar of Windows cannot read Cyrillic names on every computer.
    fs::create_dir(&plain).unwrap();
    for (i, content) in tree(&src).into_values().flatten().enumerate() {
        fs::write(plain.join(format!("{i}")), content).unwrap();
    }
    let (zip, plain_zip) = (t.path().join("a.zip"), t.path().join("b.zip"));
    for (from, to) in [(&src, &zip), (&plain, &plain_zip)] {
        assert!(compress(std::slice::from_ref(from), to).errors.is_empty());
    }
    let dest = t.path().join("dest");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Expand-Archive -LiteralPath '{}' -DestinationPath '{}'",
        zip.display(),
        dest.display()
    );
    run(
        "powershell.exe",
        &["-NoProfile", "-Command", &script].map(std::ffi::OsStr::new),
    );
    assert!(tree(&dest.join("src")) == tree(&src), "Expand-Archive");
    // From a pipe it goes only by what is written in front of the files, not by the directory at the end.
    for piped in [false, true] {
        fs::remove_dir_all(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
        let from = if piped { Path::new("-") } else { &plain_zip };
        let out = std::process::Command::new("C:/Windows/System32/tar.exe")
            .arg("-xf")
            .arg(from)
            .arg("-C")
            .arg(&dest)
            .stdin(File::open(&plain_zip).unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(tree(&dest.join("plain")) == tree(&plain), "tar {piped}");
    }
}

/// More than 2 GB, where the 64-bit format begins, and more than 4 GB, where nothing else is possible; also in the archive.
#[test]
#[ignore = "slow: needs 25 GB"]
fn huge_files() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("src");
    fs::create_dir(&src).unwrap();
    let part = mixture(64 * MB);
    for (name, times, more) in [
        ("two.dat", 33, 1),
        ("four.dat", 64, 0),
        ("five.dat", 80, 12_345),
        ("four.mp4", 65, 7),
        ("last.dat", 1, 3),
    ] {
        let mut file = File::create(src.join(name)).unwrap();
        for _ in 0..times {
            file.write_all(&part).unwrap();
        }
        file.write_all(&part[..more]).unwrap();
    }
    let zip = t.path().join("a.zip");
    let handle = start_compress(vec![src.clone()], zip.clone(), no_wake());
    let out = handle.outcome.recv().unwrap();
    assert!(out.errors.is_empty(), "{out:?}");
    validate(&zip);
    let same = |dest: &Path| {
        for name in keys_only(&src) {
            let mut files =
                [&src, dest].map(|d| std::io::BufReader::new(File::open(d.join(&name)).unwrap()));
            let mut buffers = [vec![0; MB], vec![0; MB]];
            loop {
                let mut len = [0; 2];
                for i in 0..2 {
                    len[i] = output::fill(&mut files[i], &mut buffers[i]).unwrap();
                }
                assert!(len[0] == len[1] && buffers[0][..len[0]] == buffers[1][..len[1]]);
                if len[0] == 0 {
                    break;
                }
            }
        }
    };
    let dest = t.path().join("dest");
    let handle = start_extract(zip.clone(), dest.clone(), None, no_wake());
    let out = handle.outcome.recv().unwrap();
    assert!(out.errors.is_empty(), "{out:?}");
    same(&dest.join("src"));
    fs::remove_dir_all(&dest).unwrap();
    #[cfg(windows)]
    {
        fs::create_dir(&dest).unwrap();
        run(
            "C:/Windows/System32/tar.exe",
            &[
                "-xf".as_ref(),
                zip.as_os_str(),
                "-C".as_ref(),
                dest.as_os_str(),
            ],
        );
        same(&dest.join("src"));
        fs::remove_dir_all(&dest).unwrap();
        let script = format!(
            "$ErrorActionPreference = 'Stop'; Add-Type -A System.IO.Compression.FileSystem; \
             [IO.Compression.ZipFile]::ExtractToDirectory('{}', '{}')",
            zip.display(),
            dest.display()
        );
        run(
            "powershell.exe",
            &["-NoProfile", "-Command", &script].map(std::ffi::OsStr::new),
        );
        same(&dest.join("src"));
    }
}

fn keys_only(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}
