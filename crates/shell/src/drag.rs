use crate::util::{data_object, data_paths, get_drop_effect, hwnd, message, set_drop_effect};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, LPARAM, POINT, POINTL, S_OK,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropSource,
    IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::SetCapture;
use windows::Win32::UI::Shell::{
    CFSTR_LOGICALPERFORMEDDROPEFFECT, CFSTR_PERFORMEDDROPEFFECT, CLSID_DragDropHelper,
    IDropTargetHelper, SHDoDragDrop,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, PostMessageW, WM_LBUTTONUP, WM_RBUTTONUP, WindowFromPoint,
};
use windows::core::{BOOL, HRESULT, Ref, Result as WinResult, implement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropAction {
    None,
    Copy,
    Move,
    Link,
}

impl DropAction {
    fn effect(self) -> DROPEFFECT {
        match self {
            Self::None => DROPEFFECT_NONE,
            Self::Copy => DROPEFFECT_COPY,
            Self::Move => DROPEFFECT_MOVE,
            Self::Link => DROPEFFECT_LINK,
        }
    }
    fn from_effect(effect: DROPEFFECT) -> Self {
        [Self::Move, Self::Copy, Self::Link]
            .into_iter()
            .find(|a| effect.contains(a.effect()))
            .unwrap_or(Self::None)
    }
    /// What the source permits. A move may become a copy (downloads from a browser), never the other way round.
    fn restrict(self, allowed: DROPEFFECT) -> Self {
        match self {
            _ if allowed.contains(self.effect()) => self,
            Self::Move if allowed.contains(DROPEFFECT_COPY) => Self::Copy,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragResult {
    /// The target performed (or accepted) this action. Never delete the sources afterwards: the target did what was needed.
    Dropped(DropAction),
    Cancelled,
    /// The pointer came back over our own window with the button still down: OLE drag was ended, continue the internal drag.
    ReturnedToWindow,
}

/// Documented for the key state of drops, but missing from the metadata.
const MK_ALT: MODIFIERKEYS_FLAGS = MODIFIERKEYS_FLAGS(0x20);

/// A drag of ours is running; our own drop target ignores it.
static OWN_DRAG: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The pointer has not been outside our window yet (the drag starts right at its edge).
    Leaving,
    Outside,
    Dropped,
    Returned,
    Cancelled,
}

#[derive(Debug)]
struct DragState {
    phase: Phase,
    /// Mouse button that holds the drag; 0 = not seen yet.
    button: u32,
}

impl DragState {
    /// `None` = go on.
    fn next(&mut self, escape: bool, keys: u32, over_own_window: bool) -> Option<Phase> {
        let buttons = keys & (MK_LBUTTON.0 | MK_RBUTTON.0);
        if self.button == 0 {
            self.button = if buttons & MK_LBUTTON.0 != 0 {
                MK_LBUTTON.0
            } else {
                buttons
            };
            if buttons == 0 {
                // Released before the drag got going: nobody aimed at whatever happens to be under the pointer.
                self.phase = Phase::Cancelled;
                return Some(self.phase);
            }
        }
        self.phase = if escape || buttons & !self.button != 0 {
            Phase::Cancelled
        } else if over_own_window && self.phase == Phase::Outside {
            if buttons == 0 {
                Phase::Cancelled
            } else {
                Phase::Returned
            }
        } else if buttons == 0 {
            Phase::Dropped
        } else if over_own_window {
            return None;
        } else {
            self.phase = Phase::Outside;
            return None;
        };
        Some(self.phase)
    }
}

#[implement(IDropSource)]
struct Source {
    hwnd: isize,
    state: Arc<Mutex<DragState>>,
}

impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        match self
            .state
            .lock()
            .next(escape.as_bool(), keys.0, is_over(self.hwnd))
        {
            None => S_OK,
            Some(Phase::Dropped) => DRAGDROP_S_DROP,
            Some(_) => DRAGDROP_S_CANCEL,
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

fn is_over(window: isize) -> bool {
    let mut point = POINT::default();
    // SAFETY: plain calls; the pointer refers to a live local.
    unsafe {
        GetCursorPos(&mut point).is_ok()
            && GetAncestor(WindowFromPoint(point), GA_ROOT) == hwnd(window)
    }
}

/// UI-THREAD, blocks. Hand an internal drag over to OLE when the pointer leaves our window. Shows the shell drag image.
/// After a real drop/cancel, posts the mouse-up our window never saw, so egui's pointer state is correct.
pub fn drag_out(window: isize, paths: &[PathBuf]) -> Result<DragResult, String> {
    let data = data_object(paths).map_err(|e| message(&e))?;
    let state = Arc::new(Mutex::new(DragState {
        phase: Phase::Leaving,
        button: 0,
    }));
    let source: IDropSource = Source {
        hwnd: window,
        state: state.clone(),
    }
    .into();
    let allowed = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    OWN_DRAG.store(true, Ordering::Relaxed);
    // SAFETY: OLE is initialised on the UI thread; runs its own message loop until the drag ends.
    let result = unsafe { SHDoDragDrop(Some(hwnd(window)), &data, &source, allowed) };
    OWN_DRAG.store(false, Ordering::Relaxed);

    let DragState { phase, button } = *state.lock();
    if phase == Phase::Returned {
        // SAFETY: our own window on its own thread. OLE has taken the mouse capture the pressed button had given it.
        unsafe { SetCapture(hwnd(window)) };
        return Ok(DragResult::ReturnedToWindow);
    }
    post_button_up(window, button);
    let effect = result.map_err(|e| message(&e))?;
    if phase != Phase::Dropped {
        return Ok(DragResult::Cancelled);
    }
    // After moving files itself the target reports "none" as the plain result, so that the source keeps its hands off
    // them, and tells the truth only through these formats.
    let reported = [CFSTR_LOGICALPERFORMEDDROPEFFECT, CFSTR_PERFORMEDDROPEFFECT]
        .into_iter()
        .filter_map(|name| get_drop_effect(&data, name))
        .find(|e| *e != DROPEFFECT_NONE);
    Ok(DragResult::Dropped(DropAction::from_effect(
        reported.unwrap_or(effect),
    )))
}

fn post_button_up(window: isize, button: u32) {
    let mut point = POINT::default();
    let up = if button == MK_RBUTTON.0 {
        WM_RBUTTONUP
    } else {
        WM_LBUTTONUP
    };
    // SAFETY: plain calls; posting to a stale window merely fails.
    unsafe {
        let _ = GetCursorPos(&mut point);
        let _ = ScreenToClient(hwnd(window), &mut point);
        let packed = (point.x as u16 as u32) | ((point.y as u16 as u32) << 16);
        let _ = PostMessageW(Some(hwnd(window)), up, WPARAM(0), LPARAM(packed as isize));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DropEvent {
    /// Files from another program entered. Positions are physical client pixels.
    Enter {
        paths: Vec<PathBuf>,
        x: i32,
        y: i32,
    },
    Over {
        x: i32,
        y: i32,
    },
    Leave,
    /// `action` is the action that was displayed when released.
    Drop {
        paths: Vec<PathBuf>,
        x: i32,
        y: i32,
        action: DropAction,
    },
}

/// Registered OLE drop target; revokes itself on drop. `decide(ctrl, shift, alt)` returns the action for the item
/// currently under the pointer (the UI updates what it reads every frame); it is called during DragEnter/DragOver.
/// Events go to `on_event` on the UI thread. Files are described by CF_HDROP only.
///
/// The drop itself only hands over the paths; the receiver moves or copies them afterwards. For a move the source is
/// therefore told that the target takes care of the originals ("optimized move"): it must not delete anything.
/// Released where nothing can be dropped, `Leave` is sent instead of `Drop`.
pub struct DropTarget {
    hwnd: isize,
}

pub type Decide = Arc<dyn Fn(bool, bool, bool) -> DropAction + Send + Sync>;
type OnEvent = Arc<dyn Fn(DropEvent) + Send + Sync>;

impl DropTarget {
    /// UI-THREAD. The window must have been created with winit's own drag & drop disabled.
    pub fn register(hwnd: isize, decide: Decide, on_event: OnEvent) -> Result<Self, String> {
        let target = Target::create(hwnd, decide, on_event);
        // SAFETY: OLE is initialised on the UI thread; OLE keeps its own reference until revoked.
        unsafe { RegisterDragDrop(self::hwnd(hwnd), &target) }.map_err(|e| message(&e))?;
        Ok(Self { hwnd })
    }
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        // SAFETY: registered by us. If the window is gone already, OLE has cleaned up and the call fails harmlessly.
        let _ = unsafe { RevokeDragDrop(hwnd(self.hwnd)) };
    }
}

/// Files of another program hovering over the window.
#[derive(Clone)]
struct Hover {
    paths: Vec<PathBuf>,
    at: (i32, i32),
    action: DropAction,
}

/// COM object that never leaves the UI thread.
struct UiOnly<T>(T);
// SAFETY: OLE calls a drop target only on the thread that registered it, and releases it there.
unsafe impl<T> Send for UiOnly<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for UiOnly<T> {}

#[implement(IDropTarget)]
struct Target {
    hwnd: isize,
    decide: Decide,
    on_event: OnEvent,
    /// Draws the drag image of the source over our window. Created when it is needed for the first time: that loads large parts
    /// of the shell, which took 10 ms of the start.
    helper: OnceLock<Option<UiOnly<IDropTargetHelper>>>,
    /// Never locked while calling out: `decide` and `on_event` may run a nested message loop.
    hover: Mutex<Option<Hover>>,
}

impl Target {
    fn create(hwnd: isize, decide: Decide, on_event: OnEvent) -> IDropTarget {
        Self {
            hwnd,
            decide,
            on_event,
            helper: OnceLock::new(),
            hover: Mutex::new(None),
        }
        .into()
    }

    fn client(&self, screen: &POINTL) -> (i32, i32) {
        let mut p = POINT {
            x: screen.x,
            y: screen.y,
        };
        // SAFETY: pointer to a live local.
        let _ = unsafe { ScreenToClient(hwnd(self.hwnd), &mut p) };
        (p.x, p.y)
    }

    fn action(&self, keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> DropAction {
        let down = |key: MODIFIERKEYS_FLAGS| keys.0 & key.0 != 0;
        (self.decide)(down(MK_CONTROL), down(MK_SHIFT), down(MK_ALT)).restrict(allowed)
    }

    fn helper(&self, f: impl FnOnce(&IDropTargetHelper) -> WinResult<()>) {
        let helper = self.helper.get_or_init(|| {
            // SAFETY: plain COM call. Without the helper only the image is missing.
            unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER) }
                .ok()
                .map(UiOnly)
        });
        if let Some(helper) = helper {
            let _ = f(&helper.0);
        }
    }
}

fn point(p: &POINTL) -> POINT {
    POINT { x: p.x, y: p.y }
}

/// Reads and replaces the effect behind an OLE in/out pointer.
fn exchange(effect: *mut DROPEFFECT, new: impl FnOnce(DROPEFFECT) -> DROPEFFECT) {
    // SAFETY: OLE passes a valid pointer; null is tolerated.
    if let Some(effect) = unsafe { effect.as_mut() } {
        *effect = new(*effect);
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let own = OWN_DRAG.load(Ordering::Relaxed);
        let paths = data
            .as_ref()
            .filter(|_| !own)
            .map(data_paths)
            .unwrap_or_default();
        *self.hover.lock() = None;
        let mut shown = DROPEFFECT_NONE;
        if !paths.is_empty() {
            let (x, y) = self.client(pt);
            (self.on_event)(DropEvent::Enter {
                paths: paths.clone(),
                x,
                y,
            });
            let mut action = DropAction::None;
            exchange(effect, |allowed| {
                action = self.action(keys, allowed);
                allowed
            });
            shown = action.effect();
            *self.hover.lock() = Some(Hover {
                paths,
                at: (x, y),
                action,
            });
        }
        exchange(effect, |_| shown);
        // SAFETY: plain COM call with live arguments.
        self.helper(|h| unsafe { h.DragEnter(hwnd(self.hwnd), data.as_ref(), &point(pt), shown) });
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let previous = self.hover.lock().as_ref().map(|h| h.at);
        let mut shown = DROPEFFECT_NONE;
        if let Some(previous) = previous {
            let (x, y) = self.client(pt);
            // OLE repeats the call all the time, also while the pointer rests.
            if previous != (x, y) {
                (self.on_event)(DropEvent::Over { x, y });
            }
            let mut action = DropAction::None;
            exchange(effect, |allowed| {
                action = self.action(keys, allowed);
                allowed
            });
            shown = action.effect();
            if let Some(hover) = self.hover.lock().as_mut() {
                (hover.at, hover.action) = ((x, y), action);
            }
        }
        exchange(effect, |_| shown);
        // SAFETY: plain COM call with live arguments.
        self.helper(|h| unsafe { h.DragOver(&point(pt), shown) });
        Ok(())
    }

    fn DragLeave(&self) -> WinResult<()> {
        // SAFETY: plain COM call.
        self.helper(|h| unsafe { h.DragLeave() });
        if self.hover.lock().take().is_some() {
            (self.on_event)(DropEvent::Leave);
        }
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let hover = self.hover.lock().take();
        let action = hover.as_ref().map_or(DropAction::None, |h| h.action);
        // SAFETY: plain COM call with live arguments.
        self.helper(|h| unsafe { h.Drop(data.as_ref(), &point(pt), action.effect()) });
        exchange(effect, |_| {
            if action == DropAction::Move {
                DROPEFFECT_NONE
            } else {
                action.effect()
            }
        });
        let Some(hover) = hover else { return Ok(()) };
        if action == DropAction::None {
            (self.on_event)(DropEvent::Leave);
            return Ok(());
        }
        if let (DropAction::Move, Some(data)) = (action, data.as_ref()) {
            // Sources that support neither format do not delete anything after "none" anyway.
            let _ = set_drop_effect(data, CFSTR_PERFORMEDDROPEFFECT, DROPEFFECT_NONE);
            let _ = set_drop_effect(data, CFSTR_LOGICALPERFORMEDDROPEFFECT, DROPEFFECT_MOVE);
        }
        let (x, y) = self.client(pt);
        (self.on_event)(DropEvent::Drop {
            paths: hover.paths,
            x,
            y,
            action,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::Apartment;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };
    use windows::core::w;

    const LEFT: u32 = MK_LBUTTON.0;
    const RIGHT: u32 = MK_RBUTTON.0;

    fn run(steps: &[(bool, u32, bool)]) -> Option<Phase> {
        let mut state = DragState {
            phase: Phase::Leaving,
            button: 0,
        };
        steps
            .iter()
            .find_map(|&(escape, keys, own)| state.next(escape, keys, own))
    }

    #[test]
    fn source_decisions() {
        // Starts at the edge of our window, leaves, comes back.
        assert_eq!(run(&[(false, LEFT, true), (false, LEFT, true)]), None);
        assert_eq!(
            run(&[
                (false, LEFT, true),
                (false, LEFT, false),
                (false, LEFT, true)
            ]),
            Some(Phase::Returned)
        );
        assert_eq!(
            run(&[(false, LEFT, false), (false, 0, false)]),
            Some(Phase::Dropped)
        );
        assert_eq!(
            run(&[(false, RIGHT, false), (false, 0, false)]),
            Some(Phase::Dropped)
        );
        assert_eq!(
            run(&[(false, LEFT, false), (true, LEFT, false)]),
            Some(Phase::Cancelled)
        );
        assert_eq!(
            run(&[(false, LEFT, false), (false, LEFT | RIGHT, false)]),
            Some(Phase::Cancelled)
        );
        assert_eq!(run(&[(false, 0, false)]), Some(Phase::Cancelled));
    }

    #[test]
    fn effects_are_restricted() {
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        assert_eq!(DropAction::Move.restrict(all), DropAction::Move);
        assert_eq!(
            DropAction::Move.restrict(DROPEFFECT_COPY | DROPEFFECT_LINK),
            DropAction::Copy
        );
        assert_eq!(DropAction::Copy.restrict(DROPEFFECT_MOVE), DropAction::None);
        assert_eq!(DropAction::Link.restrict(DROPEFFECT_COPY), DropAction::None);
        assert_eq!(DropAction::None.restrict(all), DropAction::None);
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn target_protocol() {
        let _com = Apartment::ole();
        // SAFETY: an invisible window of a system class on this thread, destroyed below.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                9,
                9,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let decide: Decide = Arc::new(|ctrl, shift, alt| match (ctrl, shift, alt) {
            (true, _, _) => DropAction::Copy,
            (_, _, true) => DropAction::None,
            _ => DropAction::Move,
        });
        let on_event: OnEvent = Arc::new({
            let events = events.clone();
            move |e| events.lock().push(e)
        });
        let id = window.0 as isize;
        let registered = DropTarget::register(id, decide.clone(), on_event.clone()).unwrap();
        assert!(DropTarget::register(id, decide.clone(), on_event.clone()).is_err());
        drop(registered);
        drop(DropTarget::register(id, decide.clone(), on_event.clone()).unwrap());

        let paths = vec![PathBuf::from(r"C:\Windows\explorer.exe")];
        let data = data_object(&paths).unwrap();
        let target = Target::create(id, decide, on_event);
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
        let none = MODIFIERKEYS_FLAGS(0);
        let at = |x, y| POINTL { x, y };
        // SAFETY: calls on the object's own thread with live arguments.
        unsafe {
            let mut effect = all;
            target
                .DragEnter(&data, none, at(1, 2), &mut effect)
                .unwrap();
            assert_eq!(effect, DROPEFFECT_MOVE);
            effect = all;
            target.DragOver(MK_CONTROL, at(3, 4), &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            effect = DROPEFFECT_COPY;
            target.DragOver(none, at(3, 4), &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_COPY);
            target.DragLeave().unwrap();
            let enter = DropEvent::Enter {
                paths: paths.clone(),
                x: 1,
                y: 2,
            };
            assert_eq!(
                *events.lock(),
                [enter, DropEvent::Over { x: 3, y: 4 }, DropEvent::Leave]
            );
            events.lock().clear();

            // A move: the source must be told not to delete.
            effect = all;
            target
                .DragEnter(&data, none, at(1, 2), &mut effect)
                .unwrap();
            effect = all;
            target.Drop(&data, none, at(5, 6), &mut effect).unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            assert_eq!(
                get_drop_effect(&data, CFSTR_PERFORMEDDROPEFFECT),
                Some(DROPEFFECT_NONE)
            );
            assert_eq!(
                get_drop_effect(&data, CFSTR_LOGICALPERFORMEDDROPEFFECT),
                Some(DROPEFFECT_MOVE)
            );
            let dropped = DropEvent::Drop {
                paths,
                x: 5,
                y: 6,
                action: DropAction::Move,
            };
            assert_eq!(events.lock().last(), Some(&dropped));
            events.lock().clear();

            // Nothing possible here.
            effect = all;
            target
                .DragEnter(&data, MK_ALT, at(1, 2), &mut effect)
                .unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            target.Drop(&data, MK_ALT, at(1, 2), &mut effect).unwrap();
            assert_eq!(
                (effect, events.lock().last()),
                (DROPEFFECT_NONE, Some(&DropEvent::Leave))
            );
            events.lock().clear();

            // Our own drag passes silently.
            OWN_DRAG.store(true, Ordering::Relaxed);
            effect = all;
            target
                .DragEnter(&data, none, at(1, 2), &mut effect)
                .unwrap();
            assert_eq!(effect, DROPEFFECT_NONE);
            target.DragLeave().unwrap();
            OWN_DRAG.store(false, Ordering::Relaxed);
            assert!(events.lock().is_empty());
            let _ = DestroyWindow(window);
        }
    }
}
