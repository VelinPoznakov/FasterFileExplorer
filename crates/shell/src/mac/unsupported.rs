//! What has no counterpart here yet. The program works without it.
pub mod context_menu {
    use crate::mac::NOT_YET;
    pub use crate::types::{MenuResult, MenuTarget};
    use crossbeam_channel::{Receiver, bounded};
    use fx_core::ops::Wake;

    pub fn show(_: MenuTarget, _: i32, _: i32, _: bool, wake: Wake) -> Receiver<MenuResult> {
        let (tx, rx) = bounded(1);
        let _ = tx.send(MenuResult::Failed(NOT_YET.into()));
        wake();
        rx
    }

    pub fn busy() -> bool {
        false
    }
}

pub mod helper {
    use std::ffi::OsString;

    /// There are no helper processes.
    pub fn run_if_requested(_: &[OsString]) -> Option<i32> {
        None
    }
}

pub mod register {
    use crate::mac::NOT_YET;
    pub use crate::types::Entry;
    use std::path::Path;

    pub fn entry(_: &Path) -> Entry {
        Entry::Off
    }

    pub fn add(_: &Path, _: &str) -> Result<(), String> {
        Err(NOT_YET.into())
    }

    pub fn remove() -> Result<(), String> {
        Ok(())
    }

    pub fn repair(_: &Path) {}
}
