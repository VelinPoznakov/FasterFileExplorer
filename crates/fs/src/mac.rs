//! What the `libc` crate does not declare: parts of Core Foundation and of the scheduling policies.
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::io;

pub(crate) type CFTypeRef = *const c_void;
pub(crate) type CFIndex = isize;

#[repr(C)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFRelease(object: CFTypeRef);
    fn CFArrayCreate(
        allocator: CFTypeRef,
        values: *const CFTypeRef,
        count: CFIndex,
        callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFArrayGetCount(array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: CFIndex) -> CFTypeRef;
    fn CFLocaleCopyPreferredLanguages() -> CFTypeRef;
    fn CFStringConvertWindowsCodepageToEncoding(page: u32) -> u32;
    fn CFStringCreateWithBytes(
        allocator: CFTypeRef,
        bytes: *const u8,
        length: CFIndex,
        encoding: u32,
        external: u8,
    ) -> CFTypeRef;
    fn CFStringCreateWithFileSystemRepresentation(
        allocator: CFTypeRef,
        path: *const c_char,
    ) -> CFTypeRef;
    fn CFStringCreateMutableCopy(
        allocator: CFTypeRef,
        max_length: CFIndex,
        string: CFTypeRef,
    ) -> CFTypeRef;
    fn CFStringNormalize(string: CFTypeRef, form: CFIndex);
    fn CFStringGetLength(string: CFTypeRef) -> CFIndex;
    fn CFStringGetCharacters(string: CFTypeRef, range: CFRange, units: *mut u16);
}

unsafe extern "C" {
    fn getiopolicy_np(kind: c_int, scope: c_int) -> c_int;
    fn setiopolicy_np(kind: c_int, scope: c_int, policy: c_int) -> c_int;
    fn pthread_set_qos_class_self_np(class: c_uint, relative_priority: c_int) -> c_int;
}

/// An object of Core Foundation that belongs to us.
pub(crate) struct Object(CFTypeRef);

impl Object {
    /// `None` for a null pointer, which means that the object could not be created.
    ///
    /// # Safety
    /// The caller passes on its ownership of a valid object.
    unsafe fn new(raw: CFTypeRef) -> Option<Self> {
        // Not `then_some`: that would make the object first, and drop, that is release, it if the pointer is null.
        (!raw.is_null()).then(|| Self(raw))
    }
    pub(crate) fn raw(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        // SAFETY: we own the object and nobody uses it after drop.
        unsafe { CFRelease(self.0) };
    }
}

/// An array with one path.
pub(crate) fn path_array(path: &std::ffi::CStr) -> Option<Object> {
    // SAFETY: `path` is NUL-terminated; the array keeps its own reference to the string.
    unsafe {
        let null = std::ptr::null();
        let string = Object::new(CFStringCreateWithFileSystemRepresentation(
            null,
            path.as_ptr(),
        ))?;
        Object::new(CFArrayCreate(
            null,
            &string.raw(),
            1,
            &raw const kCFTypeArrayCallBacks,
        ))
    }
}

/// The language that the user prefers, such as "bg-BG".
pub(crate) fn preferred_language() -> Option<String> {
    // SAFETY: the array is alive while its first element, a string, is used.
    unsafe {
        let languages = Object::new(CFLocaleCopyPreferredLanguages())?;
        (CFArrayGetCount(languages.raw()) > 0)
            .then(|| String::from_utf16_lossy(&units(CFArrayGetValueAtIndex(languages.raw(), 0))))
    }
}

/// # Safety
/// `string` is a valid CFString.
unsafe fn units(string: CFTypeRef) -> Vec<u16> {
    // SAFETY: the buffer has room for the whole length.
    unsafe {
        let length = CFStringGetLength(string);
        let mut units = vec![0; length.unsigned_abs()];
        let range = CFRange {
            location: 0,
            length,
        };
        CFStringGetCharacters(string, range, units.as_mut_ptr());
        units
    }
}

/// How Core Foundation calls a Windows code page, if it knows it.
pub(crate) fn encoding_of(page: u32) -> Option<u32> {
    const INVALID: u32 = u32::MAX;
    // SAFETY: no preconditions.
    Some(unsafe { CFStringConvertWindowsCodepageToEncoding(page) }).filter(|&e| e != INVALID)
}

/// `None` if some of the bytes mean nothing in this encoding.
pub(crate) fn decode(bytes: &[u8], encoding: u32) -> Option<String> {
    let string = string(bytes, encoding)?;
    // SAFETY: a valid string.
    Some(String::from_utf16_lossy(&unsafe { units(string.raw()) }))
}

fn string(bytes: &[u8], encoding: u32) -> Option<Object> {
    // SAFETY: a plain buffer, its length is passed along.
    unsafe {
        Object::new(CFStringCreateWithBytes(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as CFIndex,
            encoding,
            0,
        ))
    }
}

/// A name with letters such as "й" as one character each, the way they are typed. Older volumes and programs store
/// the letter and its mark one after the other; `None` if this name has none of these.
pub(crate) fn composed(name: &str) -> Option<String> {
    const UTF_8: u32 = 0x0800_0100;
    const FORM_C: CFIndex = 2;
    // Marks, the voicing of Japanese syllables, and parts of Korean ones.
    let is_part =
        |c| matches!(c, '\u{300}'..='\u{36F}' | '\u{3099}' | '\u{309A}' | '\u{1100}'..='\u{11FF}');
    if name.is_ascii() || !name.contains(is_part) {
        return None;
    }
    let name = string(name.as_bytes(), UTF_8)?;
    // SAFETY: a valid string, and a copy of it that may be changed and is ours alone.
    unsafe {
        let copy = Object::new(CFStringCreateMutableCopy(std::ptr::null(), 0, name.raw()))?;
        CFStringNormalize(copy.raw(), FORM_C);
        Some(String::from_utf16_lossy(&units(copy.raw())))
    }
}

/// Whether reading what is only in the cloud downloads it.
const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: c_int = 3;
const IOPOL_SCOPE_THREAD: c_int = 1;
pub(crate) const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: c_int = 1;

/// The previous policy of this thread.
pub(crate) fn set_download_policy(policy: c_int) -> io::Result<c_int> {
    let (kind, scope) = (
        IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
        IOPOL_SCOPE_THREAD,
    );
    // SAFETY: both concern the current thread only.
    unsafe {
        let previous = getiopolicy_np(kind, scope);
        if previous < 0 || setiopolicy_np(kind, scope, policy) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(previous)
    }
}

/// See `walk`: this class is for longer work whose result the user is waiting for, but not at every moment.
pub(crate) fn yield_to_other_programs() {
    const QOS_CLASS_UTILITY: c_uint = 0x11;
    // SAFETY: concerns the current thread only.
    let _ = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0) };
}

/// For work that nobody is waiting for. Also puts what the thread reads and writes behind that of others.
pub(crate) fn work_in_background() {
    const QOS_CLASS_BACKGROUND: c_uint = 0x09;
    // SAFETY: concerns the current thread only.
    let _ = unsafe { pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0) };
}
