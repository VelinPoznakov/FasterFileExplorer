//! Long-lived STA threads that own a hidden window, pump messages for ever and run jobs on request.
use crate::util::Apartment;
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::cell::{Cell, OnceCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EndMenu, GetMessageW, MSG, PostMessageW,
    RegisterClassW, TranslateMessage, WM_APP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

type Job = Box<dyn FnOnce() + Send>;
/// Sees every window message first; `Some` = handled.
pub type Hook = fn(HWND, u32, WPARAM, LPARAM) -> Option<LRESULT>;

const WM_JOBS: u32 = WM_APP + 1;

#[derive(Clone)]
pub struct Host {
    jobs: Sender<Job>,
    hwnd: isize,
}

struct Local {
    jobs: Receiver<Job>,
    hook: Hook,
    busy: Cell<bool>,
}

thread_local! {
    static LOCAL: OnceCell<Local> = const { OnceCell::new() };
}

impl Host {
    pub fn start(name: &str, hook: Hook) -> Option<Self> {
        let (jobs, rx) = unbounded();
        let (ready, started) = bounded(1);
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || thread_main(rx, hook, &ready))
            .ok()?;
        let hwnd = started.recv().ok().flatten()?;
        Some(Self { jobs, hwnd })
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// Queue a job. A popup menu open on this thread is closed so that the job gets its turn.
    pub fn run(&self, job: impl FnOnce() + Send + 'static) -> bool {
        self.jobs.send(Box::new(job)).is_ok()
            // SAFETY: posting to a window is thread-safe; the window lives as long as its thread.
            && unsafe { PostMessageW(Some(crate::util::hwnd(self.hwnd)), WM_JOBS, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

fn thread_main(jobs: Receiver<Job>, hook: Hook, ready: &Sender<Option<isize>>) {
    let _com = Apartment::ole();
    crate::lifetime::offer();
    LOCAL.with(|l| {
        let _ = l.set(Local {
            jobs,
            hook,
            busy: Cell::new(false),
        });
    });
    // Menus and dialogs have to be sharp on every monitor, and positions are in physical pixels.
    // SAFETY: only affects windows created by this thread from now on.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let class = w!("FasterFileExplorerShellHost");
    // SAFETY: the class outlives the process' windows (static name, static procedure); registering it again from
    // another host thread merely fails. The window is created, used and pumped on this thread only.
    unsafe {
        let instance = GetModuleHandleW(PCWSTR::null())
            .map(Into::into)
            .unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        let window = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class,
            class,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        );
        let Ok(window) = window else {
            let _ = ready.send(None);
            return;
        };
        let _ = ready.send(Some(window.0 as isize));
        let mut msg = MSG::default();
        loop {
            // WM_QUIT is ignored: a careless shell extension must not end this thread.
            if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Unwinding out of a window procedure would abort the process.
    let handled = catch_unwind(|| {
        if msg == WM_JOBS {
            run_jobs();
            return Some(LRESULT(0));
        }
        let hook = LOCAL.with(|l| l.get().map(|l| l.hook))?;
        hook(hwnd, msg, wparam, lparam)
    });
    if let Ok(Some(result)) = handled {
        return result;
    }
    // SAFETY: default processing with the unchanged arguments.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_jobs() {
    LOCAL.with(|l| {
        let Some(local) = l.get() else { return };
        if local.busy.replace(true) {
            // Re-entered from a modal loop of the running job: close its menu; the outer loop below continues.
            // SAFETY: affects only menus of this thread; fails harmlessly when there is none.
            let _ = unsafe { EndMenu() };
            return;
        }
        while let Ok(job) = local.jobs.try_recv() {
            let _ = catch_unwind(AssertUnwindSafe(job));
        }
        local.busy.set(false);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_jobs_and_survives_panics() {
        let host = Host::start("fx-test-host", |_, _, _, _| None).unwrap();
        let (tx, rx) = unbounded();
        assert!(host.run(|| panic!("expected by the test")));
        for i in 0..100 {
            let tx = tx.clone();
            assert!(host.run(move || tx.send(i).unwrap()));
        }
        let got: Vec<i32> = (0..100)
            .map(|_| rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap())
            .collect();
        assert_eq!(got, (0..100).collect::<Vec<_>>());
    }
}
