pub use crate::monitor::visible_window_rect;
use crate::util::{Apartment, from_buf, hwnd, reg_dword, wide};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::LazyLock;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS,
};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx,
};
use windows::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

fn split(ticks: u64) -> FILETIME {
    FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    }
}

/// Local wall-clock time, using the daylight-saving rules in force at that moment.
fn local_time(filetime: u64) -> Option<SYSTEMTIME> {
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: all pointers refer to live locals; no time zone given = the current one.
    unsafe {
        FileTimeToSystemTime(&split(filetime), &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTimeEx(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

/// Date + time in the user's locale and time zone, short format ("29.12.2026 13:37"). "" for 0.
pub fn format_time(filetime: u64) -> String {
    if filetime == 0 {
        return String::new();
    }
    let Some(local) = local_time(filetime) else {
        return String::new();
    };
    let (mut date, mut time) = ([0u16; 80], [0u16; 80]);
    // SAFETY: buffers are passed with their lengths; a null locale name means the user's default.
    unsafe {
        GetDateFormatEx(
            PCWSTR::null(),
            DATE_SHORTDATE,
            Some(&local),
            PCWSTR::null(),
            Some(&mut date),
            PCWSTR::null(),
        );
        GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            Some(&local),
            PCWSTR::null(),
            Some(&mut time),
        );
    }
    let mut out = from_buf(&date).to_string_lossy().into_owned();
    out.push(' ');
    out.push_str(&from_buf(&time).to_string_lossy());
    out
}

/// Offset from UTC in seconds that applied locally at `filetime`.
fn offset_at(filetime: u64) -> Option<i32> {
    let local = local_time(filetime)?;
    let mut ft = FILETIME::default();
    // SAFETY: pointers to live locals.
    unsafe { SystemTimeToFileTime(&local, &mut ft) }.ok()?;
    let local = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    // SYSTEMTIME has millisecond resolution, so round to whole seconds.
    let diff = local as i64 - filetime as i64;
    Some((diff as f64 / 1e7).round() as i32)
}

/// Current local offset from UTC in seconds.
pub fn utc_offset_secs() -> i32 {
    offset_at(fx_core::format::now_filetime()).unwrap_or(0)
}

/// Shell type name ("Text Document") by extension only, no file access. Cached, thread-safe.
pub fn type_name(ext: &str, is_dir: bool) -> String {
    static FILES: LazyLock<RwLock<HashMap<String, String>>> = LazyLock::new(RwLock::default);
    static FOLDER: LazyLock<String> = LazyLock::new(|| query_type_name("folder", true));
    if is_dir {
        return FOLDER.clone();
    }
    if let Some(name) = FILES.read().get(ext) {
        return name.clone();
    }
    let name = query_type_name(
        &if ext.is_empty() {
            "file".to_owned()
        } else {
            format!("file.{ext}")
        },
        false,
    );
    let mut cache = FILES.write();
    // Folders full of unique "extensions" must not grow the cache without bound.
    if cache.len() >= 8192 {
        cache.clear();
    }
    cache.insert(ext.to_owned(), name.clone());
    name
}

fn query_type_name(file: &str, is_dir: bool) -> String {
    let _com = Apartment::enter();
    let mut info = SHFILEINFOW::default();
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    // SAFETY: `info` is a live structure of the size passed; USEFILEATTRIBUTES means the name is never opened.
    let ok = unsafe {
        SHGetFileInfoW(
            &HSTRING::from(file),
            attrs,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        )
    };
    let name = from_buf(&info.szTypeName).to_string_lossy().into_owned();
    if ok != 0 && !name.is_empty() {
        return name;
    }
    match file.split_once('.') {
        _ if is_dir => "File folder".to_owned(),
        Some((_, ext)) => format!("{} File", ext.to_uppercase()),
        None => "File".to_owned(),
    }
}

/// Apps use dark mode.
pub fn dark_mode() -> bool {
    let key = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    reg_dword(HKEY_CURRENT_USER, key, "AppsUseLightTheme") == Some(0)
}

/// Accent colour (r, g, b).
pub fn accent_color() -> (u8, u8, u8) {
    reg_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\DWM",
        "AccentColor",
    )
    .or_else(|| {
        let key = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
        reg_dword(HKEY_CURRENT_USER, key, "AccentColorMenu")
    })
    .map_or((0, 120, 212), |abgr| {
        (abgr as u8, (abgr >> 8) as u8, (abgr >> 16) as u8)
    })
}

/// UI-THREAD. Match the native title bar to the theme.
pub fn set_title_bar_dark(window: isize, dark: bool) {
    let on = BOOL::from(dark);
    // SAFETY: the attribute is a BOOL and its size is passed; an invalid window only yields an error, which is harmless.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd(window),
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const on).cast(),
            size_of::<BOOL>() as u32,
        )
    };
}

fn read_font(file: &str) -> Option<Vec<u8>> {
    std::fs::read(crate::util::windows_dir().join("Fonts").join(file)).ok()
}

/// UI font files installed with Windows (Segoe UI Variable / Segoe UI, then symbol and CJK fallbacks), read as bytes.
/// In the order of preference; only the first face of a collection is meant.
pub fn ui_fonts() -> Vec<(String, Vec<u8>)> {
    // Segoe UI itself stays as a fallback: the variable version lacks Arabic, Hebrew and others.
    const FONTS: [(&str, &str); 9] = [
        ("Segoe UI Variable", "SegUIVar.ttf"),
        ("Segoe UI", "segoeui.ttf"),
        ("Segoe UI Symbol", "seguisym.ttf"),
        ("Segoe UI Emoji", "seguiemj.ttf"),
        ("Microsoft YaHei", "msyh.ttc"),
        ("Yu Gothic", "YuGothR.ttc"),
        ("Malgun Gothic", "malgun.ttf"),
        ("Leelawadee UI", "LeelawUI.ttf"),
        ("Nirmala UI", "Nirmala.ttc"),
    ];
    FONTS
        .iter()
        .filter_map(|(name, file)| Some(((*name).to_owned(), read_font(file)?)))
        .collect()
}

/// Icon font for toolbar glyphs: Segoe Fluent Icons (Windows 11), else Segoe MDL2 Assets. Both share the code points.
pub fn icon_font() -> Option<Vec<u8>> {
    read_font("SegoeIcons.ttf").or_else(|| read_font("segmdl2.ttf"))
}

/// Plain system message box for start-up failures.
pub fn fatal_message(text: &str) {
    // SAFETY: valid NUL-terminated strings; blocks until the user closes the box.
    unsafe {
        let text = wide(text);
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("Faster File Explorer"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::format::{filetime_from_unix, now_filetime};

    #[test]
    fn times() {
        assert_eq!(format_time(0), "");
        assert_eq!(format_time(u64::MAX), "");
        let s = format_time(filetime_from_unix(1_798_551_420));
        assert!(
            s.contains("26") && s.contains(':') || s.contains('.'),
            "{s}"
        );
        // Offset is a multiple of 15 minutes for every current time zone.
        for t in [
            now_filetime(),
            filetime_from_unix(1_767_225_600),
            filetime_from_unix(1_782_864_000),
        ] {
            let off = offset_at(t).unwrap();
            assert!(off % 900 == 0 && off.abs() <= 14 * 3600, "{off}");
        }
    }

    #[test]
    fn type_names() {
        let txt = type_name("txt", false);
        assert!(!txt.is_empty());
        assert_eq!(txt, type_name("txt", false));
        assert!(!type_name("", false).is_empty());
        assert!(type_name("qqzzy", false).to_uppercase().contains("QQZZY"));
        assert_ne!(type_name("", true), type_name("", false));
    }

    #[test]
    fn type_names_from_threads() {
        let threads: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(|| ["png", "rs", "zip"].map(|e| type_name(e, false))))
            .collect();
        let all: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(all.windows(2).all(|w| w[0] == w[1]));
    }

    #[test]
    fn fonts() {
        let fonts = ui_fonts();
        assert!(
            fonts
                .first()
                .is_some_and(|f| f.0.starts_with("Segoe UI") && f.1.len() > 1000)
        );
        assert!(icon_font().is_some());
    }

    #[test]
    fn theme() {
        let _ = (dark_mode(), accent_color());
    }
}
