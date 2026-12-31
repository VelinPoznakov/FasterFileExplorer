use super::{Facts, Stamp};
use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS,
    FILE_STANDARD_INFO, FileBasicInfo, FileIdInfo, FileStandardInfo, GetFileInformationByHandle,
    GetFileInformationByHandleEx,
};

pub(super) fn facts(file: &File) -> io::Result<Facts> {
    let mut basic = FILE_BASIC_INFO::default();
    let mut standard = FILE_STANDARD_INFO::default();
    query(file, FileBasicInfo, &mut basic)?;
    query(file, FileStandardInfo, &mut standard)?;
    let (volume, id) = identity(file)?;
    Ok(Facts {
        stamp: Stamp {
            size: u64::try_from(standard.EndOfFile).unwrap_or(0),
            modified: u64::try_from(basic.LastWriteTime).unwrap_or(0),
            changed: u64::try_from(basic.ChangeTime).unwrap_or(0),
            volume,
            id,
        },
        links: standard.NumberOfLinks,
        attrs: basic.FileAttributes,
    })
}

/// Drive and number of the file.
fn identity(file: &File) -> io::Result<(u64, u128)> {
    let mut info = FILE_ID_INFO::default();
    if query(file, FileIdInfo, &mut info).is_ok() {
        let id = u128::from_le_bytes(info.FileId.Identifier);
        if id != 0 && id != u128::MAX {
            return Ok((info.VolumeSerialNumber, id));
        }
    }
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `info` is a valid out pointer.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }?;
    let id = u128::from(info.nFileIndexHigh) << 32 | u128::from(info.nFileIndexLow);
    Ok((info.dwVolumeSerialNumber.into(), id))
}

/// Fixed-size information classes only.
fn query<T: Copy>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS, out: &mut T) -> io::Result<()> {
    // SAFETY: `out` is writable for exactly the size passed; callers pair the class with its plain-old-data struct.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            class,
            (out as *mut T).cast(),
            size_of::<T>() as u32,
        )
    }?;
    Ok(())
}

pub(super) fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(buffer, offset)
}
