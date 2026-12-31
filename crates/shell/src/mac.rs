//! macOS, under the same names as on Windows. What does not work yet says so.
pub mod clipboard;
pub mod drag;
mod eject;
mod icon;
pub mod images;
pub mod launch;
mod open_with;
pub mod ops;
pub mod places;
mod server;
pub mod system;
pub mod taskbar;
pub mod thumbnail;
mod unsupported;

pub use unsupported::{context_menu, helper, register};

pub(crate) use system::monitors;

const NOT_YET: &str = "This is not available on macOS yet.";
