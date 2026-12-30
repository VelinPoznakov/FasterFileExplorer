use super::Script;
use std::path::PathBuf;

pub fn folder() -> Option<PathBuf> {
    std::env::var_os("WINDIR").map(|d| PathBuf::from(d).join("Fonts"))
}

pub const TEXT: [&str; 2] = ["SegUIVar.ttf", "segoeui.ttf"];
pub const MONOSPACE: [&str; 2] = ["consola.ttf", "CascadiaMono.ttf"];
/// Segoe Fluent Icons (Windows 11), else Segoe MDL2 Assets. Both share the code points.
pub const ICONS: [&str; 2] = ["SegoeIcons.ttf", "segmdl2.ttf"];

/// In the order of size, which is the order in which they are tried for unknown characters.
pub const FALLBACKS: [Script; 8] = [
    ("LeelawUI.ttf", |c| {
        // Thai, Lao, Khmer, Buginese
        matches!(c, 0x0E00..=0x0EFF | 0x1780..=0x17FF | 0x19E0..=0x19FF | 0x1A00..=0x1A1F)
    }),
    ("segoeui.ttf", |c| {
        // Hebrew, Arabic, Armenian, Georgian and their presentation forms
        matches!(c, 0x0530..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0x10A0..=0x10FF
            | 0xFB13..=0xFDFF | 0xFE70..=0xFEFF)
    }),
    ("seguisym.ttf", |c| matches!(c, 0x2000..=0x2BFF)),
    // From Devanagari to Sinhala
    (
        "Nirmala.ttc",
        |c| matches!(c, 0x0900..=0x0DFF | 0x1CD0..=0x1CFF | 0xA8E0..=0xA8FF),
    ),
    ("seguiemj.ttf", |c| matches!(c, 0x1F000..=0x1FBFF)),
    // Hangul
    (
        "malgun.ttf",
        |c| matches!(c, 0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF),
    ),
    // Kana
    (
        "YuGothR.ttc",
        |c| matches!(c, 0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF61..=0xFF9F),
    ),
    // Ideographs, Bopomofo, CJK punctuation, full-width forms
    ("msyh.ttc", |c| {
        matches!(c, 0x2E80..=0x303F | 0x3100..=0x312F | 0x3190..=0x31EF | 0x3200..=0x9FFF | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFEF | 0x20000..=0x3FFFF)
    }),
];
