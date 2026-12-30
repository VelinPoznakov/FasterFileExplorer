//! Toolbar glyphs from Segoe Fluent Icons or, on macOS, its own symbols; plain text where they are missing.
#[cfg(target_os = "macos")]
mod symbols;

use eframe::egui::{Align2, Color32, FontFamily, FontId, Painter, Pos2};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set once the icon font has been installed into the egui context.
static AVAILABLE: AtomicBool = AtomicBool::new(false);

pub fn set_available(on: bool) {
    AVAILABLE.store(on, Ordering::Relaxed);
}

pub const FAMILY: &str = "icons";

macro_rules! icons {
    ($($name:ident = $glyph:literal, $fallback:literal, $symbol:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Icon { $($name),* }
        impl Icon {
            pub fn text(self) -> &'static str {
                let fluent = AVAILABLE.load(Ordering::Relaxed);
                match self { $(Self::$name => if fluent { $glyph } else { $fallback }),* }
            }
            /// What macOS 11 and later call it.
            #[cfg(target_os = "macos")]
            fn symbol(self) -> &'static str {
                match self { $(Self::$name => $symbol),* }
            }
            #[cfg(test)]
            const ALL: &'static [Icon] = &[$(Icon::$name),*];
        }
    };
}

icons! {
    Back = "\u{E72B}", "<", "chevron.left";
    Forward = "\u{E72A}", ">", "chevron.right";
    Up = "\u{E74A}", "^", "arrow.up";
    Refresh = "\u{E72C}", "R", "arrow.clockwise";
    Search = "\u{E721}", "?", "magnifyingglass";
    Settings = "\u{E713}", "S", "gearshape";
    Add = "\u{E710}", "+", "plus";
    Close = "\u{E711}", "x", "xmark";
    ChevronRight = "\u{E76C}", ">", "chevron.right";
    Menu = "\u{E700}", "=", "line.horizontal.3";
    ChevronLeft = "\u{E76B}", "<", "chevron.left";
    ChevronDown = "\u{E70D}", "v", "chevron.down";
    Cut = "\u{E8C6}", "X", "scissors";
    Copy = "\u{E8C8}", "C", "doc.on.doc";
    Paste = "\u{E77F}", "P", "doc.on.clipboard";
    Rename = "\u{E8AC}", "I", "pencil";
    Delete = "\u{E74D}", "D", "trash";
    Undo = "\u{E7A7}", "<", "arrow.uturn.backward";
    Redo = "\u{E7A6}", ">", "arrow.uturn.forward";
    Sort = "\u{E8CB}", "=", "arrow.up.arrow.down";
    View = "\u{E8A9}", "#", "square.grid.2x2";
    Details = "\u{E8FD}", "=", "list.bullet";
    List = "\u{E80A}", ":", "list.dash";
    Tiles = "\u{ECA5}", "#", "rectangle.grid.2x2";
    Group = "\u{F168}", "G", "rectangle.3.offgrid";
    More = "\u{E712}", "...", "ellipsis";
    Home = "\u{E80F}", "H", "house";
    Folder = "\u{E8B7}", "F", "folder";
    NewFolder = "\u{E8F4}", "F", "folder.badge.plus";
    Document = "\u{E8A5}", "D", "doc";
    Link = "\u{E71B}", "L", "link";
    Pin = "\u{E718}", "P", "pin";
    Unpin = "\u{E77A}", "U", "pin.slash";
    ThisPc = "\u{E7F4}", "C", "desktopcomputer";
    Network = "\u{E968}", "N", "network";
    Info = "\u{E946}", "i", "info.circle";
    OpenWith = "\u{E7AC}", "O", "arrow.up.forward.app";
    NewWindow = "\u{E8A7}", "W", "macwindow.badge.plus";
    Terminal = "\u{E756}", "T", "terminal";
    Zip = "\u{F012}", "Z", "doc.zipper";
    Eject = "\u{F847}", "^", "eject";
    Play = "\u{E768}", ">", "play.fill";
    Pause = "\u{E769}", "||", "pause.fill";
    Check = "\u{E73E}", "*", "checkmark";
    Warning = "\u{E7BA}", "!", "exclamationmark.triangle";
    Error = "\u{E783}", "!", "exclamationmark.circle";
    Keyboard = "\u{E765}", "K", "keyboard";
    DualPane = "\u{E89F}", "||", "rectangle.split.2x1";
    SidePane = "\u{E90D}", "|]", "sidebar.right";
    Color = "\u{E790}", "o", "paintpalette";
    Restore = "\u{E777}", "<", "arrow.uturn.left";
    Drive = "\u{EDA2}", "D", "internaldrive";
    SelectAll = "\u{E8B3}", "#", "checkmark.square";
    MapDrive = "\u{E8CE}", "N", "externaldrive.connected.to.line.below";
    Hidden = "\u{ED1A}", "H", "eye";
    Shield = "\u{EA18}", "A", "shield";
    Go = "\u{E8AD}", ">", "arrow.right";
    Clock = "\u{E823}", "T", "clock";
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FAMILY.into()))
}

pub fn paint(painter: &Painter, center: Pos2, icon: Icon, size: f32, color: Color32) {
    #[cfg(target_os = "macos")]
    if symbols::paint(painter, center, icon, size, color) {
        return;
    }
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
