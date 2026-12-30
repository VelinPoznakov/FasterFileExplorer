//! The button of a window in the taskbar: the progress of what is going on, and a hint that somebody is waited for.
use crate::util::Apartment;
use crossbeam_channel::{Receiver, Sender};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Shell::{
    ITaskbarList3, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetForegroundWindow,
};
use windows::core::Result;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    #[default]
    None,
    /// Something is going on, but nobody knows for how long.
    Unknown,
    Percent(u8),
    /// Nothing goes on until the user does something.
    Waiting(u8),
}

/// Has a thread of its own, because the calls go to the taskbar, which belongs to another process.
pub struct Button(Sender<Progress>);

impl Button {
    pub fn new(window: isize) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        // Without the thread there is just no progress to see.
        let _ = std::thread::Builder::new()
            .name("taskbar".into())
            .spawn(move || {
                let _com = Apartment::enter();
                let _ = follow(window, &rx);
            });
        Self(tx)
    }
    pub fn show(&self, progress: Progress) {
        let _ = self.0.send(progress);
    }
}

fn follow(window: isize, wanted: &Receiver<Progress>) -> Result<()> {
    let taskbar = open()?;
    while let Ok(first) = wanted.recv() {
        // Only the newest matters if the taskbar is slow.
        let progress = wanted.try_iter().last().unwrap_or(first);
        // Fails while there is no taskbar.
        let _ = apply(&taskbar, window, progress);
    }
    Ok(())
}

fn open() -> Result<ITaskbarList3> {
    // SAFETY: COM is initialised on this thread, and the object stays on it.
    unsafe {
        let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        Ok(taskbar)
    }
}

fn apply(taskbar: &ITaskbarList3, window: isize, progress: Progress) -> Result<()> {
    let window = HWND(window as *mut _);
    let (flag, percent) = match progress {
        Progress::None => (TBPF_NOPROGRESS, None),
        Progress::Unknown => (TBPF_INDETERMINATE, None),
        Progress::Percent(p) => (TBPF_NORMAL, Some(p)),
        Progress::Waiting(p) => (TBPF_PAUSED, Some(p)),
    };
    // SAFETY: a window that is gone only makes the calls fail.
    unsafe {
        if let Some(percent) = percent {
            taskbar.SetProgressValue(window, u64::from(percent), 100)?;
        }
        taskbar.SetProgressState(window, flag)
    }
}

/// UI THREAD. Lets the button blink a few times and stay coloured until the user comes, unless they are here already.
pub fn call_user(window: isize) {
    const BLINKS: u32 = 3;
    let window = HWND(window as *mut _);
    let how = FLASHWINFO {
        cbSize: size_of::<FLASHWINFO>() as u32,
        hwnd: window,
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: BLINKS,
        dwTimeout: 0,
    };
    // SAFETY: the description lives until the call returns; a window that is gone only makes it fail.
    unsafe {
        if GetForegroundWindow() != window {
            let _ = FlashWindowEx(&how);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };
    use windows::core::w;

    /// With a window that is never shown and therefore has no button.
    #[test]
    fn the_taskbar_accepts_every_state() {
        let _com = Apartment::enter();
        // A computer without a desktop has no taskbar.
        let Ok(taskbar) = open() else { return };
        // SAFETY: "STATIC" is a class of the system; the window is destroyed by this thread.
        unsafe {
            let (class, style) = (w!("STATIC"), WINDOW_EX_STYLE(0));
            let window = CreateWindowExW(
                style, class, None, WS_POPUP, 0, 0, 1, 1, None, None, None, None,
            )
            .unwrap();
            for progress in [
                Progress::Unknown,
                Progress::Percent(0),
                Progress::Percent(100),
                Progress::Waiting(50),
                Progress::None,
            ] {
                apply(&taskbar, window.0 as isize, progress).unwrap();
            }
            DestroyWindow(window).unwrap();
        }
    }
}
