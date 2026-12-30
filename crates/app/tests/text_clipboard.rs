//! Text must get from the app to other programs and back. Everything else is tested without a real window, which would
//! not notice if it did not. The clipboard of the user is not touched: a child process works with a window station of its
//! own, and each of those has its own clipboard.
#![cfg(windows)]
use eframe::egui::{Context, ViewportId};
use raw_window_handle::DisplayHandle;
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
    SetProcessWindowStation, SetThreadDesktop,
};
use windows::core::{PCWSTR, w};

const CHILD: &str = "FX_OWN_WINDOW_STATION";

#[test]
fn text_gets_to_other_programs_and_back() {
    if std::env::var_os(CHILD).is_some() {
        return with_own_clipboard();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "text_gets_to_other_programs_and_back",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() && said.contains("all of it was tried"),
        "{said}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn with_own_clipboard() {
    const ALL: u32 = 0x1000_0000;
    // SAFETY: plain calls; this thread has no windows yet. Both objects are kept until the process ends.
    unsafe {
        let station = CreateWindowStationW(PCWSTR::null(), 0, ALL, None).unwrap();
        SetProcessWindowStation(station).unwrap();
        // Otherwise it would be the clipboard of the user.
        assert_eq!(GetProcessWindowStation().unwrap(), station);
        let flags = DESKTOP_CONTROL_FLAGS(0);
        let desktop = CreateDesktopW(w!("test"), PCWSTR::null(), None, flags, ALL, None).unwrap();
        SetThreadDesktop(desktop).unwrap();
    }
    assert_eq!(text_for_others(), None, "a new clipboard is empty");
    let display = DisplayHandle::windows();
    let root = ViewportId::ROOT;
    let mut window = egui_winit::State::new(Context::default(), root, &display, None, None, None);

    let path = r"C:\Снимки\日本語 👍";
    window.set_clipboard_text(path.into());
    assert_eq!(text_for_others().as_deref(), Some(path));

    fx_shell::clipboard::set_text("from elsewhere").unwrap();
    assert_eq!(window.clipboard_text().as_deref(), Some("from elsewhere"));
    println!("all of it was tried");
}

/// What another program would paste.
fn text_for_others() -> Option<String> {
    const UNICODE_TEXT: u32 = 13;
    // SAFETY: the memory belongs to the clipboard, which stays open while it is read; the text ends with a zero.
    unsafe {
        OpenClipboard(None).unwrap();
        let text = GetClipboardData(UNICODE_TEXT).ok().map(|data| {
            let memory = HGLOBAL(data.0);
            let text = PCWSTR(GlobalLock(memory).cast()).to_string().unwrap();
            let _ = GlobalUnlock(memory);
            text
        });
        CloseClipboard().unwrap();
        text
    }
}
