//! Opening files to read them. What is only in the cloud is never downloaded by that.
#[cfg_attr(windows, path = "read/windows.rs")]
#[cfg_attr(target_os = "macos", path = "read/macos.rs")]
mod system;

use std::io;

#[cfg(target_os = "macos")]
pub(crate) use system::SF_DATALESS;
pub(crate) use system::{is_cloud_only, open, open_sequential, without_downloads};

pub(crate) fn cloud_only() -> io::Error {
    io::Error::other("The file is available online only")
}
