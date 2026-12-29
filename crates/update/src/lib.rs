//! Signed automatic updates. No user interface in here, so that everything can be tested without a window.
//!
//! * `manifest`: the signed text that describes the newest version, and what follows from it;
//! * `http`, `network`: reading it through Windows, and what the connection costs;
//! * `stage`: looking for a new version and downloading it into our own folder;
//! * `switch`: replacing the program at a start, and going back when the new version does not show its window;
//! * `state`: what is remembered between starts;
//! * `worker`: the thread that looks once a day.
pub mod config;
pub mod http;
pub mod manifest;
pub mod network;
pub mod stage;
pub mod state;
pub mod switch;
mod win;
pub mod worker;

#[cfg(test)]
mod server;
#[cfg(test)]
mod testing;

pub use config::{Config, Inactive};
pub use manifest::Version;
pub use stage::{Obstacle, Outcome};
pub use switch::{Notice, Start, first_frame, window_closed};
pub use worker::{ByHand, Status, Updater};

use std::ffi::OsString;

/// Before anything else in `main`: finish or undo a prepared update. Never blocks a normal start noticeably.
pub fn at_start(args: &[OsString]) -> Start {
    #[cfg(feature = "rehearsal")]
    if std::hint::black_box(option_env!("FFE_REHEARSAL_BREAK")).is_some() {
        std::process::exit(9);
    }
    switch::at_start(&Config::of_this_program(), args)
}
