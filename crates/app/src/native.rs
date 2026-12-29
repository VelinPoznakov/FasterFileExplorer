//! What the program needs from Windows itself besides the shell: colours of the title bar, whether the user wants animations,
//! and COM staying loaded.
use eframe::egui::Color32;
use std::sync::Once;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetUserDefaultUILanguage, LOCALE_SDECIMAL, LOCALE_STHOUSAND,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DwmSetWindowAttribute,
};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::SystemServices::LANG_BULGARIAN;
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::{BOOL, PCWSTR};

fn colorref(c: Color32) -> COLORREF {
    COLORREF(u32::from(c.r()) | u32::from(c.g()) << 8 | u32::from(c.b()) << 16)
}

/// UI THREAD. Windows 10 does not know these attributes and keeps its own colours.
pub fn color_title_bar(window: isize, caption: Color32, text: Color32, border: Color32) {
    for (attribute, color) in [
        (DWMWA_CAPTION_COLOR, caption),
        (DWMWA_TEXT_COLOR, text),
        (DWMWA_BORDER_COLOR, border),
    ] {
        let value = colorref(color);
        // SAFETY: the value lives until the call returns and its size is passed; a stale window only makes the call fail.
        let _ = unsafe {
            DwmSetWindowAttribute(
                HWND(window as *mut _),
                attribute,
                (&raw const value).cast(),
                size_of::<COLORREF>() as u32,
            )
        };
    }
}

/// Workers come and go, and each has COM only for itself. When the last of them leaves, Windows unloads the libraries of the
/// shell, even if a thread without COM of its own is still inside one of them. This keeps them loaded until the end.
pub fn keep_com_loaded() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: no preconditions. The cookie is not needed, because this is never taken back.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// Windows itself speaks Bulgarian to this user.
pub fn speaks_bulgarian() -> bool {
    const PRIMARY_LANGUAGE: u16 = 0x3ff;
    // SAFETY: no preconditions.
    let id = unsafe { GetUserDefaultUILanguage() };
    u32::from(id & PRIMARY_LANGUAGE) == LANG_BULGARIAN
}

/// Decimal and thousands separator from the regional settings; `None` = digits are not grouped.
pub fn separators() -> (char, Option<char>) {
    let read = |what: u32| {
        let mut text = [0u16; 8];
        // SAFETY: the buffer is passed with its length; a null name means the user's settings.
        let len = unsafe { GetLocaleInfoEx(PCWSTR::null(), what, Some(&mut text)) };
        let len = usize::try_from(len).unwrap_or(0).saturating_sub(1);
        char::decode_utf16(text.iter().copied().take(len))
            .next()?
            .ok()
    };
    (read(LOCALE_SDECIMAL).unwrap_or('.'), read(LOCALE_STHOUSAND))
}

/// "Animation effects" in the accessibility settings of Windows.
pub fn animations() -> bool {
    let mut on = BOOL::from(true);
    // SAFETY: this query writes one BOOL.
    let known = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    known.is_err() || on.as_bool()
}
