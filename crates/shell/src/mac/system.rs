use crate::monitor::Monitor;
pub use crate::monitor::visible_window_rect;
use objc2::rc::{Retained, autoreleasepool};
use objc2_core_foundation::{CFString, CFUserNotification};
use objc2_core_graphics::{CGDisplayBounds, CGError, CGGetActiveDisplayList};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSString, NSTimeZone, NSUserDefaults,
};

/// Date + time in the user's locale and time zone, short format ("29.12.2026 13:37"). "" for 0.
pub fn format_time(filetime: u64) -> String {
    /// Seconds from 1601, where FILETIME begins, to 2001, where NSDate does.
    const TO_2001: f64 = 12_622_780_800.0;
    thread_local! {
        // Takes long to make, compared to its use.
        static FORMAT: Retained<NSDateFormatter> = {
            let format = NSDateFormatter::new();
            format.setDateStyle(NSDateFormatterStyle::ShortStyle);
            format.setTimeStyle(NSDateFormatterStyle::ShortStyle);
            format
        };
    }
    // Windows knows no later time either.
    if filetime == 0 || filetime > i64::MAX as u64 {
        return String::new();
    }
    let seconds = (filetime / fx_core::date::TICKS_PER_SEC) as f64 - TO_2001;
    autoreleasepool(|_| {
        let date = NSDate::dateWithTimeIntervalSinceReferenceDate(seconds);
        FORMAT.with(|f| f.stringFromDate(&date).to_string())
    })
}

/// Current local offset from UTC in seconds.
pub fn utc_offset_secs() -> i32 {
    autoreleasepool(|_| NSTimeZone::localTimeZone().secondsFromGMT() as i32)
}

fn setting(name: &str) -> Option<String> {
    autoreleasepool(|_| {
        let all = NSUserDefaults::standardUserDefaults();
        let value = all.stringForKey(&NSString::from_str(name))?;
        Some(value.to_string())
    })
}

/// Apps use dark mode.
pub fn dark_mode() -> bool {
    setting("AppleInterfaceStyle").is_some_and(|s| s == "Dark")
}

/// Accent colour (r, g, b).
pub fn accent_color() -> (u8, u8, u8) {
    accent(setting("AppleAccentColor").as_deref())
}

/// The numbers under which macOS stores the choice. Nothing is stored for "Multicolour", where programs decide.
fn accent(stored: Option<&str>) -> (u8, u8, u8) {
    match stored {
        Some("-1") => (140, 140, 140),
        Some("0") => (255, 82, 87),
        Some("1") => (247, 130, 27),
        Some("2") => (255, 198, 0),
        Some("3") => (98, 186, 70),
        Some("5") => (165, 80, 167),
        Some("6") => (247, 79, 158),
        _ => (0, 122, 255),
    }
}

/// The title bar follows the system.
pub fn set_title_bar_dark(_: isize, _: bool) {}

/// The screens in points, from the top left corner of the main one: the units of windows.
pub(crate) fn monitors() -> Vec<Monitor> {
    let mut ids = [0; 16];
    let mut count = 0;
    // SAFETY: the list is passed with its length, and the number is a live local.
    let result = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if result != CGError::Success {
        return Vec::new();
    }
    let monitor = |id: &u32| {
        let area = CGDisplayBounds(*id);
        let (left, top) = (area.origin.x as f32, area.origin.y as f32);
        Monitor {
            left,
            top,
            right: left + area.size.width as f32,
            bottom: top + area.size.height as f32,
            scale: 1.0,
        }
    };
    ids.iter().take(count as usize).map(monitor).collect()
}

/// Plain system message box for start-up failures.
pub fn fatal_message(text: &str) {
    eprintln!("{text}");
    let title = CFString::from_static_str("Faster File Explorer");
    let mut answer = 0;
    // SAFETY: all strings and the number for the answer live until the user closes the box; missing titles of buttons mean
    // a single "OK".
    unsafe {
        CFUserNotification::display_alert(
            0.0,
            0,
            None,
            None,
            None,
            Some(&title),
            Some(&CFString::from_str(text)),
            None,
            None,
            None,
            &mut answer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fx_core::format::filetime_from_unix;

    #[test]
    fn times() {
        assert_eq!(format_time(0), "");
        assert_eq!(format_time(u64::MAX), "");
        // In the middle of the year, so that no time zone changes it.
        let text = format_time(filetime_from_unix(1_782_864_000));
        assert!(text.contains("26") && text.contains(':'), "{text}");
        let early = format_time(filetime_from_unix(0) - 1);
        assert!(early.contains("69") || early.contains("70"), "{early}");
        let offset = utc_offset_secs();
        assert!(offset % 900 == 0 && offset.abs() <= 14 * 3600, "{offset}");
    }

    #[test]
    fn look() {
        let _ = (dark_mode(), accent_color());
        assert_eq!(accent(None), accent(Some("4")));
        assert_ne!(accent(None), accent(Some("0")));
        assert!(setting("There is no such setting").is_none());
    }

    #[test]
    fn screens() {
        // A computer without a screen has none.
        assert!(
            monitors()
                .iter()
                .all(|m| m.right > m.left && m.bottom > m.top)
        );
    }
}
