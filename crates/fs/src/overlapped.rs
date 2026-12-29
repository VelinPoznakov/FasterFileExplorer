//! Safe ownership of an asynchronous request: the memory it writes to stays put and alive until the kernel is done.
use crate::win::{Handle, is_win32};
use std::io;
use std::sync::Arc;
use windows::Win32::Foundation::{ERROR_IO_PENDING, HANDLE};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::CreateEventW;
use windows::core::PCWSTR;

pub(crate) fn event() -> io::Result<Handle> {
    // SAFETY: no pointers are passed. Manual reset, initially not signalled, unnamed.
    Ok(Handle::new(unsafe {
        CreateEventW(None, true, false, PCWSTR::null())
    }?))
}

struct Block<T> {
    overlapped: OVERLAPPED,
    data: T,
}

/// One reusable request slot with its output `data`.
pub(crate) struct Request<T> {
    file: Arc<Handle>,
    event: Handle,
    /// From `Box::into_raw`; the kernel may write through it while `pending`.
    block: *mut Block<T>,
    pending: bool,
}

impl<T> Request<T> {
    pub fn new(file: Arc<Handle>, data: T) -> io::Result<Self> {
        let event = event()?;
        let block = Box::into_raw(Box::new(Block {
            overlapped: OVERLAPPED::default(),
            data,
        }));
        Ok(Self {
            file,
            event,
            block,
            pending: false,
        })
    }

    /// Signalled when the request has completed.
    pub fn event(&self) -> HANDLE {
        self.event.raw()
    }

    /// Issue a request. `call` gets the file, the output data and the OVERLAPPED to pass on.
    ///
    /// # Safety
    /// `call` must only start one overlapped operation with exactly these arguments, which writes nothing but `T`-valid
    /// data into the output, and must not keep the pointers otherwise.
    pub unsafe fn start(
        &mut self,
        call: impl FnOnce(HANDLE, *mut T, *mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<()> {
        debug_assert!(!self.pending);
        // SAFETY: nothing is pending, so the block is exclusively ours; the pointers stay valid until `finish` or `drop`.
        let result = unsafe {
            (*self.block).overlapped = OVERLAPPED {
                hEvent: self.event.raw(),
                ..Default::default()
            };
            call(
                self.file.raw(),
                &raw mut (*self.block).data,
                &raw mut (*self.block).overlapped,
            )
        };
        match result.map_err(io::Error::from) {
            Err(e) if !is_win32(&e, &[ERROR_IO_PENDING]) => Err(e),
            _ => {
                self.pending = true;
                Ok(())
            }
        }
    }

    /// Wait for completion: number of bytes written, and the data.
    pub fn finish(&mut self) -> io::Result<(usize, &T)> {
        debug_assert!(self.pending);
        let mut bytes = 0;
        // SAFETY: the request was started with this file and OVERLAPPED. After the wait the kernel is done with the block.
        let result = unsafe {
            GetOverlappedResult(
                self.file.raw(),
                &raw const (*self.block).overlapped,
                &mut bytes,
                true,
            )
        };
        self.pending = false;
        result?;
        // SAFETY: not pending any more, so there is no writer.
        Ok((bytes as usize, unsafe { &(*self.block).data }))
    }
}

impl<T> Drop for Request<T> {
    fn drop(&mut self) {
        if self.pending {
            // SAFETY: the OVERLAPPED belongs to a request on this file. Failure means that it has completed already.
            let _ =
                unsafe { CancelIoEx(self.file.raw(), Some(&raw const (*self.block).overlapped)) };
            let _ = self.finish();
        }
        // SAFETY: created by `Box::into_raw`, freed only here, and the kernel does not use it any more.
        drop(unsafe { Box::from_raw(self.block) });
    }
}
