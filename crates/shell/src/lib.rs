//! Windows shell integration (COM), and its counterpart on macOS (`mac`) under the same names. Window handles are passed as
//! `isize` so callers need no `windows` types.
//! Threading: functions marked UI-THREAD must run on the thread owning the window; everything else is thread-safe and
//! handles its own COM apartment.
pub mod bin_limit;
#[cfg(windows)]
pub mod clipboard;
#[cfg(windows)]
pub mod context_menu;
#[cfg(windows)]
pub mod drag;
#[cfg(windows)]
pub mod helper;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub mod images;
#[cfg(windows)]
pub mod launch;
#[cfg(windows)]
mod lifetime;
#[cfg(target_os = "macos")]
mod mac;
mod monitor;
#[cfg(windows)]
pub mod ops;
#[cfg(windows)]
pub mod places;
#[cfg(windows)]
pub mod register;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
pub mod taskbar;
#[cfg(windows)]
pub mod thumbnail;
mod types;
#[cfg(windows)]
mod util;

#[cfg(target_os = "macos")]
pub use mac::{
    clipboard, context_menu, drag, helper, images, launch, ops, places, register, system, taskbar,
    thumbnail,
};

/// UI-THREAD, once, before the window is created: OleInitialize for clipboard and drag & drop. Also lets shell extensions
/// ask for the process to stay alive (`context_menu::busy`).
#[cfg(windows)]
pub fn init_ui_thread() -> Result<(), String> {
    lifetime::offer();
    // SAFETY: stays initialised for the life of the process, hence no matching OleUninitialize.
    unsafe { windows::Win32::System::Ole::OleInitialize(None) }.map_err(|e| util::message(&e))
}

/// Nothing to prepare here.
#[cfg(target_os = "macos")]
pub fn init_ui_thread() -> Result<(), String> {
    Ok(())
}
