//! A file given by its handle alone, in the form in which Windows' decoders want it.
use parking_lot::Mutex;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use windows::Win32::Foundation::{
    E_NOTIMPL, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION, STG_E_READFAULT,
};
use windows::Win32::System::Com::{
    ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC, STGTY_STREAM,
    STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::core::{HRESULT, Ref, Result, implement};

/// Read-only. The position is kept here, as the one of the handle may be shared with other processes.
#[implement(IStream)]
pub struct FileStream {
    file: File,
    size: u64,
    position: Mutex<u64>,
}

impl FileStream {
    pub fn new(file: File) -> io::Result<Self> {
        let size = file.metadata()?.len();
        Ok(Self {
            file,
            size,
            position: Mutex::new(0),
        })
    }
}

impl ISequentialStream_Impl for FileStream_Impl {
    fn Read(&self, buffer: *mut c_void, len: u32, read: *mut u32) -> HRESULT {
        let mut position = self.position.lock();
        let mut done = 0;
        let mut result = S_OK;
        if !buffer.is_null() {
            // SAFETY: the caller provides room for `len` bytes, and nobody else uses them during the call. Reading into
            // memory that was not initialised is what this function is for; it is never read here.
            let buffer =
                unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), len as usize) };
            while done < buffer.len() {
                match self.file.seek_read(&mut buffer[done..], *position) {
                    Ok(0) => break,
                    Ok(n) => {
                        done += n;
                        *position += n as u64;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        result = STG_E_READFAULT;
                        break;
                    }
                }
            }
        }
        if !read.is_null() {
            // SAFETY: checked non-null; the caller provides the variable.
            unsafe { read.write(done as u32) };
        }
        if result == S_OK && done < len as usize {
            S_FALSE
        } else {
            result
        }
    }
    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for FileStream_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, new: *mut u64) -> Result<()> {
        let mut position = self.position.lock();
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *position,
            STREAM_SEEK_END => self.size,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *position = base
            .checked_add_signed(offset)
            .ok_or(STG_E_INVALIDFUNCTION)?;
        if !new.is_null() {
            // SAFETY: checked non-null; the caller provides the variable.
            unsafe { new.write(*position) };
        }
        Ok(())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Ok(())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(windows::Win32::Foundation::E_POINTER.into());
        }
        // SAFETY: checked non-null; the caller provides room for the structure. It gets no name.
        unsafe {
            out.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.size,
                ..Default::default()
            })
        };
        Ok(())
    }
    fn Clone(&self) -> Result<IStream> {
        let copy = FileStream {
            file: self.file.try_clone()?,
            size: self.size,
            position: Mutex::new(*self.position.lock()),
        };
        Ok(copy.into())
    }
}
