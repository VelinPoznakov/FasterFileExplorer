//! An update replaces the program, and on macOS nothing is replaced yet. No request is sent, and no file is read or written.
use crate::{ByHand, Inactive, Outcome, Start, Status};
use std::ffi::OsString;

pub fn at_start(_: &[OsString]) -> Start {
    Start::Continue(None)
}

pub fn first_frame() {}

pub fn window_closed() {}

pub struct Updater(());

impl Updater {
    pub fn new(_: bool, _: impl Fn() + Send + Sync + 'static) -> Self {
        Self(())
    }
    pub fn inactive(&self) -> Option<Inactive> {
        Some(Inactive::NotSetUp)
    }
    pub fn status(&self) -> Status {
        Status::Done(Outcome::Unavailable(Inactive::NotSetUp))
    }
    pub fn last_checked(&self) -> Option<u64> {
        None
    }
    pub fn signed_long_ago(&self) -> Option<u64> {
        None
    }
    pub fn take_news(&self) -> Option<ByHand> {
        None
    }
    pub fn check_now(&mut self) {}
    pub fn download_now(&mut self) {}
    pub fn set_automatic(&mut self, _: bool) {}
}
