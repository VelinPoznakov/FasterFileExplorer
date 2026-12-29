//! Lets shell extensions keep this process alive. Commands of the native menu often go on in a thread of their own, as in
//! Explorer, which does not end before they do. They announce it by holding references to an object of the host.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use windows::Win32::UI::Shell::{SHCreateThreadRef, SHSetInstanceExplorer, SHSetThreadRef};
use windows::core::{IUnknown, Interface};

/// Counted by the system's own object.
static REFERENCES: AtomicI32 = AtomicI32::new(0);
/// Commands that have not returned yet.
static COMMANDS: AtomicUsize = AtomicUsize::new(0);

/// The object, as a number because it lives for ever and may be used from any thread. 0 = could not be created.
static OBJECT: OnceLock<usize> = OnceLock::new();

/// Makes the reference available: to the whole process, and to extensions running on the current thread.
pub fn offer() {
    let object = *OBJECT.get_or_init(|| {
        let mut object: Option<IUnknown> = None;
        // SAFETY: the counter is static; the object is free-threaded, as it only counts. Neither function that sets it
        // counts itself, so our own reference is given away and never returned.
        unsafe {
            if SHCreateThreadRef(REFERENCES.as_ptr(), &mut object).is_err() {
                return 0;
            }
            let Some(object) = object else { return 0 };
            SHSetInstanceExplorer(&object);
            object.into_raw() as usize
        }
    });
    let raw = object as *mut std::ffi::c_void;
    // SAFETY: created above, and never destroyed.
    if let Some(object) = unsafe { IUnknown::from_raw_borrowed(&raw) } {
        // SAFETY: affects the current thread only.
        let _ = unsafe { SHSetThreadRef(object) };
    }
}

/// While this exists, a command is running.
pub struct Running(());

impl Running {
    pub fn new() -> Self {
        COMMANDS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        COMMANDS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn is_needed() -> bool {
    COMMANDS.load(Ordering::SeqCst) > 0 || REFERENCES.load(Ordering::SeqCst) > 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Shell::{
        CTF_PROCESS_REF, CTF_THREAD_REF, SHCreateThread, SHGetInstanceExplorer, SHGetThreadRef,
    };

    /// The only test that touches the counters, except for ignored ones.
    #[test]
    fn references_are_noticed() {
        assert!(!is_needed());
        for _ in 0..3 {
            offer();
        }
        std::thread::spawn(offer).join().unwrap();
        assert!(!is_needed(), "{REFERENCES:?}");
        // SAFETY: plain calls.
        let (process, thread) =
            unsafe { (SHGetInstanceExplorer().unwrap(), SHGetThreadRef().unwrap()) };
        assert!(is_needed());
        drop(process);
        assert!(is_needed());
        drop(thread);
        assert!(!is_needed());

        // As extensions do it.
        extern "system" fn work(_: *mut std::ffi::c_void) -> u32 {
            std::thread::sleep(Duration::from_millis(150));
            0
        }
        // SAFETY: the function needs no data.
        assert!(
            unsafe {
                SHCreateThread(
                    Some(work),
                    None,
                    (CTF_PROCESS_REF | CTF_THREAD_REF) as u32,
                    None,
                )
            }
            .is_ok()
        );
        assert!(is_needed());
        let start = Instant::now();
        while is_needed() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(start.elapsed() > Duration::from_millis(100));

        let running = Running::new();
        assert!(is_needed());
        drop(running);
        assert!(!is_needed());
    }
}
