//! Toolbar glyphs from Segoe Fluent Icons, with plain text fallbacks when the font is missing.
use eframe::egui::{Align2, Color32, FontFamily, FontId, Painter, Pos2};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once the icon font has been installed into the egui context.
static AVAILABLE: AtomicBool = AtomicBool::new(false);

pub fn set_available(on: bool) {
    AVAILABLE.store(on, Ordering::Relaxed);
}

pub const FAMILY: &str = "icons";

macro_rules! icons {
    ($($name:ident = $glyph:literal, $fallback:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Icon { $($name),* }
        impl Icon {
            pub fn text(self) -> &'static str {
                let fluent = AVAILABLE.load(Ordering::Relaxed);
                match self { $(Self::$name => if fluent { $glyph } else { $fallback }),* }
            }
            #[cfg(test)]
            const ALL: &'static [Icon] = &[$(Icon::$name),*];
        }
    };
}

icons! {
    Back = "\u{E72B}", "<";
    Forward = "\u{E72A}", ">";
    Up = "\u{E74A}", "^";
    Refresh = "\u{E72C}", "R";
    Search = "\u{E721}", "?";
    Settings = "\u{E713}", "S";
    Add = "\u{E710}", "+";
    Close = "\u{E711}", "x";
    ChevronRight = "\u{E76C}", ">";
    Menu = "\u{E700}", "=";
    ChevronLeft = "\u{E76B}", "<";
    ChevronDown = "\u{E70D}", "v";
    Cut = "\u{E8C6}", "X";
    Copy = "\u{E8C8}", "C";
    Paste = "\u{E77F}", "P";
    Rename = "\u{E8AC}", "I";
    Delete = "\u{E74D}", "D";
    Undo = "\u{E7A7}", "<";
    Redo = "\u{E7A6}", ">";
    Sort = "\u{E8CB}", "=";
    View = "\u{E8A9}", "#";
    Details = "\u{E8FD}", "=";
    List = "\u{E80A}", ":";
    Tiles = "\u{ECA5}", "#";
    Group = "\u{F168}", "G";
    More = "\u{E712}", "...";
    Home = "\u{E80F}", "H";
    Folder = "\u{E8B7}", "F";
    NewFolder = "\u{E8F4}", "F";
    Document = "\u{E8A5}", "D";
    Link = "\u{E71B}", "L";
    Pin = "\u{E718}", "P";
    Unpin = "\u{E77A}", "U";
    ThisPc = "\u{E7F4}", "C";
    Network = "\u{E968}", "N";
    Info = "\u{E946}", "i";
    OpenWith = "\u{E7AC}", "O";
    NewWindow = "\u{E8A7}", "W";
    Terminal = "\u{E756}", "T";
    Zip = "\u{F012}", "Z";
    Eject = "\u{F847}", "^";
    Play = "\u{E768}", ">";
    Pause = "\u{E769}", "||";
    Check = "\u{E73E}", "*";
    Warning = "\u{E7BA}", "!";
    Error = "\u{E783}", "!";
    Keyboard = "\u{E765}", "K";
    DualPane = "\u{E89F}", "||";
    SidePane = "\u{E90D}", "|]";
    Color = "\u{E790}", "o";
    Restore = "\u{E777}", "<";
    Drive = "\u{EDA2}", "D";
    SelectAll = "\u{E8B3}", "#";
    MapDrive = "\u{E8CE}", "N";
    Hidden = "\u{ED1A}", "H";
    Shield = "\u{EA18}", "A";
    Go = "\u{E8AD}", ">";
    Clock = "\u{E823}", "T";
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FAMILY.into()))
}

pub fn paint(painter: &Painter, center: Pos2, icon: Icon, size: f32, color: Color32) {
    painter.text(
        center,
        Align2::CENTER_CENTER,
        icon.text(),
        font(size),
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::Icon;

    #[test]
    fn every_icon_has_text() {
        assert!(Icon::ALL.iter().all(|i| !i.text().is_empty()));
    }
}
