//! Signed automatic updates. No user interface in here, so that everything can be tested without a window.
use std::ffi::OsString;

/// What the window should tell the user after the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Updated {
        version: String,
        notes: Vec<String>,
    },
    /// The new version did not start; this one is running again.
    RolledBack {
        failed: String,
    },
}

/// What to do with this start of the program.
#[derive(Debug)]
pub enum Start {
    Continue(Option<Notice>),
    /// Another version has taken over.
    Exit,
}

/// Before anything else in `main`: finish or undo a prepared update. Never blocks a normal start noticeably.
pub fn at_start(args: &[OsString]) -> Start {
    let _ = args;
    Start::Continue(None)
}
