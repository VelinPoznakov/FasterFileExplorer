//! Previews that need foreign decoders (video, PDF) are made in a second process of this program, so that a crash or a
//! hang there cannot affect the window. The helper has hardly any rights (see `process::Walls`): it is given an open file
//! to read.
//! It is started when the first such preview is wanted, and ends when it has had nothing to do for a while.
mod courtesy;
mod pdf;
mod process;
mod protocol;
mod stream;
mod ten_bit;
mod video;
mod worker;

use crate::images::Image;
use courtesy::Courtesy;
use parking_lot::Mutex;
use process::{Answer, Helper, Limits, Refusal, Walls};
use protocol::Kind;
use std::ffi::OsString;
use std::fs::File;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, MAX_PATH};
use windows::Win32::Storage::FileSystem::{
    FILE_REMOTE_PROTOCOL_INFO, FileRemoteProtocolInfo, GetDriveTypeW, GetFileInformationByHandleEx,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::WindowsProgramming::DRIVE_REMOTE;
use windows::core::HSTRING;

const ARGUMENT: &str = "--preview-helper=";
/// How long the helper stays without work.
const IDLE: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 60 });
/// So many failures in a row, and there are no more such previews until the next start.
const MAX_FAILURES: u32 = 3;
/// There is nothing to be seen in smaller files.
const MIN_FILE: u64 = 1024;

/// What the helper is told on its command line.
#[derive(Debug, PartialEq, Eq)]
struct Spec {
    nonce: u64,
    /// Inherited handles.
    requests: u64,
    replies: u64,
}

impl Spec {
    fn format(&self) -> String {
        format!("{:x},{:x},{:x}", self.nonce, self.requests, self.replies)
    }
    fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split(',').map(|n| u64::from_str_radix(n, 16).ok());
        let spec = Self {
            nonce: numbers.next()??,
            requests: numbers.next()??,
            replies: numbers.next()??,
        };
        numbers.next().is_none().then_some(spec)
    }
}

/// At the very beginning of `main`: this process is a helper if it was started with our hidden argument. Then its work is
/// done here and the exit code returned.
pub fn run_if_requested(args: &[OsString]) -> Option<i32> {
    let spec = args.first()?.to_str()?.strip_prefix(ARGUMENT)?;
    let code = Spec::parse(spec).map_or(protocol::EXIT_CONFUSED, |spec| worker::run(&spec));
    Some(code as i32)
}

#[cfg(not(test))]
fn arguments(spec: &Spec) -> String {
    format!("{ARGUMENT}{}", spec.format())
}

/// The test program has its own `main`; there the helper is one of the tests, and our argument looks like the name of one.
#[cfg(test)]
fn arguments(spec: &Spec) -> String {
    format!(
        "helper::tests::child_process --exact --nocapture {}",
        spec.format()
    )
}

#[cfg(not(test))]
fn program() -> std::io::Result<PathBuf> {
    std::env::current_exe()
}
#[cfg(test)]
use tests::program;

fn system_folder() -> &'static Path {
    static FOLDER: OnceLock<PathBuf> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let mut buffer = [0u16; MAX_PATH as usize];
        // SAFETY: the buffer is passed with its size.
        let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        OsString::from_wide(buffer.get(..len).unwrap_or_default()).into()
    })
}

/// Files of this type may get a preview, on this computer and in this session. Cheap.
pub fn supports(ext: &str) -> bool {
    static PDF: OnceLock<bool> = OnceLock::new();
    static VIDEO: OnceLock<bool> = OnceLock::new();
    let exist = |names: &[&str]| names.iter().all(|n| system_folder().join(n).is_file());
    let possible = match Kind::of(ext) {
        None => false,
        Some(Kind::Pdf) => *PDF.get_or_init(|| exist(&["Windows.Data.Pdf.dll"])),
        // Missing in the "N" editions.
        Some(_) => *VIDEO.get_or_init(|| exist(&["mfplat.dll", "mfreadwrite.dll"])),
    };
    possible && Kind::of(ext).is_some_and(|k| !client(k).off.load(Ordering::Relaxed))
}

/// What became of a request.
pub(crate) enum Outcome {
    /// `None` = there is no picture.
    Done(Option<Image>),
    /// It did not work this time, for reasons that may have nothing to do with the file.
    Later,
}

/// Picture for the file, fitted into `px` x `px`. Files on other computers are left alone.
pub(crate) fn preview(path: &Path, file: File, px: u32, stopped: &dyn Fn() -> bool) -> Outcome {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let wanted = supports(ext)
        && !is_remote(path, &file)
        && file.metadata().is_ok_and(|m| m.len() >= MIN_FILE)
        && (!ext.eq_ignore_ascii_case("mts") || is_transport_stream(&file));
    match Kind::of(ext) {
        Some(kind) if wanted => {
            let px = px.min(protocol::MAX_PX);
            client(kind).preview(kind, path, file, px, &Limits::USUAL, stopped)
        }
        _ => Outcome::Done(None),
    }
}

/// Camera recordings share their extension with TypeScript modules.
fn is_transport_stream(file: &File) -> bool {
    const SYNC: u8 = 0x47;
    let mut start = [0; 5];
    file.seek_read(&mut start, 0).is_ok_and(|n| n == 5) && (start[0] == SYNC || start[4] == SYNC)
}

/// End the helper now, if there is one and it is not in the middle of something.
pub(crate) fn shut_down() {
    for client in [&DOCUMENTS, &VIDEOS] {
        if let Some(mut state) = client.state.try_lock() {
            state.helper = None;
        }
    }
}

/// Why the last attempt to start a helper did not work, for diagnosis. May wait for a preview being made.
pub fn why_not() -> Option<String> {
    DOCUMENTS.why_not().or_else(|| VIDEOS.why_not())
}

fn is_remote(path: &Path, file: &File) -> bool {
    let drive = match path.components().next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
            _ => return true,
        },
        _ => return true,
    };
    let root = HSTRING::from(format!("{}:\\", char::from(drive)));
    // SAFETY: valid string.
    if unsafe { GetDriveTypeW(&root) } == DRIVE_REMOTE {
        return true;
    }
    // A link may lead elsewhere. Only files on other computers have this information.
    let mut info = FILE_REMOTE_PROTOCOL_INFO::default();
    // SAFETY: valid handle; the structure belongs to the class and is passed with its size.
    unsafe {
        let size = size_of_val(&info) as u32;
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileRemoteProtocolInfo,
            (&raw mut info).cast(),
            size,
        )
    }
    .is_ok()
}

static DOCUMENTS: Client = Client::new(Walls::Container);
static VIDEOS: Client = Client::new(Walls::LowRights);

fn client(kind: Kind) -> &'static Client {
    match kind {
        Kind::Pdf => &DOCUMENTS,
        _ => &VIDEOS,
    }
}

/// Our side: one helper, one request at a time.
struct Client {
    walls: Walls,
    state: Mutex<State>,
    off: AtomicBool,
}

struct State {
    helper: Option<Helper>,
    /// In a row.
    failures: u32,
    /// There has been a helper in this session.
    has_worked: bool,
    /// Why the last start did not work.
    refusal: Option<Refusal>,
}

impl Client {
    const fn new(walls: Walls) -> Self {
        Self {
            walls,
            state: Mutex::new(State {
                helper: None,
                failures: 0,
                has_worked: false,
                refusal: None,
            }),
            off: AtomicBool::new(false),
        }
    }

    fn preview(
        &self,
        kind: Kind,
        path: &Path,
        file: File,
        px: u32,
        limits: &Limits,
        stopped: &dyn Fn() -> bool,
    ) -> Outcome {
        const NOTHING: Outcome = Outcome::Done(None);
        let mut state = loop {
            if stopped() || self.off.load(Ordering::Relaxed) {
                return NOTHING;
            }
            if let Some(state) = self.state.try_lock_for(Duration::from_millis(50)) {
                break state;
            }
        };
        // Dropped last, when neither we nor the helper have the file open any more.
        let courtesy = Courtesy::for_file(path);
        let file = file;
        let give_up = &|| stopped() || courtesy.is_wanted();
        // Once more if it had just gone to sleep.
        for _ in 0..2 {
            if state.helper.as_ref().is_some_and(Helper::has_ended) {
                state.helper = None;
            }
            if state.helper.is_none() {
                match Helper::start(self.walls, limits.start, give_up) {
                    Ok(helper) => {
                        state.helper = Some(helper);
                        state.has_worked = true;
                    }
                    Err(Refusal::Stopped) => return Outcome::Later,
                    Err(refusal) => {
                        // What the system does not allow the first time it will not allow later either.
                        let hopeless = !state.has_worked && refusal != Refusal::NoGreeting;
                        state.refusal = Some(refusal);
                        self.failed(&mut state, hopeless);
                        return Outcome::Later;
                    }
                }
            }
            let Some(helper) = &mut state.helper else {
                return NOTHING;
            };
            match helper.ask(kind, &file, px, limits, give_up) {
                Answer::Done(image) => {
                    state.failures = 0;
                    return Outcome::Done(image);
                }
                Answer::WasIdle => state.helper = None,
                Answer::Stopped | Answer::TooSlow => {
                    // It may be busy with this file for a long time.
                    state.helper = None;
                    return Outcome::Later;
                }
                Answer::Failed => {
                    self.failed(&mut state, false);
                    return NOTHING;
                }
                Answer::Hung => {
                    self.failed(&mut state, false);
                    return Outcome::Later;
                }
            }
        }
        Outcome::Later
    }

    fn failed(&self, state: &mut State, hopeless: bool) {
        state.helper = None;
        state.failures += 1;
        if hopeless || state.failures >= MAX_FAILURES {
            self.off.store(true, Ordering::Relaxed);
        }
    }

    fn why_not(&self) -> Option<String> {
        self.state.lock().refusal.as_ref().map(|r| format!("{r:?}"))
    }
}

#[cfg(test)]
mod samples;
#[cfg(test)]
mod tests;
