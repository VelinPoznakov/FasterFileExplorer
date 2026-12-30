use super::Script;
use std::path::PathBuf;

pub fn folder() -> Option<PathBuf> {
    Some("/System/Library/Fonts".into())
}

/// San Francisco, the font of the system.
pub const TEXT: [&str; 2] = ["SFNS.ttf", "Helvetica.ttc"];
pub const MONOSPACE: [&str; 2] = ["SFNSMono.ttf", "Menlo.ttc"];
/// The symbols of macOS have no fixed code points; `icons` has plain text instead.
pub const ICONS: [&str; 0] = [];

/// The last one has nearly everything, but is less beautiful.
pub const FALLBACKS: [Script; 9] = [
    (
        "SFHebrew.ttf",
        |c| matches!(c, 0x0590..=0x05FF | 0xFB1D..=0xFB4F),
    ),
    (
        "SFArabic.ttf",
        |c| matches!(c, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF),
    ),
    ("ThonburiUI.ttc", |c| matches!(c, 0x0E00..=0x0E7F)),
    ("Kohinoor.ttc", |c| matches!(c, 0x0900..=0x097F)),
    ("Apple Symbols.ttf", |c| matches!(c, 0x2000..=0x2BFF)),
    // Hangul
    (
        "AppleSDGothicNeo.ttc",
        |c| matches!(c, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF),
    ),
    // Kana
    (
        "Hiragino Sans GB.ttc",
        |c| matches!(c, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF61..=0xFF9F),
    ),
    // Ideographs, Bopomofo, CJK punctuation, full-width forms
    ("Hiragino Sans GB.ttc", |c| {
        matches!(c, 0x2E80..=0x303F | 0x3100..=0x312F | 0x3190..=0x31EF | 0x3200..=0x9FFF | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFEF | 0x20000..=0x3FFFF)
    }),
    ("Supplemental/Arial Unicode.ttf", |_| false),
];
