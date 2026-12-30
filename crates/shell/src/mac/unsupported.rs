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

pub mod drag {
    use crate::mac::NOT_YET;
    pub use crate::types::{Decide, DragResult, DropAction, DropEvent};
    use std::path::PathBuf;
    use std::sync::Arc;

    pub fn drag_out(_: isize, _: &[PathBuf]) -> Result<DragResult, String> {
        Err(NOT_YET.into())
    }

    pub struct DropTarget(());

    impl DropTarget {
        pub fn register(
            _: isize,
            _: Decide,
            _: Arc<dyn Fn(DropEvent) + Send + Sync>,
        ) -> Result<Self, String> {
            Err(NOT_YET.into())
        }
    }
}

pub mod helper {
    use std::ffi::OsString;

    /// There are no helper processes.
    pub fn run_if_requested(_: &[OsString]) -> Option<i32> {
        None
    }
}

pub mod images {
    pub use crate::types::{Image, ImageKey};
    use fx_core::ops::Wake;
    use parking_lot::Mutex;

    /// Finds no image for anything, so that the program draws its own pictures.
    pub struct ImageLoader {
        asked: Mutex<Vec<ImageKey>>,
        wake: Wake,
    }

    impl ImageLoader {
        pub fn new(wake: Wake) -> Self {
            Self {
                asked: Mutex::default(),
                wake,
            }
        }
        pub fn request(&self, key: ImageKey) {
            self.asked.lock().push(key);
            (self.wake)();
        }
        pub fn clear_pending(&self) {}
        pub fn poll(&self) -> Vec<(ImageKey, Option<Image>)> {
            let asked = std::mem::take(&mut *self.asked.lock());
            asked.into_iter().map(|key| (key, None)).collect()
        }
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

pub mod taskbar {
    pub use crate::types::Progress;

    pub struct Button(());

    impl Button {
        pub fn new(_: isize) -> Self {
            Self(())
        }
        pub fn show(&self, _: Progress) {}
    }

    pub fn call_user(_: isize) {}
}

pub mod thumbnail {
    pub fn is_supported(_: &str) -> bool {
        false
    }
}
