#[cfg(target_os = "macos")]
use crate::mac::monitors;
#[cfg(windows)]
use windows::Win32::Foundation::{LPARAM, RECT};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
#[cfg(windows)]
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetThreadDpiAwarenessContext,
};
#[cfg(windows)]
use windows::core::BOOL;

/// Work area in physical pixels of the virtual desktop, and pixels per point.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Monitor {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub scale: f32,
}

#[cfg(windows)]
extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut dpi, mut same) = (96u32, 96u32);
    // SAFETY: `list` is the vector passed by `monitors`, which waits for the enumeration; the other pointers are locals.
    unsafe {
        let known = GetMonitorInfoW(monitor, &mut info).as_bool();
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
        if let Some(list) = (list.0 as *mut Vec<Monitor>).as_mut().filter(|_| known) {
            let r = info.rcWork;
            list.push(Monitor {
                left: r.left as f32,
                top: r.top as f32,
                right: r.right as f32,
                bottom: r.bottom as f32,
                scale: dpi as f32 / 96.0,
            });
        }
    }
    true.into()
}

#[cfg(windows)]
fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: the callback runs before the call returns. The awareness is switched for this thread only, and back:
    // otherwise the numbers would be virtualised if the process has not declared its awareness yet.
    unsafe {
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&raw mut list as isize));
        if !old.0.is_null() {
            SetThreadDpiAwarenessContext(old);
        }
    }
    list
}

/// Checks a saved window rectangle against the monitors connected now. `None` = do not use the saved position.
///
/// Unit, in and out: points as egui reports them (at zoom factor 1) for a window, i.e. physical virtual-desktop pixels
/// divided by the scale factor (DPI / 96) **of the monitor the window was on**; also for x and y. `x`, `y` are the outer
/// top left corner, `w`, `h` the inner size. Since the points do not say which monitor that was, each monitor is tried
/// with its own scale factor, and the one showing most of the title bar is taken.
///
/// Accepted if at least 100 x 16 points of the title bar lie in the work area of one monitor, so that the window can be
/// grabbed. A window larger than the work area is shrunk and moved into it.
///
/// With monitors of different scale factors the toolkit converts the position by the factor of the monitor on which the
/// window is first created, so it may still appear elsewhere than before.
pub fn visible_window_rect(x: f32, y: f32, w: f32, h: f32) -> Option<(f32, f32, f32, f32)> {
    fit((x, y, w, h), &monitors())
}

type Rect = (f32, f32, f32, f32);

fn fit((x, y, w, h): Rect, monitors: &[Monitor]) -> Option<Rect> {
    /// Height of a standard title bar.
    const TITLE: f32 = 32.0;
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || w < 50.0 || h < 50.0 {
        return None;
    }
    let overlap = |a: f32, a_len: f32, b: f32, b_end: f32| (a + a_len).min(b_end) - a.max(b);
    let (_, m) = monitors
        .iter()
        .map(|m| {
            let s = m.scale;
            Monitor {
                left: m.left / s,
                top: m.top / s,
                right: m.right / s,
                bottom: m.bottom / s,
                scale: s,
            }
        })
        .filter_map(|m| {
            let across = overlap(x, w, m.left, m.right);
            let down = overlap(y, TITLE, m.top, m.bottom);
            (across >= w.min(100.0) && down >= 16.0).then_some((across * down, m))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))?;
    let (max_w, max_h) = (m.right - m.left, m.bottom - m.top - TITLE);
    let (x, w) = if w > max_w { (m.left, max_w) } else { (x, w) };
    let (y, h) = if h > max_h { (m.top, max_h) } else { (y, h) };
    Some((x, y, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Monitor = Monitor {
        left: 0.0,
        top: 0.0,
        right: 1920.0,
        bottom: 1040.0,
        scale: 1.0,
    };
    const LEFT_150: Monitor = Monitor {
        left: -2880.0,
        top: 0.0,
        right: 0.0,
        bottom: 1740.0,
        scale: 1.5,
    };

    #[test]
    fn keeps_visible_windows() {
        let r = (100.0, 50.0, 1180.0, 740.0);
        assert_eq!(fit(r, &[MAIN]), Some(r));
        // Mostly off to the right, or at the bottom, but the title bar can be grabbed.
        for r in [
            (1800.0, 50.0, 800.0, 600.0),
            (100.0, 1000.0, 800.0, 600.0),
            (-8.0, -8.0, 800.0, 600.0),
        ] {
            assert_eq!(fit(r, &[MAIN]), Some(r));
        }
    }

    #[test]
    fn rejects_unreachable_windows() {
        for r in [
            (2000.0, 50.0, 800.0, 600.0),
            (1850.0, 50.0, 800.0, 600.0),
            (100.0, 1035.0, 800.0, 600.0),
            (100.0, -300.0, 800.0, 600.0),
            (-1500.0, 100.0, 800.0, 600.0),
            (-32000.0, -32000.0, 160.0, 60.0),
            (f32::NAN, 0.0, 800.0, 600.0),
            (0.0, 0.0, 0.0, 0.0),
        ] {
            assert_eq!(fit(r, &[MAIN]), None, "{r:?}");
        }
        assert_eq!(fit((0.0, 0.0, 800.0, 600.0), &[]), None);
    }

    #[test]
    fn uses_the_scale_of_each_monitor() {
        // Physical -2700 on the 150 % monitor.
        let r = (-1800.0, 100.0, 800.0, 600.0);
        assert_eq!(fit(r, &[MAIN, LEFT_150]), Some(r));
        // Beyond its edge, although -2100 would be inside when taken for pixels.
        assert_eq!(fit((-2100.0, 100.0, 250.0, 600.0), &[MAIN, LEFT_150]), None);
    }

    #[test]
    fn shrinks_oversized_windows() {
        assert_eq!(
            fit((-200.0, 10.0, 3000.0, 2000.0), &[MAIN]),
            Some((0.0, 0.0, 1920.0, 1008.0))
        );
        assert_eq!(
            fit((-1800.0, 10.0, 2500.0, 600.0), &[LEFT_150]),
            Some((-1920.0, 10.0, 1920.0, 600.0))
        );
    }

    #[test]
    fn finds_a_real_monitor() {
        let list = monitors();
        assert!(list.iter().all(|m| m.right > m.left && m.scale >= 0.5));
        if let Some(m) = list.first() {
            let (x, y) = (m.left / m.scale + 10.0, m.top / m.scale + 10.0);
            assert!(visible_window_rect(x, y, 300.0, 200.0).is_some());
        }
    }
}
