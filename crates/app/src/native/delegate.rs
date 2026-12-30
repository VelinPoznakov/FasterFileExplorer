//! What macOS asks of the program as a whole: to open folders that were given to it in the Finder or in the Dock, and to end.
//!
//! winit has a delegate of its own for the application and insists on it, so its class gets the two methods it does not have.
use eframe::egui::{self, ViewportCommand, ViewportId};
use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
use objc2_foundation::{NSArray, NSURL};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Not taken by the program yet.
static OPENED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// The window, once there is one.
static WINDOW: Mutex<Option<egui::Context>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);

/// UI THREAD, after winit has set its delegate and before the event loop runs: what the program was started with arrives
/// before there is a window.
pub fn install() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main);
    let Some(delegate) = app.delegate() else {
        return;
    };
    let class = AsRef::<AnyObject>::as_ref(&*delegate).class();
    // SAFETY: the functions have the parameters and results that these encodings describe.
    unsafe {
        add(
            class,
            sel!(application:openURLs:),
            std::mem::transmute::<OpenUrls, Imp>(open_urls),
            c"v@:@@",
        );
        add(
            class,
            sel!(applicationShouldTerminate:),
            std::mem::transmute::<ShouldTerminate, Imp>(should_terminate),
            c"Q@:@",
        );
    }
    // The application remembers which methods its delegate has, and looks again only when it gets one.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
}

/// SAFETY: `function` must have the parameters and the result that `types` describes.
unsafe fn add(class: &AnyClass, name: Sel, function: Imp, types: &std::ffi::CStr) {
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: a registered class; the encoding belongs to the function.
    let _ = unsafe { class_addMethod(class, name, function, types.as_ptr()) };
}

type OpenUrls = extern "C-unwind" fn(&AnyObject, Sel, &NSApplication, &NSArray<NSURL>);

extern "C-unwind" fn open_urls(_: &AnyObject, _: Sel, _: &NSApplication, urls: &NSArray<NSURL>) {
    OPENED.lock().extend(files(urls));
    if let Some(window) = &*WINDOW.lock() {
        window.request_repaint();
    }
}

fn files(urls: &NSArray<NSURL>) -> Vec<PathBuf> {
    let files = urls.iter().filter(|u| u.isFileURL());
    let paths = files.filter_map(|u| fx_shell::clipboard::path_of(&u));
    // Without the slash at the end of folders.
    paths.map(|p| p.components().collect()).collect()
}

type ShouldTerminate =
    extern "C-unwind" fn(&AnyObject, Sel, &NSApplication) -> NSApplicationTerminateReply;

/// Command+Q, "Quit" in the Dock, and the end of the session. While files are being changed the window asks first, as it does
/// when it is closed. Otherwise winit lets the program finish as usual.
extern "C-unwind" fn should_terminate(
    _: &AnyObject,
    _: Sel,
    app: &NSApplication,
) -> NSApplicationTerminateReply {
    let window = WINDOW.lock().clone().filter(|_| BUSY.load(Relaxed));
    let Some(window) = window else {
        return NSApplicationTerminateReply::TerminateNow;
    };
    // Nobody would see the question.
    app.unhide(None);
    for command in [
        ViewportCommand::Minimized(false),
        ViewportCommand::Focus,
        ViewportCommand::Close,
    ] {
        window.send_viewport_cmd_to(ViewportId::ROOT, command);
    }
    window.request_repaint();
    NSApplicationTerminateReply::TerminateCancel
}

/// There is a window now, which is to be told when something is to be opened.
pub fn begin(ctx: &egui::Context) {
    *WINDOW.lock() = Some(ctx.clone());
}

/// Files are being changed: ending now would cut that off.
pub fn set_busy(busy: bool) {
    BUSY.store(busy, Relaxed);
}

/// What the system has asked to open since the last call.
pub fn take_opened() -> Vec<PathBuf> {
    std::mem::take(&mut *OPENED.lock())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::rc::autoreleasepool;
    use objc2_foundation::NSString;

    #[test]
    fn folders_arrive_and_addresses_do_not() {
        autoreleasepool(|_| {
            let urls = NSArray::from_retained_slice(&[
                NSURL::from_directory_path("/Users/x/папка 1").unwrap(),
                NSURL::URLWithString(&NSString::from_str("https://example.org/a")).unwrap(),
            ]);
            let found = files(&urls);
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].as_os_str(), "/Users/x/папка 1");
        });
    }
}
