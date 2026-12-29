//! Previews that need foreign decoders (video, PDF) are made in a second process of this program, so that a crash or a
//! hang there cannot affect the window. The helper has hardly any rights: it gets an open file to read, and nothing else.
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
use process::{Answer, Helper};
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
/// For one file.
const LIMIT: Duration = Duration::from_secs(5);
/// Loading a decoder for the first time may take long on a slow drive. For the first file after a start.
const LIMIT_COLD: Duration = Duration::from_secs(10);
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
    possible && !CLIENT.off.load(Ordering::Relaxed)
}

/// Picture for the file, fitted into `px` x `px`. Files on other computers are left alone.
pub(crate) fn preview(
    path: &Path,
    file: File,
    px: u32,
    stopped: &dyn Fn() -> bool,
) -> Option<Image> {
    let ext = path.extension()?.to_str()?;
    if !supports(ext) || is_remote(path, &file) || file.metadata().ok()?.len() < MIN_FILE {
        return None;
    }
    if ext.eq_ignore_ascii_case("mts") && !is_transport_stream(&file) {
        return None;
    }
    let px = px.min(protocol::MAX_PX);
    CLIENT.preview(Kind::of(ext)?, path, file, px, LIMIT, stopped)
}

/// Camera recordings share their extension with TypeScript modules.
fn is_transport_stream(file: &File) -> bool {
    const SYNC: u8 = 0x47;
    let mut start = [0; 5];
    file.seek_read(&mut start, 0).is_ok_and(|n| n == 5) && (start[0] == SYNC || start[4] == SYNC)
}

/// End the helper now, if there is one and it is not in the middle of something.
pub(crate) fn shut_down() {
    if let Some(mut state) = CLIENT.state.try_lock() {
        state.helper = None;
    }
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

static CLIENT: Client = Client::new();

/// Our side: one helper, one request at a time.
struct Client {
    state: Mutex<State>,
    off: AtomicBool,
}

struct State {
    helper: Option<Helper>,
    /// In a row.
    failures: u32,
}

impl Client {
    const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                helper: None,
                failures: 0,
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
        limit: Duration,
        stopped: &dyn Fn() -> bool,
    ) -> Option<Image> {
        let mut state = loop {
            if stopped() || self.off.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(state) = self.state.try_lock_for(Duration::from_millis(50)) {
                break state;
            }
        };
        // Dropped last, when neither we nor the helper have the file open any more.
        let courtesy = Courtesy::for_file(path);
        let file = file;
        let stopped = &|| stopped() || courtesy.is_wanted();
        // Once more if it had just gone to sleep.
        for _ in 0..2 {
            if state.helper.as_ref().is_some_and(Helper::has_ended) {
                state.helper = None;
            }
            let mut limit = limit;
            if state.helper.is_none() {
                state.helper = Helper::start(stopped);
                if limit == LIMIT {
                    limit = LIMIT_COLD;
                }
            }
            let answer = match &mut state.helper {
                Some(helper) => helper.ask(kind, &file, px, limit, stopped),
                None if stopped() => Answer::Stopped,
                None => Answer::Failed,
            };
            match answer {
                Answer::Done(image) => {
                    state.failures = 0;
                    return image;
                }
                Answer::WasIdle => state.helper = None,
                Answer::Stopped => {
                    // It may be busy with this file for a long time.
                    state.helper = None;
                    return None;
                }
                Answer::Failed => {
                    state.helper = None;
                    state.failures += 1;
                    if state.failures >= MAX_FAILURES {
                        self.off.store(true, Ordering::Relaxed);
                    }
                    return None;
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod samples;
#[cfg(test)]
mod tests;
