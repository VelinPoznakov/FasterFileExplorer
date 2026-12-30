//! Files and text on the clipboard ("pasteboard"), in the forms that the Finder and other programs use.
pub use crate::types::FileClip;
use fx_core::location::{file_url, percent_decode};
use objc2::ClassType;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString,
    NSPasteboardURLReadingFileURLsOnlyKey, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL, ns_string};
use parking_lot::Mutex;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// Whether there were files in this state of the clipboard: the interface asks in every frame.
static FILES: Mutex<Option<(isize, bool)>> = Mutex::new(None);

const REFUSED: &str = "The clipboard could not be changed.";

/// Marks a cut for our own windows. The Finder knows only copying, and for it these are copied files.
fn cut_type() -> &'static NSString {
    ns_string!("io.github.velinpoznakov.fasterfileexplorer.cut")
}

pub(super) fn file_type() -> &'static NSString {
    // SAFETY: a constant of the system.
    unsafe { NSPasteboardTypeFileURL }
}

fn general() -> Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

/// UI-THREAD. Put files on the clipboard so that the Finder and other apps can paste them, also after we have ended.
pub fn set_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    autoreleasepool(|_| put_files(&general(), paths, cut))
}

/// How other programs get a file.
pub(super) fn item_of(path: &Path) -> Option<Retained<NSPasteboardItem>> {
    let url = NSString::from_str(&file_url(path));
    let item = NSPasteboardItem::new();
    item.setString_forType(&url, file_type()).then_some(item)
}

fn put_files(board: &NSPasteboard, paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let mut items = Vec::with_capacity(paths.len());
    for path in paths {
        let item = item_of(path)
            .filter(|i| !cut || i.setString_forType(ns_string!("1"), cut_type()))
            .ok_or(REFUSED)?;
        let item: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(item);
        items.push(item);
    }
    // Only now, so that a failure leaves the old contents alone.
    board.clearContents();
    if board.writeObjects(&NSArray::from_retained_slice(&items)) {
        Ok(())
    } else {
        Err(REFUSED.into())
    }
}

/// UI-THREAD. Files on the clipboard, from any app.
pub fn get_files() -> Option<FileClip> {
    autoreleasepool(|_| take_files(&general()))
}

pub(super) fn take_files(board: &NSPasteboard) -> Option<FileClip> {
    // Before anything is read: of something that is put there meanwhile, `finish_cut` must not take anything away.
    let state = state_of(board);
    let classes = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: a constant of the system.
    let only_files = unsafe { NSPasteboardURLReadingFileURLsOnlyKey };
    let yes = NSNumber::new_bool(true);
    let yes: &AnyObject = yes.as_ref();
    let options = NSDictionary::<NSString, AnyObject>::from_slices(&[only_files], &[yes]);
    // SAFETY: the class can be read from a clipboard, and the option takes a number.
    let found = unsafe { board.readObjectsForClasses_options(&classes, Some(&options)) }?;
    let path = |object: Retained<AnyObject>| {
        let url = object.downcast::<NSURL>().ok()?;
        // The Finder names files by number. If one is gone, the number stays and will be reported as missing.
        path_of(&url.filePathURL().unwrap_or(url))
    };
    let paths: Vec<PathBuf> = found
        .iter()
        .filter_map(path)
        // Without the slash at the end of folders.
        .map(|p| p.components().collect())
        .collect();
    let cut = has(board, cut_type()).then_some(state);
    (!paths.is_empty()).then_some(FileClip { paths, cut })
}

/// `to_file_path` would change how letters with accents are spelled, and a copy would get that name.
pub fn path_of(url: &NSURL) -> Option<PathBuf> {
    let url = url.absoluteString()?.to_string();
    let path = url.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    // What belongs to the name is escaped.
    let path = percent_decode(path.split(['?', '#']).next()?);
    let usable = path.starts_with(b"/") && !path.contains(&0);
    usable.then(|| OsString::from_vec(path).into())
}

/// Looks only at the kinds of what is there, for which macOS does not ask the user.
fn has(board: &NSPasteboard, kind: &NSString) -> bool {
    let kinds = NSArray::from_slice(&[kind]);
    board.availableTypeFromArray(&kinds).is_some()
}

/// Cheap check for enabling "Paste".
pub fn has_files() -> bool {
    autoreleasepool(|_| {
        let board = general();
        let count = board.changeCount();
        let mut known = FILES.lock();
        match *known {
            Some((at, files)) if at == count => files,
            _ => {
                let files = has(&board, file_type());
                *known = Some((count, files));
                files
            }
        }
    })
}

/// UI-THREAD. After a cut+paste completed: clear the clipboard if it still holds that cut (`FileClip::cut`), and not
/// something that was cut or copied while the files were being moved.
pub fn finish_cut(cut: u32) {
    autoreleasepool(|_| clear_cut(&general(), cut));
}

fn clear_cut(board: &NSPasteboard, cut: u32) {
    if state_of(board) == cut {
        board.clearContents();
    }
}

/// Changes whenever anybody modifies the clipboard.
pub fn sequence() -> u32 {
    autoreleasepool(|_| state_of(&general()))
}

fn state_of(board: &NSPasteboard) -> u32 {
    board.changeCount() as u32
}

pub fn set_text(text: &str) -> Result<(), String> {
    autoreleasepool(|_| put_text(&general(), text))
}

fn put_text(board: &NSPasteboard, text: &str) -> Result<(), String> {
    board.clearContents();
    // SAFETY: a constant of the system.
    let kind = unsafe { NSPasteboardTypeString };
    if board.setString_forType(&NSString::from_str(text), kind) {
        Ok(())
    } else {
        Err(REFUSED.into())
    }
}

/// On clipboards of our own: the one of the user is left alone.
#[cfg(test)]
mod tests {
    use super::*;

    /// Released on drop.
    struct Board(Retained<NSPasteboard>);

    impl Board {
        fn new() -> Self {
            Self(NSPasteboard::pasteboardWithUniqueName())
        }
        fn files(&self) -> Option<FileClip> {
            take_files(&self.0)
        }
    }

    impl Drop for Board {
        fn drop(&mut self) {
            // SAFETY: nobody else knows its name.
            let () = unsafe { objc2::msg_send![&*self.0, releaseGlobally] };
        }
    }

    /// What has just been put there.
    fn clip(board: &Board, paths: &[PathBuf], cut: bool) -> Option<FileClip> {
        let paths = paths.to_vec();
        let cut = cut.then(|| state_of(&board.0));
        Some(FileClip { paths, cut })
    }

    #[test]
    fn text_arrives() {
        let board = Board::new();
        for text in ["жук 🪲\nтwo", ""] {
            let before = board.0.changeCount();
            put_text(&board.0, text).unwrap();
            assert_ne!(board.0.changeCount(), before);
            // SAFETY: a constant of the system.
            let found = board.0.stringForType(unsafe { NSPasteboardTypeString });
            assert_eq!(found.unwrap().to_string(), text);
            assert!(!has(&board.0, file_type()) && board.files().is_none());
        }
        let _ = (sequence(), has_files());
    }

    #[test]
    fn files_arrive_as_copied_or_cut() {
        let board = Board::new();
        let dir = tempfile::tempdir().unwrap();
        // The names need not exist, and nothing in them may be taken for a part of an address.
        let paths = [
            "a ü.txt",
            "a u\u{308}.txt",
            "Б%20#?.txt",
            "folder",
            "new\nline",
        ]
        .map(|n| dir.path().join(n));
        for cut in [false, true, false] {
            put_files(&board.0, &paths, cut).unwrap();
            assert!(has(&board.0, file_type()));
            assert_eq!(board.files(), clip(&board, &paths, cut));
        }
        // What other programs find there.
        let items = board.0.pasteboardItems().unwrap();
        assert_eq!(items.len(), paths.len());
        let url = items.objectAtIndex(2).stringForType(file_type()).unwrap();
        let url = NSURL::URLWithString(&url).unwrap();
        assert_eq!(url.to_file_path().unwrap(), paths[2]);
        assert_eq!(path_of(&url).unwrap(), paths[2]);
        // Nothing to paste in an editor by accident.
        // SAFETY: a constant of the system.
        assert!(!has(&board.0, unsafe { NSPasteboardTypeString }));
    }

    /// The Finder puts addresses there that name a file by its number.
    #[test]
    fn files_of_the_finder() {
        let board = Board::new();
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let (file, folder) = (dir.join("файл.txt"), dir.join("folder"));
        std::fs::write(&file, "x").unwrap();
        std::fs::create_dir(&folder).unwrap();
        let by_number = |path: &Path| {
            let url = NSURL::from_file_path(path).unwrap();
            let url = url.fileReferenceURL().unwrap();
            assert!(url.isFileReferenceURL());
            let url: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
                ProtocolObject::from_retained(url);
            url
        };
        let urls = NSArray::from_retained_slice(&[by_number(&file), by_number(&folder)]);
        board.0.clearContents();
        assert!(board.0.writeObjects(&urls));
        assert_eq!(
            board.files(),
            clip(&board, &[file.clone(), folder.clone()], false)
        );
        // One that is gone is not left out silently.
        std::fs::remove_file(&file).unwrap();
        let found = board.files().unwrap().paths;
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(!found[0].exists());
        assert_eq!(found[1], folder);
    }

    #[test]
    fn web_addresses_are_not_files() {
        let board = Board::new();
        let url = NSURL::URLWithString(ns_string!("https://example.org/a.txt")).unwrap();
        let url: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(url);
        board.0.clearContents();
        assert!(board.0.writeObjects(&NSArray::from_retained_slice(&[url])));
        assert!(!has(&board.0, file_type()) && board.files().is_none());
    }

    #[test]
    fn a_finished_cut_clears_only_itself() {
        let board = Board::new();
        let paths = [PathBuf::from("/tmp/a")];
        // Something else is copied or cut in the meantime.
        for cut in [false, true] {
            put_files(&board.0, &paths, true).unwrap();
            let first = board.files().unwrap().cut.unwrap();
            put_files(&board.0, &paths, cut).unwrap();
            // Also if the second one has been pasted already.
            assert_eq!(board.files(), clip(&board, &paths, cut));
            clear_cut(&board.0, first);
            assert_eq!(board.files(), clip(&board, &paths, cut));
        }
        let second = board.files().unwrap().cut.unwrap();
        clear_cut(&board.0, second);
        assert!(board.files().is_none() && !has(&board.0, file_type()));
    }
}
