use super::*;
use crate::images::{ImageKey, ImageLoader};
use std::fs;
use std::sync::Arc;
use std::time::Instant;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

/// Not a test of its own: this is what the helper of the other tests runs.
#[test]
fn child_process() {
    if let Some(spec) = std::env::args().find_map(|a| Spec::parse(&a)) {
        std::process::exit(worker::run(&spec) as i32);
    }
}

const FINE: u8 = 0;
const HANG: u8 = 1;
const CRASH: u8 = 2;
const EAT_MEMORY: u8 = 3;
const LIE: u8 = 4;
const PANIC: u8 = 5;
const TOO_LARGE: u8 = 6;
const TRY_TO_ESCAPE: u8 = 7;
const SLOW: u8 = 8;

/// In the helper.
pub(super) fn misbehave(what: u8, px: u32) -> Option<Image> {
    let image = |width: u32, len: usize| {
        Some(Image {
            width,
            height: 1,
            rgba: vec![255; len],
        })
    };
    match what {
        HANG => loop {
            std::thread::sleep(Duration::from_secs(1));
        },
        // SAFETY: deliberately none.
        CRASH => unsafe { std::ptr::null_mut::<u8>().write_volatile(1) },
        EAT_MEMORY => {
            let mut all = Vec::new();
            for _ in 0..4096 {
                all.push(vec![1u8; 1 << 20]);
            }
        }
        LIE => return image(10, 4),
        PANIC => panic!("expected by the test"),
        TOO_LARGE => return image(px + 1, px as usize * 4 + 4),
        TRY_TO_ESCAPE => {
            let file = std::env::temp_dir().join(format!("fx-escaped-{}", std::process::id()));
            let wrote = fs::write(&file, "x").is_ok();
            let _ = fs::remove_file(&file);
            let started = std::process::Command::new("cmd")
                .args(["/c", "exit"])
                .status()
                .is_ok();
            // The width tells what was possible.
            let width = 1 + u32::from(wrote) + 2 * u32::from(started);
            return image(width, width as usize * 4);
        }
        SLOW => std::thread::sleep(Duration::from_millis(300)),
        _ => {}
    }
    image(1, 4)
}

fn ask(client: &Client, what: u8, limit: Duration) -> Option<Image> {
    ask_until(client, what, limit, &|| false)
}

fn ask_until(
    client: &Client,
    what: u8,
    limit: Duration,
    stopped: &dyn Fn() -> bool,
) -> Option<Image> {
    let path = std::env::current_exe().unwrap();
    let file = File::open(&path).unwrap();
    client.preview(Kind::Test(what), &path, file, 64, limit, stopped)
}

fn is_off(client: &Client) -> bool {
    client.off.load(Ordering::Relaxed)
}

fn pid(client: &Client) -> u32 {
    client
        .state
        .lock()
        .helper
        .as_ref()
        .expect("no helper")
        .process_id()
}

fn ends(pid: u32) -> bool {
    // SAFETY: plain calls; the handle leaks in a test.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(process) => WaitForSingleObject(process, 5000).0 == 0,
            Err(_) => true,
        }
    }
}

#[test]
fn arguments_and_other_programs() {
    let spec = Spec {
        nonce: u64::MAX,
        requests: 0x1a4,
        replies: 8,
    };
    assert_eq!(Spec::parse(&spec.format()), Some(spec));
    for bad in ["", "1,2", "1,2,3,4", "1,,2", "x,1,2", "--exact"] {
        assert_eq!(Spec::parse(bad), None, "{bad}");
    }
    let run =
        |args: &[&str]| run_if_requested(&args.iter().map(OsString::from).collect::<Vec<_>>());
    assert_eq!(run(&[]), None);
    assert_eq!(run(&[r"C:\folder"]), None);
    assert_eq!(run(&[r"C:\folder", "--preview-helper=1,2,3"]), None);
    assert_eq!(
        run(&["--preview-helper=nonsense"]),
        Some(protocol::EXIT_CONFUSED as i32)
    );
}

#[test]
fn survives_whatever_the_helper_does() {
    let client = Client::new();
    let long = Duration::from_secs(20);
    assert!(ask(&client, FINE, long).is_some());
    let first = pid(&client);
    assert!(ask(&client, FINE, long).is_some());
    assert_eq!(pid(&client), first, "started anew without need");
    // A panic is caught over there and costs one picture only.
    assert!(ask(&client, PANIC, long).is_none());
    assert_eq!(pid(&client), first);

    for (what, limit) in [
        (HANG, Duration::from_millis(400)),
        (CRASH, long),
        (EAT_MEMORY, long),
        (LIE, long),
        (TOO_LARGE, long),
    ] {
        let start = Instant::now();
        assert!(ask(&client, what, limit).is_none(), "{what}");
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "{what}: {:?}",
            start.elapsed()
        );
        assert_eq!(client.state.lock().failures, 1, "{what}");
        assert!(client.state.lock().helper.is_none());
        assert!(!is_off(&client));
        // The next one is fine again.
        assert!(ask(&client, FINE, long).is_some(), "after {what}");
        assert_eq!(client.state.lock().failures, 0);
    }
    assert!(ends(first));

    for i in 1..=MAX_FAILURES {
        assert!(!is_off(&client));
        assert!(ask(&client, CRASH, long).is_none());
        assert_eq!(is_off(&client), i == MAX_FAILURES);
    }
    let start = Instant::now();
    assert!(ask(&client, FINE, long).is_none(), "not switched off");
    assert!(start.elapsed() < Duration::from_millis(100));
}

#[test]
fn has_hardly_any_rights() {
    let client = Client::new();
    let image = ask(&client, TRY_TO_ESCAPE, Duration::from_secs(20)).unwrap();
    assert_eq!(
        image.width, 1,
        "1 = it could write a file, 2 = start a program, 3 = both, each plus one"
    );
}

#[test]
fn ends_when_idle_and_comes_back() {
    let client = Client::new();
    let long = Duration::from_secs(20);
    assert!(ask(&client, FINE, long).is_some());
    let first = pid(&client);
    assert!(ends(first), "still there");
    assert!(ask(&client, FINE, long).is_some());
    assert_eq!(client.state.lock().failures, 0);
    let second = pid(&client);
    assert_ne!(second, first);
    drop(client);
    assert!(ends(second));
}

#[test]
fn callers_can_stop_waiting() {
    let client = Client::new();
    assert!(ask(&client, FINE, LIMIT).is_some());
    let start = Instant::now();
    let stopped = || start.elapsed() > Duration::from_millis(200);
    assert!(ask_until(&client, HANG, Duration::from_secs(60), &stopped).is_none());
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(client.state.lock().failures, 0, "stopping is no failure");
}

/// The user renames a folder while the helper is busy with a file somewhere below it.
#[test]
fn makes_way_for_renaming() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a/b/file");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "x").unwrap();
    if !Courtesy::for_file(&path).is_possible() {
        println!("skipped: this drive has no opportunistic locks");
        return;
    }
    let client = Client::new();
    assert!(ask(&client, FINE, Duration::from_secs(20)).is_some());
    std::thread::scope(|scope| {
        let busy = scope.spawn(|| {
            let file = File::open(&path).unwrap();
            let start = Instant::now();
            let image = client.preview(
                Kind::Test(HANG),
                &path,
                file,
                64,
                Duration::from_secs(30),
                &|| false,
            );
            assert!(image.is_none());
            start.elapsed()
        });
        std::thread::sleep(Duration::from_millis(500));
        // Reading does not disturb.
        assert_eq!(fs::read(&path).unwrap(), b"x");
        // Neither does writing.
        fs::write(&path, "y").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        fs::write(&path, "z").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!busy.is_finished());
        fs::rename(dir.path().join("a"), dir.path().join("c"))
            .expect("the folder could not be renamed");
        assert!(busy.join().unwrap() < Duration::from_secs(10));
    });
    assert_eq!(client.state.lock().failures, 0);
}

#[test]
fn files_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("module.mts");
    fs::write(&path, "export const answer = 42;\n".repeat(100)).unwrap();
    let file = || File::open(&path).unwrap();
    assert!(!is_remote(&path, &file()));
    assert!(is_remote(Path::new(r"\\server\share\a.mp4"), &file()));
    assert!(is_remote(Path::new(r"\\?\UNC\server\share\a.mp4"), &file()));
    assert!(!is_transport_stream(&file()));
    let mut recording = vec![0; 2000];
    recording[4] = 0x47;
    fs::write(&path, recording).unwrap();
    assert!(is_transport_stream(&file()));
    let small = dir.path().join("small.pdf");
    fs::write(&small, "%PDF").unwrap();
    assert!(load(&small, 64).is_none());
}

const PARENT_FOLDER: &str = "FX_SHELL_TEST_PARENT";

/// Not a test of its own: started by the one below, which then kills it.
#[test]
fn parent_process() {
    let Some(folder) = std::env::var_os(PARENT_FOLDER).map(PathBuf::from) else {
        return;
    };
    let client = Client::new();
    assert!(ask(&client, FINE, Duration::from_secs(20)).is_some());
    fs::write(folder.join("new"), pid(&client).to_string()).unwrap();
    fs::rename(folder.join("new"), folder.join("pid")).unwrap();
    // The helper is in the middle of something when we are killed.
    ask(&client, HANG, Duration::from_secs(60));
}

#[test]
fn ends_with_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let mut parent = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["helper::tests::parent_process", "--exact"])
        .env(PARENT_FOLDER, dir.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let pid = loop {
        if let Ok(text) = fs::read_to_string(dir.path().join("pid")) {
            break text.parse().unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(40));
        std::thread::sleep(Duration::from_millis(10));
    };
    std::thread::sleep(Duration::from_millis(100));
    parent.kill().unwrap();
    parent.wait().unwrap();
    assert!(ends(pid));
}

const RED: [u8; 3] = [220, 20, 20];
const BLUE: [u8; 3] = [20, 20, 220];

fn near(image: &Image, x: u32, y: u32, color: [u8; 3]) -> bool {
    let at = ((y * image.width + x) * 4) as usize;
    let pixel = &image.rgba[at..at + 4];
    pixel[3] == 255 && pixel.iter().zip(color).all(|(a, b)| a.abs_diff(b) < 40)
}

fn load(path: &Path, px: u32) -> Option<Image> {
    crate::thumbnail::load(path, px, &|| false)
}

#[test]
fn pdf_documents() {
    if !supports("pdf") {
        println!("skipped: this Windows has no PDF component");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let save = |name: &str, data: &[u8]| {
        let path = dir.path().join(name);
        fs::write(&path, data).unwrap();
        path
    };
    let good = samples::pdf(400, 200, false);
    let path = save("good.pdf", &good);
    let image = load(&path, 128).expect("no picture");
    assert_eq!((image.width, image.height), (128, 64));
    assert!(near(&image, 10, 30, RED) && near(&image, 117, 30, BLUE));
    let tall = load(&save("tall.PDF", &samples::pdf(100, 400, false)), 1024).unwrap();
    assert_eq!((tall.width, tall.height), (256, 1024));

    assert!(load(&save("secret.pdf", &samples::pdf(400, 200, true)), 128).is_none());
    assert!(load(&save("empty.pdf", b""), 128).is_none());
    assert!(load(&save("text.pdf", &[b'x'; 5000]), 128).is_none());
    // Any answer is fine for damaged ones.
    for at in (0..good.len()).step_by(good.len() / 12) {
        let mut bad = good.clone();
        bad[at] ^= 0x15;
        load(&save("damaged.pdf", &bad), 64);
        load(&save("cut.pdf", &good[..at]), 64);
    }
    // The file may be moved and deleted as soon as we have an answer.
    fs::rename(&path, dir.path().join("moved.pdf")).unwrap();
    assert!(load(&dir.path().join("moved.pdf"), 64).is_some());
    fs::remove_file(dir.path().join("moved.pdf")).unwrap();
    assert!(!is_off(&CLIENT));
}

#[test]
fn videos() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("good.mp4");
    // SAFETY: affects this thread only.
    let _ = unsafe {
        windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        )
    };
    // The first two tenths are black.
    if !supports("mp4") || samples::mp4(&path, 320, 160, (1, 1), 6, 24).is_none() {
        println!("skipped: this Windows cannot write H.264 videos");
        return;
    }
    let image = load(&path, 128).expect("no picture");
    assert_eq!((image.width, image.height), (128, 64));
    assert!(
        near(&image, 10, 30, RED) && near(&image, 117, 30, BLUE),
        "{:?}",
        &image.rgba[..4]
    );

    let mut turned = fs::read(&path).unwrap();
    let good = turned.clone();
    samples::turn(&mut turned);
    fs::write(dir.path().join("turned.mp4"), &turned).unwrap();
    let image = load(&dir.path().join("turned.mp4"), 128).unwrap();
    assert_eq!((image.width, image.height), (64, 128));
    assert!(
        near(&image, 30, 10, RED) && near(&image, 30, 117, BLUE),
        "turned the wrong way"
    );

    let wide = dir.path().join("wide.mp4");
    samples::mp4(&wide, 160, 160, (2, 1), 0, 10).unwrap();
    let image = load(&wide, 128).unwrap();
    assert_eq!(
        (image.width, image.height),
        (128, 64),
        "pixels that are not square"
    );

    let dark = dir.path().join("dark.mp4");
    samples::mp4(&dark, 320, 160, (1, 1), 10, 0).unwrap();
    assert!(near(&load(&dark, 64).unwrap(), 30, 10, [0, 0, 0]));

    // Fits into the memory allowed only because few threads decode it.
    let large = dir.path().join("large.mp4");
    if samples::mp4(&large, 3840, 2160, (1, 1), 0, 8).is_some() {
        let image = load(&large, 128).expect("no picture of a 4K video");
        assert_eq!((image.width, image.height), (128, 72));
    }

    let bad = dir.path().join("bad.mp4");
    for len in [0, 1500, good.len() / 2, good.len() - 200] {
        fs::write(&bad, &good[..len]).unwrap();
        load(&bad, 64);
    }
    for at in (0..good.len()).step_by(good.len() / 10) {
        let mut data = good.clone();
        data[at] ^= 0xFF;
        fs::write(&bad, data).unwrap();
        load(&bad, 64);
    }
    // The folder can be renamed the moment the picture is there.
    let mut folder = dir.path().join("0");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("v.mp4"), &good).unwrap();
    for i in 1..20 {
        assert!(load(&folder.join("v.mp4"), 64).is_some());
        let next = dir.path().join(i.to_string());
        fs::rename(&folder, &next).expect("still in use");
        folder = next;
    }

    // Something else under this name.
    fs::write(&bad, vec![b'x'; 5000]).unwrap();
    assert!(load(&bad, 64).is_none());
    assert!(!is_off(&CLIENT));
}

/// Pictures come from another pool of threads than videos.
#[test]
fn pictures_do_not_wait_for_videos() {
    if !supports("mp4") {
        println!("skipped: no Media Foundation");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let key = |name: &str| ImageKey::Thumb {
        path: dir.path().join(name),
        px: 64,
        stamp: 0,
        cached_only: false,
    };
    // Whoever holds the client looks like a video that takes for ever.
    let busy = CLIENT.state.lock();
    let loader = ImageLoader::new(Arc::new(|| {}));
    for i in 0..5 {
        fs::write(dir.path().join(format!("{i}.mp4")), vec![1; 5000]).unwrap();
        loader.request(key(&format!("{i}.mp4")));
    }
    for i in 0..10 {
        let picture = image::RgbImage::from_pixel(300, 200, image::Rgb([200, 0, 0]));
        picture.save(dir.path().join(format!("{i}.png"))).unwrap();
        loader.request(key(&format!("{i}.png")));
    }
    let start = Instant::now();
    let mut done = Vec::new();
    while done.len() < 10 {
        done.extend(loader.poll());
        assert!(start.elapsed() < Duration::from_secs(20), "{}", done.len());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(done.iter().all(|(_, image)| image.is_some()));
    // Closing does not wait for the videos either.
    let start = Instant::now();
    drop(loader);
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(busy);
}
#[test]
#[ignore = "measurement"]
fn speed() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: affects this thread only.
    let _ = unsafe {
        windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        )
    };
    fs::write(dir.path().join("a.pdf"), samples::pdf(595, 842, false)).unwrap();
    for (name, w, h) in [("hd.mp4", 1920, 1080), ("4k.mp4", 3840, 2160)] {
        samples::mp4(&dir.path().join(name), w, h, (1, 1), 0, 60).unwrap();
    }
    for name in ["a.pdf", "hd.mp4", "4k.mp4"] {
        for round in ["first", "again", "again", "again"] {
            let start = Instant::now();
            let image = load(&dir.path().join(name), 256);
            println!(
                "{name} {round}: {:?} {:?}",
                start.elapsed(),
                image.map(|i| (i.width, i.height))
            );
        }
        shut_down();
    }
}
