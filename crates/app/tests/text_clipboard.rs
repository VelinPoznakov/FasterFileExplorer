//! Text must get from the app to other programs and back, and files that were cut must stay on the clipboard until they are pasted. Everything else is tested without a real window, which would
//! not notice if it did not. The clipboard of the user is not touched: a child process works with the window station that
//! Windows has for programs nobody sees, and each window station has its own clipboard.
#![cfg(windows)]
use eframe::egui::{Context, ViewportId};
use raw_window_handle::DisplayHandle;
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS, GetProcessWindowStation,
    GetUserObjectInformationW, HWINSTA, SetProcessWindowStation, SetThreadDesktop, UOI_NAME,
};
use windows::core::{PCWSTR, w};

const CHILD: &str = "FX_OWN_WINDOW_STATION";

#[test]
fn text_gets_to_other_programs_and_back() {
    with_own_clipboard("text_gets_to_other_programs_and_back", text_there_and_back);
}

#[test]
fn a_finished_cut_takes_only_itself_off_the_clipboard() {
    with_own_clipboard(
        "a_finished_cut_takes_only_itself_off_the_clipboard",
        cut_while_pasting,
    );
}

/// Run `work` in another process, which runs the test of this name again.
fn with_own_clipboard(test: &str, work: fn()) {
    if std::env::var_os(CHILD).is_some() {
        leave_the_users_clipboard();
        work();
        println!("all of it was tried");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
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

fn leave_the_users_clipboard() {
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
}

fn text_there_and_back() {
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
}

fn cut_while_pasting() {
    use fx_shell::clipboard::{finish_cut, get_files, set_files};
    // SAFETY: once, on the only thread that works with the clipboard.
    unsafe { OleInitialize(None) }.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files = ["a", "b"].map(|n| dir.path().join(n));
    for file in &files {
        std::fs::write(file, "x").unwrap();
    }
    let [a, b] = files.map(|f| vec![f]);
    // Only the names: Windows writes out the short names that the path of the temporary folder may have.
    let on_clipboard = || {
        let clip = get_files()?;
        let names = clip.paths.iter().filter_map(|p| p.file_name());
        let names: Vec<_> = names.map(|n| n.to_string_lossy().into_owned()).collect();
        Some((names.join(" "), clip.cut.is_some()))
    };

    // Something else is cut or copied while the first files are still being moved.
    for cut in [true, false] {
        set_files(&a, true).unwrap();
        let first = get_files().unwrap().cut.unwrap();
        set_files(&b, cut).unwrap();
        finish_cut(first);
        assert_eq!(on_clipboard(), Some(("b".into(), cut)));
        // It has been looked at for pasting by now.
        finish_cut(first);
        assert_eq!(on_clipboard(), Some(("b".into(), cut)));
    }
    set_files(&b, true).unwrap();
    let second = get_files().unwrap().cut.unwrap();
    finish_cut(second);
    assert_eq!(on_clipboard(), None);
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
