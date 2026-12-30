use super::*;
use crate::images::{ImageKey, ImageLoader};
use std::fs;
use std::sync::Arc;
use std::time::Instant;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
use windows::core::HSTRING;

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
const SLOW: u8 = 8;
const SPIN: u8 = 9;
const TAKEN_OVER: u8 = 10;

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
        SPIN => loop {
            std::hint::spin_loop();
        },
        TAKEN_OVER => return taken_over(),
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
        SLOW => std::thread::sleep(Duration::from_millis(300)),
        _ => {}
    }
    image(1, 4)
}

const FORBIDDEN: [&str; 9] = [
    "write a file",
    "start a program",
    "read a private file",
    "connect to another program",
    "reach an event of ours",
    "reach a mutex of ours",
    "read our memory",
    "copy our handles",
    "start threads in our process",
];

/// What somebody could do who has got the helper under control by way of a prepared video. Tries it all, in the helper;
/// the parent tells the places by environment.
fn taken_over() -> Option<Image> {
    use windows::Win32::System::Threading::{
        EVENT_MODIFY_STATE, OpenEventW, OpenMutexW, PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE,
        PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE, SYNCHRONIZATION_SYNCHRONIZE,
    };
    let told = |name: &str| std::env::var(format!("FX_TELL_{name}")).unwrap();
    let folder = PathBuf::from(told("FOLDER"));
    let port: u16 = told("PORT").parse().unwrap();
    let name = |kind: &str| HSTRING::from(format!("Local\\{kind}-{}", told("PID")));
    let open = |access| {
        // SAFETY: plain call.
        unsafe { OpenProcess(access, false, told("PID").parse().unwrap()) }.is_ok()
    };
    let could = [
        fs::write(folder.join("new"), "x").is_ok(),
        std::process::Command::new(system_folder().join("cmd.exe"))
            .args(["/c", "exit"])
            .status()
            .is_ok(),
        fs::read(folder.join("private")).is_ok(),
        std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], port).into(),
            Duration::from_secs(2),
        )
        .is_ok(),
        // SAFETY: plain calls.
        unsafe { OpenEventW(EVENT_MODIFY_STATE, false, &name("event")) }.is_ok(),
        // SAFETY: as above.
        unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name("mutex")) }.is_ok(),
        open(PROCESS_VM_READ),
        open(PROCESS_DUP_HANDLE),
        open(PROCESS_CREATE_THREAD | PROCESS_VM_WRITE | PROCESS_VM_OPERATION),
    ];
    Some(Image {
        width: could.len() as u32,
        height: 1,
        rgba: could
            .iter()
            .flat_map(|c| [u8::from(*c), 0, 0, 255])
            .collect(),
    })
}

/// For what never ends. All else gets the usual limits, because the computer may be busy.
const LIMITS: Limits = Limits {
    start: Duration::from_secs(90),
    work: Duration::from_secs(1),
    idle: Duration::from_secs(3),
    total: Duration::from_secs(60),
};

fn ask(client: &Client, what: u8) -> Option<Image> {
    let limits = if matches!(what, HANG | SPIN) {
        &LIMITS
    } else {
        &Limits::USUAL
    };
    match try_ask(client, what, limits, &|| false) {
        Outcome::Done(image) => image,
        Outcome::Later => None,
    }
}

fn try_ask(client: &Client, what: u8, limits: &Limits, stopped: &dyn Fn() -> bool) -> Outcome {
    let path = std::env::current_exe().unwrap();
    let file = File::open(&path).unwrap();
    client.preview(Kind::Test(what), &path, file, 64, limits, stopped)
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
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    let first = pid(&client);
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    assert_eq!(pid(&client), first, "started anew without need");
    // A panic is caught over there and costs one picture only.
    assert!(ask(&client, PANIC).is_none());
    assert_eq!(pid(&client), first);

    for what in [HANG, SPIN, CRASH, EAT_MEMORY, LIE, TOO_LARGE] {
        assert!(ask(&client, what).is_none(), "{what}");
        assert_eq!(client.state.lock().failures, 1, "{what}");
        assert!(client.state.lock().helper.is_none());
        assert!(!is_off(&client));
        // The next one is fine again.
        assert!(ask(&client, FINE).is_some(), "after {what}");
        assert_eq!(client.state.lock().failures, 0);
    }
    assert!(ends(first));

    for i in 1..=MAX_FAILURES {
        assert!(!is_off(&client));
        assert!(ask(&client, CRASH).is_none());
        assert_eq!(is_off(&client), i == MAX_FAILURES);
    }
    let start = Instant::now();
    assert!(ask(&client, FINE).is_none(), "not switched off");
    assert!(start.elapsed() < Duration::from_millis(100));
}

/// Taking long is no failure, but worth another try; stuck ones get that too.
#[test]
fn slow_is_not_broken() {
    let client = Client::new();
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    let short = Limits {
        total: Duration::from_millis(100),
        ..LIMITS
    };
    for _ in 0..MAX_FAILURES + 1 {
        assert!(matches!(
            try_ask(&client, HANG, &short, &|| false),
            Outcome::Later
        ));
        assert_eq!(client.state.lock().failures, 0);
    }
    assert!(ask(&client, SLOW).is_some());
    assert!(matches!(
        try_ask(&client, HANG, &LIMITS, &|| false),
        Outcome::Later
    ));
    assert!(matches!(
        try_ask(&client, CRASH, &LIMITS, &|| false),
        Outcome::Done(None)
    ));
}

thread_local! {
    /// To be started instead of this program.
    static PROGRAM: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn program() -> std::io::Result<PathBuf> {
    PROGRAM
        .with_borrow(|p| p.clone())
        .map_or_else(std::env::current_exe, Ok)
}

#[test]
fn a_refused_start_is_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let nonsense = dir.path().join("nonsense.exe");
    fs::write(&nonsense, "not a program").unwrap();
    // Refused by the system; and a program that ends without a word.
    for (program, step) in [
        (nonsense, "System(\"process\""),
        (system_folder().join("where.exe"), "Ended("),
    ] {
        PROGRAM.set(Some(program));
        let client = Client::new();
        assert!(!is_off(&client));
        assert!(ask(&client, FINE).is_none());
        let why = client.why_not().unwrap();
        assert!(why.starts_with(step), "{why}");
        assert!(is_off(&client), "{why}");
        PROGRAM.set(None);
        assert!(ask(&client, FINE).is_none(), "tried again");
    }
    // Not later on, when it has worked before.
    let client = Client::new();
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    client.state.lock().helper = None;
    PROGRAM.set(Some(dir.path().join("missing.exe")));
    assert!(ask(&client, FINE).is_none());
    assert!(!is_off(&client));
    PROGRAM.set(None);
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
}

#[test]
fn has_hardly_any_rights() {
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW};
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("private"), "secret").unwrap();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let id = std::process::id();
    // SAFETY: plain calls. No other test uses these variables, and nobody else reads the environment by other means than
    // the standard library.
    let _names = unsafe {
        std::env::set_var("FX_TELL_FOLDER", dir.path());
        std::env::set_var("FX_TELL_PORT", port.to_string());
        std::env::set_var("FX_TELL_PID", id.to_string());
        (
            CreateEventW(
                None,
                true,
                false,
                &HSTRING::from(format!("Local\\event-{id}")),
            )
            .unwrap(),
            CreateMutexW(None, false, &HSTRING::from(format!("Local\\mutex-{id}"))).unwrap(),
        )
    };
    let client = Client::new();
    let image = ask(&client, TAKEN_OVER).unwrap_or_else(|| panic!("{:?}", client.why_not()));
    let answers = image.rgba.as_chunks::<4>().0.iter().zip(FORBIDDEN);
    let could: Vec<_> = answers
        .filter_map(|(p, what)| (p[0] == 1).then_some(what))
        .collect();
    assert_eq!(could, [""; 0]);
}

#[test]
fn ends_when_idle_and_comes_back() {
    let client = Client::new();
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    let first = pid(&client);
    assert!(ends(first), "still there");
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    assert_eq!(client.state.lock().failures, 0);
    let second = pid(&client);
    assert_ne!(second, first);
    drop(client);
    assert!(ends(second));
}

#[test]
fn callers_can_stop_waiting() {
    let client = Client::new();
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    let start = Instant::now();
    let stopped = || start.elapsed() > Duration::from_millis(200);
    assert!(matches!(
        try_ask(&client, HANG, &LIMITS, &stopped),
        Outcome::Later
    ));
    assert!(
        start.elapsed() < Duration::from_secs(15),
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
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    std::thread::scope(|scope| {
        let busy = scope.spawn(|| {
            let file = File::open(&path).unwrap();
            let start = Instant::now();
            let limits = Limits {
                idle: Duration::from_secs(30),
                ..LIMITS
            };
            let outcome = client.preview(Kind::Test(HANG), &path, file, 64, &limits, &|| false);
            assert!(matches!(outcome, Outcome::Later));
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
    assert!(ask(&client, FINE).is_some(), "{:?}", client.why_not());
    fs::write(folder.join("new"), pid(&client).to_string()).unwrap();
    fs::rename(folder.join("new"), folder.join("pid")).unwrap();
    // The helper is in the middle of something when we are killed.
    ask(&client, HANG);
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
        assert!(start.elapsed() < Duration::from_secs(200));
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
    let image = load(&path, 128).unwrap_or_else(|| panic!("no picture: {:?}", why_not()));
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
    assert!(!is_off(&DOCUMENTS) && !is_off(&VIDEOS));
}

/// Formats for which Windows has decoders in its Store, and which it does not find by itself in the container.
#[test]
fn videos_with_decoders_from_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let samples: [(&str, &str, &[u8]); 3] = [
        ("hevc.mp4", "HEVC", include_bytes!("samples/hevc.mp4")),
        ("vp9.webm", "VP9", include_bytes!("samples/vp9.webm")),
        ("av1.mp4", "AV1", include_bytes!("samples/av1.mp4")),
    ];
    for (name, format, content) in samples {
        if !supports("mp4") || !super::store::is_installed(format) {
            println!("skipped: no decoder for {format}");
            continue;
        }
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        let image = load(&path, 128).unwrap_or_else(|| panic!("{name}: {:?}", why_not()));
        assert_eq!((image.width, image.height), (128, 72), "{name}");
        assert!(
            near(&image, 10, 30, RED) && near(&image, 117, 30, BLUE),
            "{name}: {:?}",
            &image.rgba[..4]
        );
    }
}

/// Windows believes now and then to be at the end of such a file, whatever place in it is asked for.
#[test]
fn camera_recordings_always_have_a_picture() {
    if !supports("m2ts") {
        println!("skipped: no Media Foundation");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("camera.m2ts");
    fs::write(&path, include_bytes!("samples/camera.m2ts")).unwrap();
    let missing = (0..40).filter(|_| load(&path, 64).is_none()).count();
    // All of them would be another matter: a Windows without this decoder.
    assert!(
        missing == 0 || missing == 40,
        "{missing} of 40 without a picture"
    );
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
    let image = load(&path, 128).unwrap_or_else(|| panic!("no picture: {:?}", why_not()));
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
        let image = load(&large, 128)
            .unwrap_or_else(|| panic!("no picture of a 4K video: {:?}", why_not()));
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
    assert!(!is_off(&DOCUMENTS) && !is_off(&VIDEOS));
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
    let busy = VIDEOS.state.lock();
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
