//! Small RAII wrappers and conversions shared by the shell modules.
use fx_core::rename::{NameError, validate_name};
use std::ffi::c_void;
use std::ffi::{OsStr, OsString};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use windows::Win32::Foundation::{ERROR_INVALID_NAME, ERROR_SUCCESS, HGLOBAL, HWND};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IDataObject,
};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_HDROP, DROPEFFECT, ReleaseStgMedium};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{
    HKEY, KEY_READ, REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW,
    RegGetValueW, RegOpenKeyExW,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, ILFree, IShellItem, SHCreateDataObject, SHCreateItemFromParsingName,
    SHCreateItemFromRelativeName, SHCreateShellItemArrayFromIDLists, SHGetIDListFromObject, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::Shell::{DROPFILES, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_NOREMOVE, PM_QS_SENDMESSAGE, PM_REMOVE, PeekMessageW,
    TranslateMessage,
};
use windows::core::{Error, Free, HRESULT, HSTRING, PCWSTR, PWSTR, Result};

/// COM apartment for the current scope. Declare it before any COM object so that it is dropped last.
///
/// Needed around every call into shell32, also those that look harmless: when the last thread of the process leaves COM,
/// the system unloads the libraries behind it, even while a thread that never joined is still running code in them.
pub struct Apartment {
    leave: Option<unsafe fn()>,
    _not_send: PhantomData<*const ()>,
}

unsafe fn leave_com() {
    // SAFETY: only called to balance a successful CoInitializeEx on the same thread.
    unsafe { CoUninitialize() }
}
unsafe fn leave_ole() {
    // SAFETY: only called to balance a successful OleInitialize on the same thread.
    unsafe { OleUninitialize() }
}

impl Apartment {
    /// Joins whatever apartment the thread already has, or creates a single-threaded one.
    pub fn enter() -> Self {
        // SAFETY: balanced in Drop; the type is !Send. RPC_E_CHANGED_MODE leaves an existing MTA in place.
        let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
            .is_ok();
        Self {
            leave: ok.then_some(leave_com as unsafe fn()),
            _not_send: PhantomData,
        }
    }
    /// Single-threaded apartment with OLE (clipboard, drag & drop), for threads we own.
    pub fn ole() -> Self {
        // SAFETY: balanced in Drop; the type is !Send.
        let ok = unsafe { OleInitialize(None) }.is_ok();
        Self {
            leave: ok.then_some(leave_ole as unsafe fn()),
            _not_send: PhantomData,
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if let Some(leave) = self.leave {
            // SAFETY: balances the successful initialisation of this same thread.
            unsafe { leave() }
        }
    }
}

/// String allocated with CoTaskMemAlloc.
pub struct CoStr(pub PWSTR);

impl CoStr {
    pub fn os(&self) -> OsString {
        if self.0.is_null() {
            return OsString::new();
        }
        // SAFETY: non-null strings returned by COM are NUL-terminated and stay valid until dropped.
        OsString::from_wide(unsafe { self.0.as_wide() })
    }
}

impl Drop for CoStr {
    fn drop(&mut self) {
        // SAFETY: allocated by COM for us; freeing null is allowed.
        unsafe { CoTaskMemFree(Some(self.0.0.cast_const().cast())) }
    }
}

/// Absolute item ID list.
pub struct Pidl(pub *mut ITEMIDLIST);

impl Pidl {
    pub fn of(item: &IShellItem) -> Result<Self> {
        // SAFETY: plain COM call; ownership of the list is transferred to us.
        Ok(Self(unsafe { SHGetIDListFromObject(item) }?))
    }
    pub fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0
    }
}

impl Drop for Pidl {
    fn drop(&mut self) {
        // SAFETY: owned list from the shell.
        unsafe { ILFree(Some(self.0.cast_const())) }
    }
}

/// UTF-16, NUL-terminated.
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Text up to the first NUL of a fixed buffer.
pub fn from_buf(buf: &[u16]) -> OsString {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
}

/// Whether the system would silently rewrite this name (trailing dot or blank) or take it for a device (`nul`).
/// Such names exist on disk but can only be addressed with a `\\?\` path.
fn is_fragile(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(name) => match name.to_str() {
            Some(name) => matches!(
                validate_name(name),
                Err(NameError::Reserved | NameError::TrailingDotOrSpace)
            ),
            None => matches!(name.as_encoded_bytes().last(), Some(b'.' | b' ')),
        },
        _ => false,
    })
}

/// Text of a path with backslashes only.
fn units(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .map(|c| {
            if c == u16::from(b'/') {
                u16::from(b'\\')
            } else {
                c
            }
        })
        .collect()
}

fn strip<'a>(path: &'a [u16], prefix: &str) -> Option<&'a [u16]> {
    let n = prefix.len();
    (path.len() >= n && prefix.encode_utf16().eq(path[..n].iter().copied())).then(|| &path[n..])
}

/// Form for Win32 file functions that means exactly this path, whatever its length and names.
pub fn verbatim(path: &Path) -> HSTRING {
    let raw = units(path);
    let marked = strip(&raw, r"\\?\").is_some() || strip(&raw, r"\\.\").is_some();
    // A verbatim path is taken literally, so `..` would not work in it.
    let literal = path.is_absolute() && !path.components().any(|c| c == Component::ParentDir);
    if marked || !literal || (raw.len() < 240 && !is_fragile(path)) {
        return HSTRING::from_wide(&raw);
    }
    let (prefix, rest) = strip(&raw, r"\\").map_or((r"\\?\", &raw[..]), |rest| (r"\\?\UNC\", rest));
    let full: Vec<u16> = prefix.encode_utf16().chain(rest.iter().copied()).collect();
    HSTRING::from_wide(&full)
}

/// Always the `\\?\` form, for walking trees of any depth; names below it can simply be appended. `None` if the path is
/// not a complete, normalised one.
pub fn literal(path: &Path) -> Option<PathBuf> {
    let raw = units(path);
    if strip(&raw, r"\\?\").is_some() {
        return Some(path.to_owned());
    }
    let (prefix, rest) = strip(&raw, r"\\").map_or((r"\\?\", &raw[..]), |rest| (r"\\?\UNC\", rest));
    let text = OsString::from_wide(rest);
    let odd = |part: &[u8]| part.is_empty() || part == b"." || part == b"..";
    let inner = text
        .as_encoded_bytes()
        .strip_suffix(b"\\")
        .unwrap_or(text.as_encoded_bytes());
    if !path.is_absolute() || inner.split(|b| *b == b'\\').any(odd) {
        return None;
    }
    let mut full = OsString::from(prefix);
    full.push(text);
    Some(full.into())
}

/// The same for functions of the standard library.
pub fn disk_path(path: &Path) -> PathBuf {
    PathBuf::from(verbatim(path).to_os_string())
}

/// Path without the `\\?\` prefix.
pub fn plain(path: &Path) -> PathBuf {
    let raw = units(path);
    let text = if let Some(rest) = strip(&raw, r"\\?\UNC\") {
        r"\\".encode_utf16().chain(rest.iter().copied()).collect()
    } else if let Some(rest) = strip(&raw, r"\\?\").filter(|r| r.get(1) == Some(&u16::from(b':'))) {
        rest.to_vec()
    } else {
        raw
    };
    PathBuf::from(OsString::from_wide(&text))
}

/// Form for shell functions, which know no `\\?\` paths. Fails for names they would silently turn into another path.
pub fn shell_path(path: &Path) -> Result<HSTRING> {
    let plain = plain(path);
    if is_fragile(&plain) || plain.as_os_str().as_encoded_bytes().starts_with(br"\\?\") {
        return Err(Error::new(
            ERROR_INVALID_NAME.to_hresult(),
            "Windows programs cannot work with this name. Rename the item first.",
        ));
    }
    Ok(HSTRING::from(plain.as_path()))
}

pub fn shell_item(path: impl AsRef<Path>) -> Result<IShellItem> {
    // SAFETY: plain COM call with a valid string.
    unsafe { SHCreateItemFromParsingName(&shell_path(path.as_ref())?, None) }
}

/// Creates items of the same folder ten times faster than `shell_item`, which walks the whole path every time.
#[derive(Default)]
pub struct Items {
    folder: Option<(PathBuf, IShellItem)>,
}

impl Items {
    pub fn get(&mut self, path: &Path) -> Result<IShellItem> {
        let path = PathBuf::from(shell_path(path)?.to_os_string());
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return shell_item(&path);
        };
        if self.folder.as_ref().is_none_or(|(p, _)| p != parent) {
            self.folder = shell_item(parent)
                .ok()
                .map(|item| (parent.to_owned(), item));
        }
        let Some((_, folder)) = &self.folder else {
            return shell_item(&path);
        };
        // SAFETY: plain COM call with a live item and a valid string.
        unsafe { SHCreateItemFromRelativeName(folder, &HSTRING::from(name), None) }
            .or_else(|_| shell_item(&path))
    }
}

pub fn display_name(item: &IShellItem, kind: SIGDN) -> Option<OsString> {
    // SAFETY: plain COM call; CoStr takes ownership of the result.
    unsafe { item.GetDisplayName(kind) }
        .ok()
        .map(|s| CoStr(s).os())
        .filter(|s| !s.is_empty())
}

pub fn item_name(item: &IShellItem) -> Option<String> {
    display_name(item, SIGDN_NORMALDISPLAY).map(|s| s.to_string_lossy().into_owned())
}

/// File-system path of an item (parsing name as a fallback for paths the shell will not convert).
pub fn item_path(item: &IShellItem) -> Option<PathBuf> {
    display_name(item, SIGDN_FILESYSPATH)
        .or_else(|| {
            display_name(item, SIGDN_DESKTOPABSOLUTEPARSING)
                .filter(|s| !s.as_encoded_bytes().starts_with(b"::"))
        })
        .map(PathBuf::from)
}

/// Data object for files. Normally with the shell's own formats; a plain CF_HDROP list, which every program
/// understands, when there are so many files that creating items for them would be noticeable, or overlong paths, for
/// which the shell would substitute short names.
pub fn data_object(paths: &[PathBuf]) -> Result<IDataObject> {
    let plain = paths
        .iter()
        .map(|p| shell_path(p))
        .collect::<Result<Vec<_>>>()?;
    if plain.len() > 200 || plain.iter().any(|p| p.len() >= 260) {
        // SAFETY: creates an empty object.
        let data: IDataObject = unsafe { SHCreateDataObject(None, None, None) }?;
        set_data(&data, CF_HDROP.0, &hdrop_bytes(&plain))?;
        return Ok(data);
    }
    let mut items = Items::default();
    let pidls = paths
        .iter()
        .map(|p| Pidl::of(&items.get(p)?))
        .collect::<Result<Vec<_>>>()?;
    let raw: Vec<_> = pidls.iter().map(Pidl::as_ptr).collect();
    // SAFETY: the absolute lists outlive the call, which copies them.
    unsafe { SHCreateShellItemArrayFromIDLists(&raw)?.BindToHandler(None, &BHID_DataObject) }
}

fn hdrop_bytes(paths: &[HSTRING]) -> Vec<u8> {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    // SAFETY: DROPFILES is plain data without padding (packed).
    let mut out = unsafe {
        std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<DROPFILES>())
    }
    .to_vec();
    for path in paths {
        out.extend(path.iter().chain(&[0]).flat_map(|c| c.to_ne_bytes()));
    }
    out.extend([0, 0]);
    out
}

/// Movable global memory, freed on drop unless ownership was passed on.
pub struct Global(pub HGLOBAL);

impl Global {
    pub fn new(bytes: &[u8]) -> Result<Self> {
        // SAFETY: the block is at least as large as what is copied into it, and unlocked again.
        unsafe {
            let block = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?);
            let target = GlobalLock(block.0);
            if target.is_null() {
                return Err(Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
            let _ = GlobalUnlock(block.0);
            Ok(block)
        }
    }
}

impl Drop for Global {
    fn drop(&mut self) {
        // SAFETY: still owned by us.
        unsafe { self.0.free() }
    }
}

/// Copy of a global memory block; empty for an invalid handle.
///
/// # Safety
/// `block` must be null or a global memory handle that stays valid during the call.
pub unsafe fn global_bytes(block: HGLOBAL) -> Vec<u8> {
    // SAFETY: per contract; the size comes from the system and the block is locked while being read.
    unsafe {
        let source = GlobalLock(block);
        if source.is_null() {
            return Vec::new();
        }
        let bytes = std::slice::from_raw_parts(source.cast::<u8>(), GlobalSize(block)).to_vec();
        let _ = GlobalUnlock(block);
        bytes
    }
}

/// File names of a CF_HDROP block.
///
/// # Safety
/// `files` must be null or valid during the call.
pub unsafe fn hdrop_paths(files: HDROP) -> Vec<PathBuf> {
    if files.is_invalid() {
        return Vec::new();
    }
    // SAFETY: per contract; each buffer has room for the reported length and the NUL.
    unsafe {
        let count = DragQueryFileW(files, u32::MAX, None);
        (0..count)
            .map(|i| {
                let mut buf = vec![0u16; DragQueryFileW(files, i, None) as usize + 1];
                DragQueryFileW(files, i, Some(&mut buf));
                PathBuf::from(from_buf(&buf))
            })
            .filter(|p| p.is_absolute())
            .collect()
    }
}

/// Value of a "... DropEffect" block.
///
/// # Safety
/// `block` must be null or a global memory handle that stays valid during the call.
pub unsafe fn drop_effect(block: *mut c_void) -> DROPEFFECT {
    // SAFETY: per contract.
    let bytes = unsafe { global_bytes(HGLOBAL(block)) };
    DROPEFFECT(bytes.first_chunk().map_or(0, |b| u32::from_ne_bytes(*b)))
}

fn global_format(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

fn set_data(data: &IDataObject, format: u16, bytes: &[u8]) -> Result<()> {
    let block = Global::new(bytes)?;
    let medium = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: block.0 },
        pUnkForRelease: ManuallyDrop::new(None),
    };
    // SAFETY: with `true` the object takes over the block, but only on success.
    unsafe { data.SetData(&global_format(format), &medium, true) }?;
    std::mem::forget(block);
    Ok(())
}

/// Reads a format held in global memory with `read`.
fn with_data<T>(data: &IDataObject, format: u16, read: impl FnOnce(HGLOBAL) -> T) -> Option<T> {
    // SAFETY: the medium is only read as global memory if it is that, and released afterwards.
    unsafe {
        let mut medium = data.GetData(&global_format(format)).ok()?;
        let result = (medium.tymed == TYMED_HGLOBAL.0 as u32).then(|| read(medium.u.hGlobal));
        ReleaseStgMedium(&mut medium);
        result
    }
}

pub fn data_paths(data: &IDataObject) -> Vec<PathBuf> {
    // SAFETY: the block is valid while `with_data` runs the closure.
    with_data(data, CF_HDROP.0, |block| unsafe {
        hdrop_paths(HDROP(block.0))
    })
    .unwrap_or_default()
}

fn format_id(name: PCWSTR) -> u16 {
    // SAFETY: callers pass the CFSTR_ constants. Registered formats fit into 16 bits by definition.
    unsafe { RegisterClipboardFormatW(name) as u16 }
}

pub fn set_drop_effect(data: &IDataObject, name: PCWSTR, effect: DROPEFFECT) -> Result<()> {
    set_data(data, format_id(name), &effect.0.to_ne_bytes())
}

pub fn get_drop_effect(data: &IDataObject, name: PCWSTR) -> Option<DROPEFFECT> {
    // SAFETY: the block is valid while `with_data` runs the closure.
    with_data(data, format_id(name), |block| unsafe {
        drop_effect(block.0)
    })
}

/// Readable text for an error; never empty.
pub fn message(e: &Error) -> String {
    let text = e.message();
    let text = text.trim();
    if text.is_empty() {
        format!("Error 0x{:08X}", e.code().0)
    } else {
        text.to_owned()
    }
}

pub fn hresult_message(hr: HRESULT) -> String {
    message(&Error::from_hresult(hr))
}

pub fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

/// Dispatch everything waiting in this thread's queue.
pub fn pump_pending() {
    let mut msg = MSG::default();
    // SAFETY: standard message loop on the current thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Lets other threads' waiting calls into windows of this thread through, without taking anything from the queue.
pub fn answer_sent_messages() {
    let mut msg = MSG::default();
    // SAFETY: plain call; sent messages are delivered as a side effect.
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE) };
}

/// Thread for one blocking shell call. Panics stay inside; failure to start a thread is reported by `false`.
pub fn spawn_sta(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let _com = Apartment::ole();
            f();
            pump_pending();
        })
        .is_ok()
}

pub fn reg_dword(root: HKEY, key: &str, value: &str) -> Option<u32> {
    let mut out = 0u32;
    let mut len = 4u32;
    // SAFETY: the buffer is exactly the four bytes announced in `len`.
    let r = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(key),
            &HSTRING::from(value),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut out).cast()),
            Some(&mut len),
        )
    };
    (r == ERROR_SUCCESS).then_some(out)
}

/// REG_SZ / REG_EXPAND_SZ (expanded). `value` "" = default value.
pub fn reg_string(root: HKEY, key: &str, value: &str) -> Option<OsString> {
    let (key, value) = (HSTRING::from(key), HSTRING::from(value));
    let mut buf = vec![0u16; 1024];
    for _ in 0..4 {
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: `len` is the size of `buf` in bytes. REG_EXPAND_SZ is expanded by default and then matches RRF_RT_REG_SZ.
        let r = unsafe {
            let flags = REG_ROUTINE_FLAGS(RRF_RT_REG_SZ.0);
            RegGetValueW(
                root,
                &key,
                &value,
                flags,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if r == ERROR_SUCCESS {
            return Some(from_buf(&buf)).filter(|s| !s.is_empty());
        }
        if r != windows::Win32::Foundation::ERROR_MORE_DATA {
            return None;
        }
        buf.resize(buf.len().max(len as usize / 2) * 2, 0);
    }
    None
}

pub fn reg_subkeys(root: HKEY, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut h = HKEY::default();
    // SAFETY: the key handle is closed below; the name buffer is large enough for any key name (255 characters).
    unsafe {
        if RegOpenKeyExW(root, &HSTRING::from(key), None, KEY_READ, &mut h) != ERROR_SUCCESS {
            return out;
        }
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(
                h,
                i,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            ) != ERROR_SUCCESS
            {
                break;
            }
            out.push(from_buf(&name).to_string_lossy().into_owned());
        }
        let _ = RegCloseKey(h);
    }
    out
}

/// Windows directory ("C:\\Windows").
pub fn windows_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: the buffer length is passed along with the slice.
    unsafe {
        windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW(Some(&mut buf))
    };
    PathBuf::from(from_buf(&buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_only_when_needed() {
        assert_eq!(verbatim(Path::new(r"C:/a\b")).to_string_lossy(), r"C:\a\b");
        let long = format!(r"C:\{}", "x".repeat(300));
        assert_eq!(
            verbatim(Path::new(&long)).to_string_lossy(),
            format!(r"\\?\{long}")
        );
        let unc = format!(r"\\srv\share\{}", "x".repeat(300));
        assert_eq!(
            verbatim(Path::new(&unc)).to_string_lossy(),
            format!(r"\\?\UNC\{}", &unc[2..])
        );
        let done = format!(r"\\?\{long}");
        assert_eq!(verbatim(Path::new(&done)).to_string_lossy(), done);
        for name in [r"C:\d\nul", r"C:\d.\x", r"C:\d\x "] {
            assert_eq!(
                verbatim(Path::new(name)).to_string_lossy(),
                format!(r"\\?\{name}")
            );
            assert!(shell_path(Path::new(name)).is_err());
            assert!(shell_path(&PathBuf::from(format!(r"\\?\{name}"))).is_err());
        }
        assert_eq!(literal(Path::new(r"C:\")).unwrap().as_os_str(), r"\\?\C:\");
        assert_eq!(
            literal(Path::new("C:/a/b.")).unwrap().as_os_str(),
            r"\\?\C:\a\b."
        );
        assert_eq!(
            literal(Path::new(r"\\s\d\a")).unwrap().as_os_str(),
            r"\\?\UNC\s\d\a"
        );
        for bad in [r"C:\a\..\b", r"C:\a\.\b", r"C:\a\\b", "a", "C:a", r"\a"] {
            assert_eq!(literal(Path::new(bad)), None, "{bad}");
        }
        assert_eq!(
            plain(&PathBuf::from(verbatim(Path::new(&unc)).to_os_string())),
            Path::new(&unc)
        );
        assert_eq!(
            shell_path(Path::new(r"\\?\C:\a"))
                .unwrap()
                .to_string_lossy(),
            r"C:\a"
        );
    }
}
