use crate::host::Host;
use crate::lifetime::Running;
use crate::util::{Items, Pidl, hwnd, message, shell_item, shell_path};
use crossbeam_channel::{Receiver, Sender, bounded};
use fx_core::ops::Wake;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Ole::OleFlushClipboard;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::Shell::{
    BHID_SFObject, BHID_SFUIObject, CMF_CANRENAME, CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_ITEMMENU,
    CMF_NORMAL, CMIC_MASK_CONTROL_DOWN, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN,
    CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, GCS_VERBW, IContextMenu, IContextMenu2,
    IContextMenu3, IShellFolder, IShellItem, SEE_MASK_ASYNCOK, SEE_MASK_UNICODE,
    SHCreateShellItemArrayFromIDLists,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, GetForegroundWindow, GetSystemMetrics, HMENU, PostMessageW,
    SM_MENUDROPALIGNMENT, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow,
    SetWindowPos, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL,
};
use windows::core::{Interface, Owned, PCSTR, PCWSTR, PSTR, Result as WinResult};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuTarget {
    /// All in the same folder.
    Items(Vec<PathBuf>),
    /// Folder background (New, Paste, third-party background entries).
    Background(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuResult {
    Dismissed,
    /// The user chose "Rename": the UI starts its own inline rename.
    Rename,
    /// Canonical verb if known ("cut", "copy", "delete", "properties", ...). Already executed by the shell.
    Invoked(Option<String>),
    Failed(String),
}

/// Range of command ids given to the extensions.
const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;

/// Building a menu or running a command for longer than this means that an extension hangs or shows a dialog of its
/// own. The next menu then gets a fresh thread, while the old one goes on serving that extension.
const STUCK: Duration = Duration::from_secs(3);

struct Active {
    host: Host,
    /// Set while the thread is busy with anything but waiting for the user's choice.
    working: Arc<Mutex<Option<Instant>>>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
/// Number of the latest request; older ones that are not on screen yet give way to it.
static LATEST: AtomicU64 = AtomicU64::new(0);

/// The full native shell menu with every installed extension, shown at a screen position (physical pixels).
/// Runs on a dedicated long-lived STA thread with its own hidden owner window and message loop, so slow or broken
/// third-party extensions never freeze the UI. `extended` = Shift was held.
///
/// Only one menu is open at a time: a new request dismisses the previous one.
pub fn show(
    target: MenuTarget,
    x: i32,
    y: i32,
    extended: bool,
    wake: Wake,
) -> Receiver<MenuResult> {
    let (tx, rx) = bounded(1);
    let reply = Reply { tx: Some(tx), wake };
    let id = LATEST.fetch_add(1, Ordering::SeqCst) + 1;
    let mut active = ACTIVE.lock();
    let hung = |a: &Active| {
        a.working
            .lock()
            .is_some_and(|since| since.elapsed() > STUCK)
    };
    if active.as_ref().is_none_or(hung) {
        *active = Host::start("fx-context-menu", forward).map(|host| Active {
            host,
            working: Arc::default(),
        });
    }
    if let Some(Active { host, working }) = &*active {
        let (working, window) = (working.clone(), host.hwnd());
        // Should the job never run, dropping `reply` reports the failure.
        host.run(move || {
            *working.lock() = Some(Instant::now());
            let _idle = Idle(&working);
            reply.send(session(
                &target,
                POINT { x, y },
                extended,
                hwnd(window),
                id,
                &working,
            ));
        });
    }
    rx
}

/// Whether a command chosen from a native menu, or a program part that belongs to one, is still at work inside this
/// process (copying, compressing, a dialog of an extension, ...). It would be cut off if the process ended now, so wait
/// (the event loop has to go on) or ask the user before closing. Cheap enough for every frame. An extension that hangs
/// keeps this `true` for ever, so there has to be a way out.
pub fn busy() -> bool {
    crate::lifetime::is_needed()
}

/// Marks the thread as free again, also after a panic.
struct Idle<'a>(&'a Mutex<Option<Instant>>);
impl Drop for Idle<'_> {
    fn drop(&mut self) {
        *self.0.lock() = None;
    }
}

/// Answers exactly once, whatever happens.
struct Reply {
    tx: Option<Sender<MenuResult>>,
    wake: Wake,
}

impl Reply {
    fn send(mut self, result: MenuResult) {
        self.answer(result);
    }
    fn answer(&mut self, result: MenuResult) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(result);
            (self.wake)();
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.answer(MenuResult::Failed("The menu could not be shown.".into()));
    }
}

/// A menu filled by the shell and its extensions.
struct Built {
    // Dropped in this order: the menu may refer to resources of the handler.
    menu: Owned<HMENU>,
    handler: IContextMenu,
    folder: Option<PathBuf>,
}

fn build(target: &MenuTarget, extended: bool, owner: HWND) -> WinResult<Built> {
    let (handler, folder, mut flags) = match target {
        MenuTarget::Items(paths) => {
            let mut items = Items::default();
            let lists = paths
                .iter()
                .map(|p| Pidl::of(&items.get(p)?))
                .collect::<WinResult<Vec<_>>>()?;
            let raw: Vec<_> = lists.iter().map(Pidl::as_ptr).collect();
            // SAFETY: the absolute lists outlive the call, which copies them.
            let handler = unsafe {
                SHCreateShellItemArrayFromIDLists(&raw)?.BindToHandler(None, &BHID_SFUIObject)?
            };
            let folder = paths.first().and_then(|p| p.parent()).map(Path::to_owned);
            (handler, folder, CMF_CANRENAME | CMF_ITEMMENU)
        }
        MenuTarget::Background(path) => {
            // SAFETY: plain COM calls.
            let handler = unsafe {
                let folder: IShellFolder = shell_item(path)?.BindToHandler(None, &BHID_SFObject)?;
                folder.CreateViewObject::<IContextMenu>(owner)?
            };
            (handler, Some(path.clone()), CMF_NORMAL)
        }
    };
    flags |= CMF_EXPLORE;
    if extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    // SAFETY: the menu is owned by `Built`; ids stay within the announced range.
    unsafe {
        let menu = Owned::new(CreatePopupMenu()?);
        handler
            .QueryContextMenu(*menu, 0, FIRST, LAST, flags)
            .ok()?;
        Ok(Built {
            menu,
            handler,
            folder,
        })
    }
}

fn session(
    target: &MenuTarget,
    at: POINT,
    extended: bool,
    owner: HWND,
    id: u64,
    working: &Mutex<Option<Instant>>,
) -> MenuResult {
    let superseded = || LATEST.load(Ordering::SeqCst) != id;
    if superseded() {
        return MenuResult::Dismissed;
    }
    // Dialogs of extensions appear where their owner is.
    // SAFETY: our own hidden window on this thread.
    let _ = unsafe { SetWindowPos(owner, None, at.x, at.y, 0, 0, SWP_NOZORDER | SWP_NOACTIVATE) };
    let built = match build(target, extended, owner) {
        Ok(built) => built,
        Err(e) => return MenuResult::Failed(message(&e)),
    };
    if superseded() {
        return MenuResult::Dismissed;
    }
    *working.lock() = None;
    let command = track(&built, at, owner);
    *working.lock() = Some(Instant::now());
    let Some(command) = command else {
        return MenuResult::Dismissed;
    };

    let verb = verb_of(&built.handler, command);
    if verb
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("rename"))
    {
        return MenuResult::Rename;
    }
    match invoke(
        &built.handler,
        Command::Id(command),
        built.folder.as_deref(),
        Some(at),
        owner,
    ) {
        Ok(()) => {
            if verb
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("copy") || v.eq_ignore_ascii_case("cut"))
            {
                // Otherwise the files could no longer be pasted once this program is closed.
                // SAFETY: OLE is initialised on this thread; fails harmlessly if the clipboard is not ours.
                let _ = unsafe { OleFlushClipboard() };
            }
            MenuResult::Invoked(verb)
        }
        // Cancelled on the way: part of it may have been done, so it counts as carried out.
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => MenuResult::Invoked(verb),
        Err(e) => MenuResult::Failed(message(&e)),
    }
}

thread_local! {
    /// Handler of the menu on screen, which draws and fills parts of it on demand.
    static OPEN: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

/// Shows the menu and returns the offset of the chosen command.
fn track(built: &Built, at: POINT, owner: HWND) -> Option<u32> {
    struct Close;
    impl Drop for Close {
        fn drop(&mut self) {
            OPEN.with(|open| open.borrow_mut().take());
        }
    }
    OPEN.with(|open| *open.borrow_mut() = Some(built.handler.clone()));
    let _close = Close;
    // SAFETY: menu and window belong to this thread.
    unsafe {
        let before = GetForegroundWindow();
        // Without this the menu would not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(owner);
        let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
            TPM_RIGHTALIGN.0
        } else {
            0
        };
        let flags = TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0 | align;
        let chosen = TrackPopupMenuEx(*built.menu, flags, at.x, at.y, owner, None).0 as u32;
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        if GetForegroundWindow() == owner && !before.is_invalid() {
            let _ = SetForegroundWindow(before);
        }
        (FIRST..=LAST).contains(&chosen).then(|| chosen - FIRST)
    }
}

/// Window procedure hook: owner-drawn items and submenus that are filled when they open ("New", "Send to", ...).
fn forward(_: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let relevant = match msg {
        WM_INITMENUPOPUP | WM_MENUCHAR => true,
        // Zero = sent by a menu, not by a control.
        WM_DRAWITEM | WM_MEASUREITEM => wparam.0 == 0,
        _ => false,
    };
    if !relevant {
        return None;
    }
    // Released before calling out: the extension may cause further messages.
    let handler = OPEN.with(|open| open.borrow().clone())?;
    handle(&handler, msg, wparam, lparam)
}

fn handle(handler: &IContextMenu, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let mut result = LRESULT(0);
    // SAFETY: forwards the arguments of the message unchanged.
    unsafe {
        if let Ok(menu) = handler.cast::<IContextMenu3>() {
            menu.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result))
                .ok()?;
        } else {
            handler
                .cast::<IContextMenu2>()
                .ok()?
                .HandleMenuMsg(msg, wparam, lparam)
                .ok()?;
        }
    }
    Some(if matches!(msg, WM_DRAWITEM | WM_MEASUREITEM) {
        LRESULT(1)
    } else {
        result
    })
}

/// Language-independent name of a command.
fn verb_of(handler: &IContextMenu, command: u32) -> Option<String> {
    let mut buf = [0u16; 256];
    let text = PSTR(buf.as_mut_ptr().cast());
    // SAFETY: with GCS_VERBW the buffer is taken as UTF-16 of the given length in characters; one is kept as terminator.
    unsafe {
        handler.GetCommandString(
            command as usize,
            GCS_VERBW,
            None,
            text,
            buf.len() as u32 - 1,
        )
    }
    .ok()?;
    let verb = crate::util::from_buf(&buf).to_string_lossy().into_owned();
    (!verb.is_empty()).then_some(verb)
}

enum Command<'a> {
    Id(u32),
    Verb(&'a str),
}

fn invoke(
    handler: &IContextMenu,
    command: Command,
    folder: Option<&Path>,
    at: Option<POINT>,
    owner: HWND,
) -> WinResult<()> {
    let (narrow, wide) = match command {
        Command::Id(_) => (Vec::new(), Vec::new()),
        Command::Verb(v) => (v.bytes().chain([0]).collect(), crate::util::wide(v)),
    };
    // A small number in place of the pointer is a command offset (MAKEINTRESOURCE).
    let (verb, verb_w) = match command {
        Command::Id(id) => (
            PCSTR(id as usize as *const u8),
            PCWSTR(id as usize as *const u16),
        ),
        Command::Verb(_) => (PCSTR(narrow.as_ptr()), PCWSTR(wide.as_ptr())),
    };
    let dir = folder.and_then(|f| shell_path(f).ok());
    // SAFETY: plain call.
    let held = |key: u16| unsafe { GetKeyState(i32::from(key)) } < 0;
    let mut mask = SEE_MASK_UNICODE | SEE_MASK_ASYNCOK;
    if at.is_some() {
        mask |= CMIC_MASK_PTINVOKE;
        if held(VK_SHIFT.0) {
            mask |= CMIC_MASK_SHIFT_DOWN;
        }
        if held(VK_CONTROL.0) {
            mask |= CMIC_MASK_CONTROL_DOWN;
        }
    }
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: mask,
        hwnd: owner,
        lpVerb: verb,
        lpVerbW: verb_w,
        lpDirectoryW: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: at.unwrap_or_default(),
        ..Default::default()
    };
    let _running = Running::new();
    // SAFETY: the extended structure starts with the basic one and announces its real size; all strings outlive the call.
    unsafe { handler.InvokeCommand((&raw const info).cast::<CMINVOKECOMMANDINFO>()) }
}

/// Runs a command by its canonical name, without showing a menu. Needs an STA thread that keeps running until done.
pub(crate) fn invoke_verb(item: &IShellItem, verb: &str, owner: HWND) -> Result<(), String> {
    // SAFETY: plain COM calls; the menu is destroyed at the end.
    let result = unsafe {
        (|| {
            let handler: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
            let menu = Owned::new(CreatePopupMenu()?);
            handler
                .QueryContextMenu(*menu, 0, FIRST, LAST, CMF_NORMAL)
                .ok()?;
            invoke(&handler, Command::Verb(verb), None, None, owner)
        })()
    };
    match result {
        Err(e) if e.code() != ERROR_CANCELLED.to_hresult() => Err(message(&e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID, GetSubMenu};

    /// Builds the menu on a host thread, as `show` does, and returns (number of entries, verbs, entries of submenus).
    fn inspect(target: MenuTarget, extended: bool) -> (i32, Vec<String>, i32) {
        let host = Host::start("fx-test-menu", forward).unwrap();
        let (tx, rx) = bounded(1);
        let window = host.hwnd();
        host.run(move || {
            let built = build(&target, extended, hwnd(window)).unwrap();
            // SAFETY: the menu belongs to this thread and lives until the end of the closure.
            unsafe {
                let count = GetMenuItemCount(Some(*built.menu));
                let mut verbs = Vec::new();
                let mut nested = 0;
                for i in 0..count {
                    let id = GetMenuItemID(*built.menu, i);
                    if (FIRST..=LAST).contains(&id) {
                        verbs.extend(verb_of(&built.handler, id - FIRST));
                    }
                    let sub = GetSubMenu(*built.menu, i);
                    if !sub.is_invalid() {
                        // What Windows sends when a submenu is about to open.
                        let _ = handle(
                            &built.handler,
                            WM_INITMENUPOPUP,
                            WPARAM(sub.0 as usize),
                            LPARAM(i as isize),
                        );
                        nested += GetMenuItemCount(Some(sub));
                    }
                }
                tx.send((count, verbs, nested)).unwrap();
            }
        });
        rx.recv_timeout(Duration::from_secs(20)).unwrap()
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn item_menu() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["a.txt", "b.txt"].map(|n| dir.path().join(n)).to_vec();
        for f in &files {
            std::fs::write(f, "x").unwrap();
        }
        let (count, verbs, _) = inspect(MenuTarget::Items(files[..1].to_vec()), false);
        assert!(count > 5);
        for verb in ["copy", "cut", "delete", "rename", "properties"] {
            assert!(
                verbs.iter().any(|v| v == verb),
                "{verb} missing in {verbs:?}"
            );
        }
        let (_, verbs, _) = inspect(MenuTarget::Items(files), true);
        assert!(verbs.iter().any(|v| v == "copy"));
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn background_menu() {
        let dir = tempfile::tempdir().unwrap();
        let (count, verbs, nested) = inspect(MenuTarget::Background(dir.path().into()), true);
        assert!(count > 1 && nested > 1, "{count} {verbs:?} {nested}");
        assert!(verbs.iter().any(|v| v == "properties"), "{verbs:?}");
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn failures_are_reported() {
        let woken = Arc::new(AtomicU64::new(0));
        let wake: Wake = Arc::new({
            let woken = woken.clone();
            move || {
                woken.fetch_add(1, Ordering::SeqCst);
            }
        });
        let missing = MenuTarget::Items(vec![r"C:\no such folder\x".into()]);
        let result = show(missing, 0, 0, false, wake.clone())
            .recv_timeout(Duration::from_secs(20))
            .unwrap();
        assert!(matches!(result, MenuResult::Failed(m) if !m.is_empty()));
        assert_eq!(woken.load(Ordering::SeqCst), 1);
        let (tx, rx) = bounded(1);
        drop(Reply { tx: Some(tx), wake });
        assert!(matches!(rx.recv(), Ok(MenuResult::Failed(_))));

        let dir = tempfile::tempdir().unwrap();
        let _com = crate::util::Apartment::ole();
        assert!(
            invoke_verb(
                &shell_item(dir.path()).unwrap(),
                "fx-no-such-verb",
                HWND::default()
            )
            .is_err()
        );
    }
}
