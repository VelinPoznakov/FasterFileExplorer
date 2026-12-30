//! Signed automatic updates. No user interface in here, so that everything can be tested without a window.
//!
//! * `manifest`: the signed text that describes the newest version, and what follows from it;
//! * `http`, `network`: reading it through Windows, and what the connection costs;
//! * `stage`: looking for a new version and downloading it into our own folder;
//! * `switch`: replacing the program at a start, and going back when the new version does not show its window;
//! * `state`: what is remembered between starts;
//! * `worker`: the thread that looks once a day.
//!
//! All this is for Windows; on macOS there are no updates yet (`unsupported`).
#[cfg(windows)]
pub mod config;
#[cfg(windows)]
pub mod http;
pub mod manifest;
#[cfg(windows)]
pub mod network;
mod report;
#[cfg(windows)]
pub mod stage;
#[cfg(windows)]
pub mod state;
#[cfg(windows)]
pub mod switch;
#[cfg(not(windows))]
mod unsupported;
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub mod worker;

#[cfg(all(test, windows))]
mod server;
#[cfg(test)]
mod testing;

#[cfg(windows)]
pub use config::Config;
pub use manifest::Version;
pub use report::{ByHand, Inactive, Notice, Obstacle, Outcome, Start, Status};
#[cfg(windows)]
pub use switch::{first_frame, window_closed};
#[cfg(not(windows))]
pub use unsupported::{Updater, at_start, first_frame, window_closed};
#[cfg(windows)]
pub use worker::Updater;

#[cfg(windows)]
use std::ffi::OsString;

/// Before anything else in `main`: finish or undo a prepared update. Never blocks a normal start noticeably.
#[cfg(windows)]
pub fn at_start(args: &[OsString]) -> Start {
    #[cfg(feature = "rehearsal")]
    if std::hint::black_box(option_env!("FFE_REHEARSAL_BREAK")).is_some() {
        std::process::exit(9);
    }
    switch::at_start(&Config::of_this_program(), args)
}
