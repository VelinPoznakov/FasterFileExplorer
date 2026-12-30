//! macOS, under the same names as on Windows. What does not work yet says so.
pub mod clipboard;
pub mod launch;
pub mod ops;
pub mod places;
pub mod system;
mod unsupported;

pub use unsupported::{context_menu, drag, helper, images, register, taskbar, thumbnail};

pub(crate) use system::monitors;

const NOT_YET: &str = "This is not available on macOS yet.";
