//! Windows shell integration (COM). Window handles are passed as `isize` so callers need no `windows` types.
//! Threading: functions marked UI-THREAD must run on the thread owning the window; everything else is thread-safe and
//! handles its own COM apartment.
pub mod clipboard;
pub mod context_menu;
pub mod drag;
pub mod helper;
mod host;
pub mod images;
pub mod launch;
mod lifetime;
mod monitor;
pub mod ops;
pub mod places;
pub mod register;
pub mod system;
pub mod taskbar;
pub mod thumbnail;
mod util;

/// UI-THREAD, once, before the window is created: OleInitialize for clipboard and drag & drop. Also lets shell extensions
/// ask for the process to stay alive (`context_menu::busy`).
pub fn init_ui_thread() -> Result<(), String> {
    lifetime::offer();
    // SAFETY: stays initialised for the life of the process, hence no matching OleUninitialize.
    unsafe { windows::Win32::System::Ole::OleInitialize(None) }.map_err(|e| util::message(&e))
}
