use crate::util::{
    Global, answer_sent_messages, data_object, drop_effect, hdrop_paths, message, set_drop_effect,
};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::time::Duration;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
    OleFlushClipboard, OleSetClipboard,
};
use windows::Win32::UI::Shell::{CFSTR_PREFERREDDROPEFFECT, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{Error, PCWSTR, Result as WinResult, w};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileClip {
    pub paths: Vec<PathBuf>,
    /// Cut (move on paste) rather than copy.
    pub cut: bool,
}

/// Clipboard state (`sequence`) of the last cut that we put there or handed out.
static CUT: Mutex<Option<u32>> = Mutex::new(None);

/// Other programs hold the clipboard open for moments at a time. Some do so while waiting for this very thread to
/// render data it has offered a moment ago, hence the need to answer them.
fn patiently<T>(mut f: impl FnMut() -> WinResult<T>) -> WinResult<T> {
    let mut result = f();
    for _ in 0..60 {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        answer_sent_messages();
        result = f();
    }
    result
}

fn failed(e: Error) -> String {
    format!(
        "The clipboard is in use by another program ({}).",
        message(&e)
    )
}

/// UI-THREAD. Put files on the clipboard so that Explorer and other apps can paste them.
pub fn set_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let data = data_object(paths).map_err(|e| message(&e))?;
    let effect = if cut {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY | DROPEFFECT_LINK
    };
    set_drop_effect(&data, CFSTR_PREFERREDDROPEFFECT, effect).map_err(|e| message(&e))?;
    // SAFETY: OLE is initialised on the UI thread; the clipboard keeps its own reference.
    patiently(|| unsafe { OleSetClipboard(&data) }).map_err(failed)?;
    // Renders everything now, so that the files can still be pasted after we have closed. Should it fail, they can be
    // pasted at least until then.
    // SAFETY: plain call.
    let _ = patiently(|| unsafe { OleFlushClipboard() });
    *CUT.lock() = cut.then(sequence);
    Ok(())
}

/// The open clipboard, closed on drop.
struct Opened {
    owner: HWND,
}

impl Opened {
    /// `write`: with an owner window, which setting data requires.
    fn new(write: bool) -> WinResult<Self> {
        let owner = if write {
            // SAFETY: a plain message-only window of a system class, destroyed below.
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )?
            }
        } else {
            HWND::default()
        };
        // SAFETY: valid window or none.
        let opened = patiently(|| unsafe { OpenClipboard(write.then_some(owner)) });
        let this = Self { owner };
        match opened {
            Ok(()) => Ok(this),
            Err(e) => {
                this.destroy_owner();
                std::mem::forget(this);
                Err(e)
            }
        }
    }

    fn destroy_owner(&self) {
        if !self.owner.is_invalid() {
            // SAFETY: created by us on this thread.
            let _ = unsafe { DestroyWindow(self.owner) };
        }
    }

    /// Replaces the contents.
    fn put(&self, formats: &[(u32, Vec<u8>)]) -> WinResult<()> {
        // SAFETY: the clipboard is open and ours; ownership of each block passes to the system on success only.
        unsafe {
            EmptyClipboard()?;
            for (format, bytes) in formats {
                let block = Global::new(bytes)?;
                SetClipboardData(*format, Some(HANDLE(block.0.0)))?;
                std::mem::forget(block);
            }
        }
        Ok(())
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: opened by us.
        let _ = unsafe { CloseClipboard() };
        self.destroy_owner();
    }
}

fn preferred_effect_format() -> u32 {
    // SAFETY: valid string; registering again returns the same number.
    unsafe { RegisterClipboardFormatW(CFSTR_PREFERREDDROPEFFECT) }
}

/// UI-THREAD. Files on the clipboard, from any app.
pub fn get_files() -> Option<FileClip> {
    if !has_files() {
        return None;
    }
    let _open = Opened::new(false).ok()?;
    // SAFETY: the clipboard is open; the handles stay valid (and owned by the system) until it is closed.
    let (paths, effect) = unsafe {
        let files = GetClipboardData(u32::from(CF_HDROP.0)).ok()?;
        let effect = GetClipboardData(preferred_effect_format()).ok();
        (
            hdrop_paths(HDROP(files.0)),
            effect.map_or(DROPEFFECT(0), |h| drop_effect(h.0)),
        )
    };
    // Explorer offers "copy or link" for a copy and "move" alone for a cut.
    let cut = effect.contains(DROPEFFECT_MOVE) && !effect.contains(DROPEFFECT_COPY);
    if cut {
        *CUT.lock() = Some(sequence());
    }
    (!paths.is_empty()).then_some(FileClip { paths, cut })
}

/// Cheap check for enabling "Paste".
pub fn has_files() -> bool {
    // SAFETY: no preconditions; does not open the clipboard.
    unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_ok()
}

/// UI-THREAD. After a cut+paste completed: clear the clipboard if it still holds that cut.
pub fn finish_cut() {
    let Some(cut) = CUT.lock().take() else { return };
    if let Ok(open) = Opened::new(true)
        // Checked with the clipboard open, when nobody else can change it.
        && sequence() == cut
    {
        let _ = open.put(&[]);
    }
}

/// Changes whenever anybody modifies the clipboard.
pub fn sequence() -> u32 {
    // SAFETY: no preconditions.
    unsafe { GetClipboardSequenceNumber() }
}

fn text_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain([0])
        .flat_map(u16::to_ne_bytes)
        .collect()
}

pub fn set_text(text: &str) -> Result<(), String> {
    let open = Opened::new(true).map_err(failed)?;
    open.put(&[(u32::from(CF_UNICODETEXT.0), text_bytes(text))])
        .map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Apartment;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{EnumClipboardFormats, GetClipboardFormatNameW};

    fn name(format: u32) -> String {
        let mut buf = [0u16; 80];
        // SAFETY: the buffer is passed with its length.
        unsafe { GetClipboardFormatNameW(format, &mut buf) };
        crate::util::from_buf(&buf).to_string_lossy().into_owned()
    }

    /// The user's clipboard, put back on drop. Everything but GDI objects, which Windows recreates from CF_DIB(V5).
    struct Saved(Vec<(u32, Vec<u8>)>);

    impl Saved {
        fn take() -> Self {
            let mut formats = Vec::new();
            let _open = Opened::new(false).expect("clipboard is busy");
            let mut format = 0;
            loop {
                // SAFETY: the clipboard is open; handles of the remaining formats are global memory.
                unsafe {
                    format = EnumClipboardFormats(format);
                    match format {
                        0 => return Self(formats),
                        2 | 3 | 9 | 14 | 0x80..0x90 | 0x300..0x400 => {}
                        // OLE's bookkeeping for a live data object; meaningless for a copy.
                        _ if ["DataObject", "Ole Private Data"].contains(&&*name(format)) => {}
                        _ => {
                            if let Ok(h) = GetClipboardData(format) {
                                formats.push((format, crate::util::global_bytes(HGLOBAL(h.0))));
                            }
                        }
                    }
                }
            }
        }
    }

    impl Drop for Saved {
        fn drop(&mut self) {
            if let Ok(open) = Opened::new(true) {
                let _ = open.put(&self.0);
            }
        }
    }

    /// One test, because all of it shares the one clipboard.
    #[test]
    #[ignore = "uses the Windows shell"]
    fn files_and_text() {
        let _com = Apartment::ole();
        let _saved = Saved::take();
        let dir = tempfile::tempdir().unwrap();
        let dir = crate::util::plain(&dir.path().canonicalize().unwrap());
        let paths = ["a ü.txt", "Б.txt"].map(|n| dir.join(n)).to_vec();
        for p in &paths {
            std::fs::write(p, "x").unwrap();
        }

        let before = sequence();
        set_files(&paths, false).unwrap();
        assert_ne!(sequence(), before);
        assert!(has_files());
        assert_eq!(
            get_files(),
            Some(FileClip {
                paths: paths.clone(),
                cut: false
            })
        );
        finish_cut();
        assert!(has_files(), "a copy must not be cleared");

        set_files(&paths, true).unwrap();
        // Rendered for good: no data object of ours is needed any more.
        // SAFETY: plain call.
        assert!(patiently(|| unsafe { OleFlushClipboard() }).is_ok());
        assert_eq!(
            get_files(),
            Some(FileClip {
                paths: paths.clone(),
                cut: true
            })
        );
        // Somebody copies something else in the meantime.
        set_files(&paths[..1], false).unwrap();
        finish_cut();
        assert!(has_files());
        set_files(&paths, true).unwrap();
        get_files().unwrap();
        finish_cut();
        assert!(!has_files() && get_files().is_none());

        // Too long or too many for shell items: plain file list.
        let long = vec![dir.join("n".repeat(200)).join("m".repeat(200)); 3];
        set_files(&long, true).unwrap();
        assert_eq!(
            get_files(),
            Some(FileClip {
                paths: long,
                cut: true
            })
        );

        // Not recorded in the clipboard history, unlike `set_text` itself.
        // SAFETY: valid string.
        let private =
            unsafe { RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing")) };
        let open = Opened::new(true).unwrap();
        open.put(&[
            (private, vec![0; 4]),
            (u32::from(CF_UNICODETEXT.0), text_bytes("тест")),
        ])
        .unwrap();
        // SAFETY: the clipboard is open.
        let text = unsafe { crate::util::global_bytes(HGLOBAL(GetClipboardData(13).unwrap().0)) };
        assert!(text.starts_with(&text_bytes("тест")));
    }
}
