//! macOS. What only reads or asks the system to open something works. Whatever would change a file only says that this is not
//! possible yet: nothing is written before it has passed the same safety tests as on Windows.
pub mod clipboard;
pub mod drag;
mod icon;
pub mod images;
pub mod launch;
pub mod ops;
pub mod places;
pub mod system;
pub mod taskbar;
pub mod thumbnail;
mod unsupported;

pub use unsupported::{context_menu, helper, register};

pub(crate) use system::monitors;

const NOT_YET: &str = "This is not available on macOS yet.";
const NO_CHANGES_YET: &str = "Changing files is not available on macOS yet.";
