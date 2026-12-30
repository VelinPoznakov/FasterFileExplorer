//! What the program needs from macOS itself besides `fx_shell`, under the names of the Windows module.
use eframe::egui::Color32;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSWorkspace;
use objc2_foundation::NSLocale;

/// The title bar has the colours of the system.
pub fn color_title_bar(_: isize, _: Color32, _: Color32, _: Color32) {}

/// There is no COM.
pub fn keep_com_loaded() {}

/// Bulgarian is the first of the languages that the user prefers.
pub fn speaks_bulgarian() -> bool {
    autoreleasepool(|_| {
        let first = NSLocale::preferredLanguages().firstObject();
        first.is_some_and(|l| l.to_string().split(['-', '_']).next() == Some("bg"))
    })
}

/// Decimal and thousands separator from the regional settings; `None` = digits are not grouped.
pub fn separators() -> (char, Option<char>) {
    autoreleasepool(|_| {
        let locale = NSLocale::currentLocale();
        let first = |text: String| text.chars().next();
        let decimal = first(locale.decimalSeparator().to_string());
        let thousands = first(locale.groupingSeparator().to_string());
        (decimal.unwrap_or('.'), thousands)
    })
}

/// Unless "Reduce motion" is on in the accessibility settings.
pub fn animations() -> bool {
    autoreleasepool(|_| !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_answers() {
        let _ = (speaks_bulgarian(), animations());
        let (decimal, thousands) = separators();
        assert!(!decimal.is_alphanumeric());
        assert_ne!(Some(decimal), thousands);
    }
}
