//! Previews that need foreign decoders (video, PDF) are made in a second process of this program, so that a crash or a
//! hang there cannot affect the window.
use std::ffi::OsString;

/// At the very beginning of `main`: this process is a helper if it was started with our hidden argument. Then its work is
/// done here and the exit code returned.
pub fn run_if_requested(args: &[OsString]) -> Option<i32> {
    let _ = args;
    None
}
