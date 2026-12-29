//! The helper's side.
use super::protocol::{self, EXIT_CONFUSED, EXIT_DONE, EXIT_IDLE, Kind, Request, VIDEOS};
use super::stream::FileStream;
use super::{IDLE, Spec, pdf, video};
use crate::images::Image;
use std::fs::File;
use std::os::windows::io::FromRawHandle;
use std::panic::{AssertUnwindSafe, catch_unwind};
use windows::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

/// Returns the exit code.
pub fn run(spec: &Spec) -> u32 {
    // SAFETY: plain calls. The apartment lasts as long as the process. The two handles were passed on to us for this, and
    // nobody else in this process knows them.
    let (requests, mut replies) = unsafe {
        // Nobody would see a message, and nobody could close it.
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
        use_few_processors();
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        (
            File::from_raw_handle(spec.requests as usize as *mut _),
            File::from_raw_handle(spec.replies as usize as *mut _),
        )
    };
    if protocol::send_greeting(&mut replies, spec.nonce).is_err() {
        return EXIT_DONE;
    }
    // Read by a thread of its own, because waiting for a pipe cannot be limited in time.
    let (tx, rx) = crossbeam_channel::bounded(1);
    let mut requests = requests;
    let reader = std::thread::Builder::new().spawn(move || {
        loop {
            let request = Request::receive(&mut requests);
            let last = !matches!(request, Ok(Some(_)));
            if tx.send(request).is_err() || last {
                return;
            }
        }
    });
    if reader.is_err() {
        return EXIT_CONFUSED;
    }
    loop {
        let request = match rx.recv_timeout(IDLE) {
            Ok(Ok(Some(request))) => request,
            Ok(Ok(None)) => return EXIT_DONE,
            Ok(Err(_)) => return EXIT_CONFUSED,
            Err(_) => return EXIT_IDLE,
        };
        // SAFETY: the other side has put this handle into our process for this request.
        let file = unsafe { File::from_raw_handle(request.handle as usize as *mut _) };
        // Our own mistakes are no reason to start all over; those of the decoders end the process.
        let image =
            catch_unwind(AssertUnwindSafe(|| make(request.kind, file, request.px))).unwrap_or(None);
        if protocol::send_reply(&mut replies, request.number, image.as_ref()).is_err() {
            return EXIT_DONE;
        }
    }
}

/// Video decoders keep several pictures in memory for each processor: with sixteen of them a 4K video takes 740 MB, with
/// four 330.
fn use_few_processors() {
    let (mut ours, mut all) = (0, 0);
    // SAFETY: the pseudo handle of this process, and pointers to live locals.
    unsafe {
        if GetProcessAffinityMask(GetCurrentProcess(), &mut ours, &mut all).is_err() {
            return;
        }
        let mut few = 0;
        for _ in 0..4 {
            let rest = ours & !few;
            // The lowest one left.
            few |= rest & rest.wrapping_neg();
        }
        let _ = SetProcessAffinityMask(GetCurrentProcess(), few);
    }
}

fn make(kind: Kind, file: File, px: u32) -> Option<Image> {
    let stream = FileStream::new(file).ok()?;
    match kind {
        Kind::Pdf => pdf::page(stream, px),
        Kind::Video(at) => video::frame(stream, VIDEOS.get(usize::from(at))?.1, px),
        #[cfg(test)]
        Kind::Test(what) => super::tests::misbehave(what, px),
    }
}
