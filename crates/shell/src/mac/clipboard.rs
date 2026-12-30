//! Text only. Files come with copying and moving.
use super::NOT_YET;
pub use crate::types::FileClip;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::NSString;
use std::path::PathBuf;

pub fn set_files(_: &[PathBuf], _: bool) -> Result<(), String> {
    Err(NOT_YET.into())
}

pub fn get_files() -> Option<FileClip> {
    None
}

pub fn has_files() -> bool {
    false
}

pub fn finish_cut() {}

/// Changes whenever anybody modifies the clipboard.
pub fn sequence() -> u32 {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as u32)
}

pub fn set_text(text: &str) -> Result<(), String> {
    autoreleasepool(|_| put(&NSPasteboard::generalPasteboard(), text))
}

fn put(board: &NSPasteboard, text: &str) -> Result<(), String> {
    board.clearContents();
    // SAFETY: a constant of the system.
    let kind = unsafe { NSPasteboardTypeString };
    if board.setString_forType(&NSString::from_str(text), kind) {
        Ok(())
    } else {
        Err("The clipboard could not be changed.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a clipboard of our own: the one of the user is left alone.
    #[test]
    fn text_arrives() {
        let board = NSPasteboard::pasteboardWithUniqueName();
        for text in ["жук 🪲\nтwo", ""] {
            let before = board.changeCount();
            put(&board, text).unwrap();
            assert_ne!(board.changeCount(), before);
            // SAFETY: a constant of the system.
            let found = board.stringForType(unsafe { NSPasteboardTypeString });
            assert_eq!(found.unwrap().to_string(), text);
        }
        let _ = sequence();
    }
}
