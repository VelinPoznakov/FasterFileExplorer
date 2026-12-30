//! Text must get from the app to other programs and back. Everything else is tested without a real window, which would
//! not notice if it did not. The clipboard of the user is not touched: a child process works with the window station that
//! Windows has for programs nobody sees, and each window station has its own clipboard.
#![cfg(windows)]
use eframe::egui::{Context, ViewportId};
use raw_window_handle::DisplayHandle;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
    GetUserObjectInformationW, HWINSTA, SetProcessWindowStation, SetThreadDesktop, UOI_NAME,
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
        // The clipboard of the user is that of "WinSta0".
        let name = name_of(GetProcessWindowStation().unwrap());
        assert!(name.starts_with("Service-"), "{name}");
        let flags = DESKTOP_CONTROL_FLAGS(0);
        let desktop = CreateDesktopW(w!("test"), PCWSTR::null(), None, flags, ALL, None).unwrap();
        SetThreadDesktop(desktop).unwrap();
    }
    let display = DisplayHandle::windows();
    let root = ViewportId::ROOT;
    let mut window = egui_winit::State::new(Context::default(), root, &display, None, None, None);

    // The clipboard may still hold the text of an earlier run.
    let path = format!(r"C:\Снимки\日本語 👍 {}", std::process::id());
    window.set_clipboard_text(path.clone());
    assert_eq!(text_for_others(), Some(path));

    let other = format!("from elsewhere {}", std::process::id());
    fx_shell::clipboard::set_text(&other).unwrap();
    assert_eq!(window.clipboard_text(), Some(other));
    println!("all of it was tried");
}

fn name_of(station: HWINSTA) -> String {
    let mut name = [0u16; 128];
    // SAFETY: the buffer is passed with its size in bytes and keeps a zero at its end.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            (size_of_val(&name) - 2) as u32,
            None,
        )
        .unwrap();
        PCWSTR(name.as_ptr()).to_string().unwrap()
    }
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
