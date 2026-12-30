//! Files dragged into the window from other programs, and out of it to them.
//!
//! winit has nothing for this that tells the position, so its view gets the methods that AppKit asks for.
use super::clipboard::{file_type, item_of, take_files};
pub use crate::types::{Decide, DragResult, DropAction, DropEvent};
use objc2::ffi::class_addMethod;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSDragOperation, NSDraggingContext, NSDraggingInfo, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEvent, NSEventModifierFlags, NSEventType, NSPasteboardWriting, NSView,
    NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSObject, NSObjectProtocol, NSPoint, NSProcessInfo, NSRect, NSSize, NSString,
};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const NO_WINDOW: &str = "The window cannot take part in dragging.";

type OnEvent = Arc<dyn Fn(DropEvent) + Send + Sync>;

/// The only window of the program.
static TARGET: Mutex<Option<(Decide, OnEvent)>> = Mutex::new(None);
/// What was dragged out of the window has been dropped on it: the program has done it itself.
static CAME_BACK: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The session does not keep it alive.
    static SOURCE: RefCell<Option<Retained<Source>>> = const { RefCell::new(None) };
}

fn view(window: isize) -> Option<(Retained<NSView>, MainThreadMarker)> {
    let main = MainThreadMarker::new()?;
    // SAFETY: the view of our window, which lives until the end of the program.
    let view = unsafe { (window as *const NSView).as_ref() }?;
    Some((view.retain(), main))
}

fn tell(event: DropEvent) {
    // Not while locked: the receiver may do anything.
    let target = TARGET.lock().as_ref().map(|t| t.1.clone());
    if let Some(on_event) = target {
        on_event(event);
    }
}

pub struct DropTarget(isize);

impl DropTarget {
    /// UI-THREAD. `decide` is asked again and again while files are over the window, `on_event` told what happens.
    pub fn register(window: isize, decide: Decide, on_event: OnEvent) -> Result<Self, String> {
        let (view, _) = view(window).ok_or(NO_WINDOW)?;
        *TARGET.lock() = Some((decide, on_event));
        // On Macs with Intel processors, truth values are characters.
        let truth = if cfg!(target_arch = "aarch64") {
            c"B@:@"
        } else {
            c"c@:@"
        };
        let class = std::ptr::from_ref(AsRef::<AnyObject>::as_ref(&*view).class()).cast_mut();
        // SAFETY: a registered class; the functions have the parameters and results that the encodings describe. Methods
        // that were added before stay as they are.
        unsafe {
            let over = std::mem::transmute::<Over, Imp>(entered);
            class_addMethod(class, sel!(draggingEntered:), over, c"Q@:@".as_ptr());
            let over = std::mem::transmute::<Over, Imp>(updated);
            class_addMethod(class, sel!(draggingUpdated:), over, c"Q@:@".as_ptr());
            let left = std::mem::transmute::<Left, Imp>(exited);
            class_addMethod(class, sel!(draggingExited:), left, c"v@:@".as_ptr());
            let drop = std::mem::transmute::<Perform, Imp>(perform);
            class_addMethod(class, sel!(performDragOperation:), drop, truth.as_ptr());
        }
        view.registerForDraggedTypes(&NSArray::from_slice(&[file_type()]));
        Ok(Self(window))
    }
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        *TARGET.lock() = None;
        if let Some((view, _)) = view(self.0) {
            view.unregisterDraggedTypes();
        }
    }
}

type Info = ProtocolObject<dyn NSDraggingInfo>;
type Over = extern "C-unwind" fn(&NSView, Sel, &Info) -> NSDragOperation;
type Left = extern "C-unwind" fn(&NSView, Sel, *const AnyObject);
type Perform = extern "C-unwind" fn(&NSView, Sel, &Info) -> Bool;

extern "C-unwind" fn entered(view: &NSView, _: Sel, info: &Info) -> NSDragOperation {
    let Some(clip) = take_files(&info.draggingPasteboard()) else {
        return NSDragOperation::None;
    };
    let (x, y) = position(view, info);
    let paths = clip.paths;
    tell(DropEvent::Enter { paths, x, y });
    answer(info).1
}

extern "C-unwind" fn updated(view: &NSView, _: Sel, info: &Info) -> NSDragOperation {
    let (x, y) = position(view, info);
    tell(DropEvent::Over { x, y });
    answer(info).1
}

extern "C-unwind" fn exited(_: &NSView, _: Sel, _: *const AnyObject) {
    tell(DropEvent::Leave);
}

extern "C-unwind" fn perform(view: &NSView, _: Sel, info: &Info) -> Bool {
    let (action, _) = answer(info);
    let clip = take_files(&info.draggingPasteboard()).filter(|_| action != DropAction::None);
    let Some(clip) = clip else {
        tell(DropEvent::Leave);
        return Bool::NO;
    };
    // Only known for our own drags.
    CAME_BACK.store(info.draggingSource().is_some(), Relaxed);
    let (x, y) = position(view, info);
    let paths = clip.paths;
    tell(DropEvent::Drop {
        paths,
        x,
        y,
        action,
    });
    Bool::YES
}

/// In physical pixels from the upper left corner.
fn position(view: &NSView, info: &Info) -> (i32, i32) {
    let at = view.convertPoint_fromView(info.draggingLocation(), None);
    let scale = view.window().map_or(1.0, |w| w.backingScaleFactor());
    ((at.x * scale) as i32, (at.y * scale) as i32)
}

fn answer(info: &Info) -> (DropAction, NSDragOperation) {
    let target = TARGET.lock().as_ref().map(|t| t.0.clone());
    let Some(decide) = target else {
        return (DropAction::None, NSDragOperation::None);
    };
    let flags = NSEvent::modifierFlags_class();
    let option = flags.contains(NSEventModifierFlags::Option);
    let command = flags.contains(NSEventModifierFlags::Command);
    let (copy, relocate, link) = keys(option, command);
    agree(
        decide(copy, relocate, link),
        info.draggingSourceOperationMask(),
    )
}

/// Option copies, Command moves, both make a link, as in the Finder: which of Control, Shift and Alt on Windows that is.
pub fn keys(option: bool, command: bool) -> (bool, bool, bool) {
    (option && !command, command && !option, option && command)
}

/// What the program from which the files come permits, and what it is told. Never that its files are moved: it might take
/// that as leave to delete them, while we have not even begun.
fn agree(wanted: DropAction, permitted: NSDragOperation) -> (DropAction, NSDragOperation) {
    let copy = (DropAction::Copy, NSDragOperation::Copy);
    let link = (DropAction::Link, NSDragOperation::Link);
    let relocate = (DropAction::Move, NSDragOperation::Generic);
    let candidates: &[_] = match wanted {
        DropAction::None => &[],
        DropAction::Copy => &[copy],
        DropAction::Link => &[link],
        DropAction::Move if permitted.contains(NSDragOperation::Move) => &[relocate, copy],
        // Many programs that only want to give a copy away permit `Generic` too. It is all that is left while Command is held.
        DropAction::Move => &[copy, relocate],
    };
    let possible = candidates.iter().find(|c| permitted.contains(c.1));
    possible
        .copied()
        .unwrap_or((DropAction::None, NSDragOperation::None))
}

struct Dragged(Vec<PathBuf>);

define_class!(
    // SAFETY: NSObject has no requirements for subclasses, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FasterFileExplorerDragSource"]
    #[ivars = Dragged]
    struct Source;

    // SAFETY: nothing is required.
    unsafe impl NSObjectProtocol for Source {}

    // SAFETY: the methods have the signatures of the protocol.
    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn permitted(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            // Not `Delete`, which would leave it to us to delete the files.
            NSDragOperation::Copy
                | NSDragOperation::Move
                | NSDragOperation::Generic
                | NSDragOperation::Link
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(&self, _: &NSDraggingSession, _: NSPoint, operation: NSDragOperation) {
            if CAME_BACK.swap(false, Relaxed) {
                return;
            }
            let action = match operation {
                NSDragOperation::None => DropAction::None,
                NSDragOperation::Copy => DropAction::Copy,
                NSDragOperation::Link => DropAction::Link,
                _ => DropAction::Move,
            };
            let paths = self.ivars().0.clone();
            tell(DropEvent::Ended { paths, action });
        }
    }
);

impl Source {
    fn new(main: MainThreadMarker, paths: Vec<PathBuf>) -> Retained<Self> {
        let this = Self::alloc(main).set_ivars(Dragged(paths));
        // SAFETY: `init` of NSObject.
        unsafe { msg_send![super(this), init] }
    }
}

/// UI-THREAD, with the primary button down. The system takes over the drag and this returns at once; `DropEvent::Ended`
/// tells what became of it. If it comes back over the window, it is like one from another program.
pub fn drag_out(window: isize, paths: &[PathBuf]) -> Result<DragResult, String> {
    let (view, main) = view(window).ok_or(NO_WINDOW)?;
    if NSEvent::pressedMouseButtons() & 1 == 0 {
        return Ok(DragResult::Cancelled);
    }
    let window = view.window().ok_or(NO_WINDOW)?;
    let at = window.mouseLocationOutsideOfEventStream();
    let event = |kind| {
        NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            at,
            NSEvent::modifierFlags_class(),
            NSProcessInfo::processInfo().systemUptime(),
            window.windowNumber(),
            None,
            0,
            1,
            1.0,
        )
        .ok_or(NO_WINDOW)
    };
    let (drag, release) = (
        event(NSEventType::LeftMouseDragged)?,
        event(NSEventType::LeftMouseUp)?,
    );
    let here = view.convertPoint_fromView(at, None);
    let frame = NSRect::new(
        NSPoint::new(here.x - 16.0, here.y - 16.0),
        NSSize::new(32.0, 32.0),
    );
    let mut items = Vec::with_capacity(paths.len());
    for (n, path) in paths.iter().enumerate() {
        let item = item_of(path).ok_or("This name cannot be handed over.")?;
        let item: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(item);
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &item);
        // More would lie on top of each other.
        let icon = path
            .to_str()
            .filter(|_| n < 3)
            .map(|p| NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(p)));
        // SAFETY: a picture is one of the permitted contents.
        unsafe { item.setDraggingFrame_contents(frame, icon.as_deref().map(AsRef::as_ref)) };
        items.push(item);
    }
    let source = Source::new(main, paths.to_vec());
    CAME_BACK.store(false, Relaxed);
    let items = NSArray::from_retained_slice(&items);
    view.beginDraggingSessionWithItems_event_source(
        &items,
        &drag,
        ProtocolObject::from_ref(&*source),
    );
    SOURCE.set(Some(source));
    // From now on the events of the mouse go elsewhere: without this one, winit would believe that the button is held.
    view.mouseUp(&release);
    Ok(DragResult::HandedOver)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_the_source_permits() {
        use DropAction::{Copy, Link, Move, None};
        let all = NSDragOperation::Every;
        for wanted in [Copy, Move, Link, None] {
            assert_eq!(agree(wanted, all).0, wanted);
            let nothing = (None, NSDragOperation::None);
            assert_eq!(agree(wanted, NSDragOperation::None), nothing);
        }
        let of = |wanted, permitted| agree(wanted, permitted).0;
        assert_eq!(of(Move, NSDragOperation::Generic), Move);
        assert_eq!(of(Move, NSDragOperation::Copy), Copy);
        assert_eq!(of(Move, NSDragOperation::Move), None);
        for wanted in [Copy, Move, Link] {
            let told = agree(wanted, all).1;
            assert!(!told.intersects(NSDragOperation::Move | NSDragOperation::Delete));
        }
        let no_move = NSDragOperation::Copy | NSDragOperation::Generic | NSDragOperation::Link;
        assert_eq!(of(Move, no_move), Copy);
        assert_eq!(of(Move, no_move | NSDragOperation::Move), Move);
        assert_eq!(of(Copy, NSDragOperation::Move), None);
        assert_eq!(of(Link, NSDragOperation::Copy), None);
    }
}
