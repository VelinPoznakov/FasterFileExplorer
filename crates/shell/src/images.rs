use crate::helper::Outcome;
use crate::util::{Apartment, Items, pump_pending, shell_item};
use fx_core::ops::Wake;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    GetDIBits, GetObjectW, HBITMAP,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{CreateBindCtx, STGM_CREATE, STGM_READWRITE};
use windows::Win32::System::Threading::{
    CreateSemaphoreW, GetCurrentThread, INFINITE, ReleaseSemaphore, SetThreadPriority,
    THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::Shell::{
    IFileSystemBindData, IFileSystemBindData_Impl, IShellItemImageFactory,
    SHCreateItemFromParsingName, SHDefExtractIconW, SHGSI_ICONLOCATION, SHGetStockIconInfo,
    SHSTOCKICONID, SHSTOCKICONINFO, SIID_DESKTOPPC, SIID_MYNETWORK, SIID_RECYCLER,
    SIID_RECYCLERFULL, SIIGBF_ICONONLY, STR_FILE_SYS_BIND_DATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetIconInfo, HICON, ICONINFO, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT,
};
use windows::core::{Free, HRESULT, HSTRING, Interface, Owned, PCWSTR, implement};

/// Missing from the metadata.
const E_PENDING: HRESULT = HRESULT(0x8000_000A_u32 as i32);

/// What to draw. Doubles as the cache key on the UI side.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ImageKey {
    /// Generic icon of a file type; `ext` lower-case, "" = unknown file. No file access.
    Ext {
        ext: String,
        px: u32,
    },
    /// Generic folder.
    Folder {
        px: u32,
    },
    /// Icon specific to this item (exe, lnk, ico, url, drives, special/customised folders).
    Item {
        path: PathBuf,
        px: u32,
    },
    /// Content thumbnail, for the types of `thumbnail::is_supported`; `None` for all others, for files that are only in
    /// the cloud, and with `cached_only`. `stamp` = modified time, only to invalidate caches.
    Thumb {
        path: PathBuf,
        px: u32,
        stamp: u64,
        cached_only: bool,
    },
    ThisPc {
        px: u32,
    },
    RecycleBin {
        px: u32,
        full: bool,
    },
    Network {
        px: u32,
    },
}

/// Premultiplied RGBA, tightly packed, top-down.
#[derive(Clone, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Three pools of worker threads: icons come from the shell, pictures from our own decoder (`thumbnail`), videos and
/// documents from a helper process. So slow ones never delay the others. LIFO: newest requests first, so what is on screen now wins while scrolling.
pub struct ImageLoader {
    icons: Arc<Pool>,
    thumbs: Arc<Pool>,
    foreign: Arc<Pool>,
}

impl ImageLoader {
    pub fn new(wake: Wake) -> Self {
        // Decoding keeps a processor core busy; most of them are left to other programs.
        let decoders =
            std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(1, 4));
        Self {
            icons: Pool::new("fx-icons", 2, Work::Shell, wake.clone()),
            thumbs: Pool::new("fx-thumbs", decoders, Work::Decoding, wake.clone()),
            // The helper does one thing at a time.
            foreign: Pool::new("fx-foreign", 1, Work::Waiting, wake),
        }
    }
    /// Non-blocking; a key already queued or in flight is ignored.
    pub fn request(&self, key: ImageKey) {
        let pool = match &key {
            ImageKey::Thumb { path, .. } => {
                let ext = path.extension().unwrap_or_default().to_string_lossy();
                if crate::helper::supports(&ext) {
                    &self.foreign
                } else {
                    &self.thumbs
                }
            }
            _ => &self.icons,
        };
        pool.request(key);
    }
    /// Forget queued (not started) thumbnail requests, e.g. on navigation. They may be requested again.
    pub fn clear_pending(&self) {
        for pool in [&self.thumbs, &self.foreign] {
            let mut state = pool.state.lock();
            let State {
                queue,
                known,
                again,
                ..
            } = &mut *state;
            for key in queue.drain(..) {
                again.remove(&key);
                known.remove(&key);
            }
        }
    }
    /// Finished images since the last call; `None` = no image available.
    pub fn poll(&self) -> Vec<(ImageKey, Option<Image>)> {
        let mut out = self.icons.take_done();
        out.append(&mut self.thumbs.take_done());
        out.append(&mut self.foreign.take_done());
        out
    }
}

impl Drop for ImageLoader {
    /// Lets shell calls under way come to an end: a process that disappears in the middle of one can leave services shared
    /// by the whole system in disorder. Only a call that really hangs is given up.
    fn drop(&mut self) {
        self.icons.close();
        self.thumbs.close();
        self.foreign.close();
        crate::helper::shut_down();
        let start = Instant::now();
        while !self.icons.state.lock().workers.is_empty()
            && start.elapsed() < Duration::from_secs(2)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// What the threads of a pool do.
#[derive(Clone, Copy, PartialEq)]
enum Work {
    /// Calls into the shell, which need COM.
    Shell,
    /// Computation, which gives way to everything else.
    Decoding,
    /// Waiting for the helper process.
    Waiting,
}

impl Work {
    /// A worker busy with one image for this long is written off and replaced.
    fn stuck(self) -> Duration {
        match self {
            Self::Shell | Self::Decoding => Duration::from_secs(20),
            // The helper has limits of its own, and a second thread could only wait as well.
            Self::Waiting => Duration::from_secs(600),
        }
    }
}

/// Including those written off.
const MAX_THREADS: usize = 4;

struct Pool {
    name: &'static str,
    size: usize,
    work: Work,
    wake: Wake,
    /// Counts queued keys. A kernel object (not a Condvar) because waiting STA threads have to pump messages.
    signal: Signal,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Newest last.
    queue: Vec<ImageKey>,
    /// Did not work the first time, for reasons that may have passed when the rest is done. Only tried once more.
    again: HashSet<ImageKey>,
    /// Queued, in flight or finished but not polled yet.
    known: HashSet<ImageKey>,
    done: Vec<(ImageKey, Option<Image>)>,
    workers: Vec<Worker>,
    next_id: u32,
    closed: bool,
}

struct Worker {
    id: u32,
    busy_since: Option<Instant>,
    /// Takes no more work, but may still be using COM.
    leaving: bool,
}

impl State {
    /// Returns true if the image is to be tried once more, behind everything else.
    fn finish(&mut self, key: ImageKey, outcome: Outcome) -> bool {
        let image = match outcome {
            Outcome::Done(image) => image,
            Outcome::Later if !self.closed && self.again.insert(key.clone()) => {
                self.queue.insert(0, key);
                return true;
            }
            Outcome::Later => None,
        };
        self.again.remove(&key);
        self.done.push((key, image));
        false
    }

    fn healthy(&self, work: Work) -> usize {
        self.workers
            .iter()
            .filter(|w| !w.leaving && w.busy_since.is_none_or(|t| t.elapsed() < work.stuck()))
            .count()
    }
}

struct Signal(HANDLE);
// SAFETY: a semaphore handle may be used from any thread.
unsafe impl Send for Signal {}
// SAFETY: as above.
unsafe impl Sync for Signal {}

impl Signal {
    fn post(&self, count: usize) {
        // SAFETY: valid handle; an overflowing count only makes the call fail.
        let _ = unsafe { ReleaseSemaphore(self.0, count as i32, None) };
    }
    /// Waits for the signal or for window messages.
    fn wait(&self) {
        // SAFETY: valid handle. A failed wait must not turn into a busy loop.
        let r = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&[self.0]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if r.0 == u32::MAX {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: we own the handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Pool {
    fn new(name: &'static str, size: usize, work: Work, wake: Wake) -> Arc<Self> {
        // SAFETY: plain call. Without a semaphore `wait` degrades to polling every 20 ms.
        let signal = Signal(
            unsafe { CreateSemaphoreW(None, 0, i32::MAX, PCWSTR::null()) }.unwrap_or_default(),
        );
        Arc::new(Self {
            name,
            size,
            work,
            wake,
            signal,
            state: Mutex::default(),
        })
    }

    fn request(self: &Arc<Self>, key: ImageKey) {
        let mut state = self.state.lock();
        if !state.known.insert(key.clone()) {
            return;
        }
        state.queue.push(key);
        while state.healthy(self.work) < self.size && state.workers.len() < MAX_THREADS {
            let id = state.next_id;
            state.next_id += 1;
            state.workers.push(Worker {
                id,
                busy_since: None,
                leaving: false,
            });
            let pool = self.clone();
            if std::thread::Builder::new()
                .name(self.name.into())
                .spawn(move || {
                    pool.work(id);
                    // Only now has the thread left COM, so whoever waits for it may go on.
                    pool.state.lock().workers.retain(|w| w.id != id);
                })
                .is_err()
            {
                state.workers.pop();
                break;
            }
        }
        drop(state);
        self.signal.post(1);
    }

    fn take_done(&self) -> Vec<(ImageKey, Option<Image>)> {
        let mut state = self.state.lock();
        let done = std::mem::take(&mut state.done);
        for (key, _) in &done {
            state.known.remove(key);
        }
        done
    }

    fn close(&self) {
        let mut state = self.state.lock();
        state.closed = true;
        state.queue.clear();
        let threads = state.workers.len();
        drop(state);
        self.signal.post(threads);
    }

    fn work(&self, id: u32) {
        let _com = (self.work == Work::Shell).then(Apartment::enter);
        if self.work == Work::Decoding {
            // SAFETY: affects this thread only.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        }
        let mut items = Items::default();
        let stopped = || self.state.lock().closed;
        loop {
            let job = {
                let mut state = self.state.lock();
                // A written-off worker that came back after all is surplus once it has been replaced.
                let surplus = state.closed || state.healthy(self.work) > self.size;
                let job = if surplus { None } else { state.queue.pop() };
                if let Some(me) = state.workers.iter_mut().find(|w| w.id == id) {
                    me.busy_since = job.is_some().then(Instant::now);
                    me.leaving = surplus;
                }
                if surplus {
                    return;
                }
                job
            };
            let Some(key) = job else {
                self.signal.wait();
                pump_pending();
                continue;
            };
            let result = catch_unwind(AssertUnwindSafe(|| load_here(&key, &mut items, &stopped)));
            pump_pending();
            let again = self
                .state
                .lock()
                .finish(key, result.unwrap_or(Outcome::Done(None)));
            if again {
                self.signal.post(1);
                continue;
            }
            (self.wake)();
        }
    }
}

/// Synchronous variant (tests, one-offs).
pub fn load(key: &ImageKey) -> Option<Image> {
    let _com = Apartment::enter();
    match load_here(key, &mut Items::default(), &|| false) {
        Outcome::Done(image) => image,
        Outcome::Later => None,
    }
}

/// Needs COM on the current thread.
fn load_here(key: &ImageKey, items: &mut Items, stopped: &dyn Fn() -> bool) -> Outcome {
    match key {
        // There is no cache on disk: what is asked for "only if cached" is not there.
        ImageKey::Thumb {
            path,
            px,
            cached_only: false,
            ..
        } => crate::thumbnail::try_load(path, *px, stopped),
        _ => Outcome::Done(icon(key, items)),
    }
}

fn icon(key: &ImageKey, items: &mut Items) -> Option<Image> {
    match key {
        ImageKey::Ext { ext, px } => type_icon(ext, *px),
        ImageKey::Folder { px } => folder_icon(*px),
        ImageKey::Item { path, px } => {
            let attrs = crate::places::attributes(path)?;
            if attrs & fx_core::entry::ATTR_DIRECTORY == 0 && is_cloud_only(attrs) {
                // Reading its own icon would download the file.
                let ext = path
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase();
                return type_icon(&ext, *px);
            }
            if attrs & fx_core::entry::ATTR_DIRECTORY != 0 {
                // Parsed as a full path, so that cloud roots and the like are recognised and show their registered
                // icon; as a child of its folder the same item is just a folder.
                return factory_image(&shell_item(path).ok()?.cast().ok()?, *px);
            }
            factory_image(&item_factory(items, path)?, *px)
        }
        ImageKey::Thumb { .. } => None,
        ImageKey::ThisPc { px } => stock_icon(SIID_DESKTOPPC, *px),
        ImageKey::RecycleBin { px, full } => stock_icon(
            if *full {
                SIID_RECYCLERFULL
            } else {
                SIID_RECYCLER
            },
            *px,
        ),
        ImageKey::Network { px } => stock_icon(SIID_MYNETWORK, *px),
    }
}

fn is_cloud_only(attrs: u32) -> bool {
    use fx_core::entry::{ATTR_OFFLINE, ATTR_RECALL_ON_DATA_ACCESS, ATTR_RECALL_ON_OPEN};
    attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_RECALL_ON_OPEN | ATTR_OFFLINE) != 0
}

fn item_factory(items: &mut Items, path: &Path) -> Option<IShellItemImageFactory> {
    items.get(path).ok()?.cast().ok()
}

fn factory_image(factory: &IShellItemImageFactory, px: u32) -> Option<Image> {
    let side = i32::try_from(px.clamp(1, 2560)).ok()?;
    let start = Instant::now();
    let bitmap = loop {
        // SAFETY: plain COM call; the returned bitmap is ours to delete.
        match unsafe { factory.GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY) } {
            Ok(bitmap) => break unsafe { Owned::new(bitmap) },
            // Another thread is just extracting the same icon.
            Err(e) if e.code() == E_PENDING && start.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    };
    let mut image = pixels(*bitmap)?;
    if !has_alpha(&image) {
        set_opaque(&mut image);
    }
    clamp_premultiplied(&mut image);
    Some(image)
}

/// Lets the shell parse a path that does not exist, with the attributes given here instead of reading the disk.
#[implement(IFileSystemBindData)]
struct FakeFile {
    attributes: u32,
}

impl IFileSystemBindData_Impl for FakeFile_Impl {
    fn SetFindData(&self, _: *const WIN32_FIND_DATAW) -> windows::core::Result<()> {
        Ok(())
    }
    fn GetFindData(&self, out: *mut WIN32_FIND_DATAW) -> windows::core::Result<()> {
        if out.is_null() {
            return Err(windows::Win32::Foundation::E_POINTER.into());
        }
        // SAFETY: checked non-null; the caller provides room for the structure.
        unsafe {
            out.write(WIN32_FIND_DATAW {
                dwFileAttributes: self.attributes,
                ..Default::default()
            })
        };
        Ok(())
    }
}

fn generic_icon(path: &str, attributes: u32, px: u32) -> Option<Image> {
    let data: IFileSystemBindData = FakeFile { attributes }.into();
    // SAFETY: plain COM calls; the context keeps its own reference to `data`.
    let factory: IShellItemImageFactory = unsafe {
        let context = CreateBindCtx(0).ok()?;
        let mut options = windows::Win32::System::Com::BIND_OPTS {
            cbStruct: size_of::<windows::Win32::System::Com::BIND_OPTS>() as u32,
            ..Default::default()
        };
        options.grfMode = (STGM_CREATE | STGM_READWRITE).0;
        context.SetBindOptions(&options).ok()?;
        context
            .RegisterObjectParam(STR_FILE_SYS_BIND_DATA, &data)
            .ok()?;
        SHCreateItemFromParsingName(&HSTRING::from(path), &context).ok()?
    };
    factory_image(&factory, px)
}

fn type_icon(ext: &str, px: u32) -> Option<Image> {
    // Types that carry their own icon have no useful generic one, and characters illegal in names cannot be parsed.
    let valid = !ext.contains(|c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c));
    let named = |ext: &str| {
        generic_icon(
            &format!(r"C:\fx-generic\file.{ext}"),
            FILE_ATTRIBUTE_NORMAL.0,
            px,
        )
    };
    let unknown = || generic_icon(r"C:\fx-generic\file", FILE_ATTRIBUTE_NORMAL.0, px);
    if valid && !ext.is_empty() {
        named(ext).or_else(unknown)
    } else {
        unknown()
    }
}

fn folder_icon(px: u32) -> Option<Image> {
    generic_icon(r"C:\fx-generic", FILE_ATTRIBUTE_DIRECTORY.0, px)
}

struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: owned icon handle.
        unsafe { self.0.free() }
    }
}

fn stock_icon(id: SHSTOCKICONID, px: u32) -> Option<Image> {
    let mut info = SHSTOCKICONINFO {
        cbSize: size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    let mut icon = HICON::default();
    // SAFETY: the structure size is set; the path buffer is NUL-terminated by the call; the icon is owned by `Icon`.
    unsafe {
        SHGetStockIconInfo(id, SHGSI_ICONLOCATION, &mut info).ok()?;
        let file = PCWSTR(info.szPath.as_ptr());
        let hr = SHDefExtractIconW(
            file,
            info.iIcon,
            0,
            Some(&mut icon),
            None,
            px.clamp(1, 1024),
        );
        if hr.0 != 0 || icon.is_invalid() {
            return None;
        }
    }
    icon_pixels(&Icon(icon))
}

fn icon_pixels(icon: &Icon) -> Option<Image> {
    let mut info = ICONINFO::default();
    // SAFETY: valid icon; both bitmaps returned are ours to delete.
    let (mask, color) = unsafe {
        GetIconInfo(icon.0, &mut info).ok()?;
        (Owned::new(info.hbmMask), Owned::new(info.hbmColor))
    };
    if color.is_invalid() {
        // Monochrome: AND mask on top of XOR mask in one bitmap of double height.
        let both = pixels(*mask)?;
        let half = both.rgba.len() / 2;
        let mut image = Image {
            width: both.width,
            height: both.height / 2,
            rgba: both.rgba[half..].to_vec(),
        };
        apply_mask(&mut image, &both.rgba[..half]);
        return Some(image);
    }
    let mut image = pixels(*color)?;
    if has_alpha(&image) {
        premultiply(&mut image);
    } else {
        apply_mask(&mut image, &pixels(*mask)?.rgba);
    }
    Some(image)
}

/// Bitmap as top-down RGBA, alpha as stored.
fn pixels(bitmap: HBITMAP) -> Option<Image> {
    let mut size = BITMAP::default();
    // SAFETY: the structure size is passed; invalid handles make the call return 0.
    let got = unsafe {
        GetObjectW(
            bitmap.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut size).cast()),
        )
    };
    let (width, height) = (size.bmWidth, size.bmHeight.checked_abs()?);
    if got == 0 || !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative = top-down, whatever the source's orientation.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut rgba = vec![0u8; width as usize * height as usize * 4];
    // SAFETY: the buffer holds width * height 32-bit pixels, which is what the header describes.
    let lines = unsafe {
        let dc = CreateCompatibleDC(None);
        let bits = Some(rgba.as_mut_ptr().cast());
        let lines = GetDIBits(
            dc,
            bitmap,
            0,
            height as u32,
            bits,
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(dc);
        lines
    };
    if lines != height {
        return None;
    }
    for p in rgba.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Some(Image {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

fn has_alpha(image: &Image) -> bool {
    image.rgba.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
}

fn set_opaque(image: &mut Image) {
    for p in image.rgba.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
}

fn premultiply(image: &mut Image) {
    for p in image.rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
}

/// Some handlers return slightly invalid premultiplied colours, which would glow when blended.
fn clamp_premultiplied(image: &mut Image) {
    for p in image.rgba.as_chunks_mut::<4>().0 {
        let a = p[3];
        for c in &mut p[..3] {
            *c = (*c).min(a);
        }
    }
}

/// `mask`: RGBA of the AND mask; white = transparent.
fn apply_mask(image: &mut Image, mask: &[u8]) {
    for (p, m) in image
        .rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(mask.as_chunks::<4>().0)
    {
        if m[0] == 0 { p[3] = 255 } else { p.fill(0) }
    }
}

/// True when files of this extension carry their own icon (exe, lnk, ico, cur, url, scr, msc, appref-ms...).
pub fn has_own_icon(ext: &str) -> bool {
    const OWN: [&str; 14] = [
        "exe",
        "lnk",
        "ico",
        "cur",
        "ani",
        "url",
        "scr",
        "msc",
        "appref-ms",
        "cpl",
        "pif",
        "website",
        "library-ms",
        "searchconnector-ms",
    ];
    OWN.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn check(image: &Image, px: u32) {
        assert!(image.width <= px && image.height <= px && image.width > 0 && image.height > 0);
        assert_eq!(image.rgba.len(), (image.width * image.height * 4) as usize);
        assert!(has_alpha(image));
        assert!(
            image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3].iter().all(|c| *c <= p[3])),
            "not premultiplied"
        );
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn generic_icons() {
        for px in [16, 24, 48, 96, 256] {
            let folder = load(&ImageKey::Folder { px }).unwrap();
            let txt = load(&ImageKey::Ext {
                ext: "txt".into(),
                px,
            })
            .unwrap();
            let unknown = load(&ImageKey::Ext {
                ext: String::new(),
                px,
            })
            .unwrap();
            for i in [&folder, &txt, &unknown] {
                check(i, px);
            }
            assert_ne!(folder.rgba, unknown.rgba);
        }
        assert!(
            load(&ImageKey::Ext {
                ext: "a:b?".into(),
                px: 32
            })
            .is_some()
        );
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn places_and_items() {
        for key in [
            ImageKey::ThisPc { px: 32 },
            ImageKey::RecycleBin {
                px: 32,
                full: false,
            },
            ImageKey::RecycleBin { px: 32, full: true },
            ImageKey::Network { px: 32 },
            ImageKey::Item {
                path: r"C:\".into(),
                px: 32,
            },
            ImageKey::Item {
                path: r"C:\Windows\explorer.exe".into(),
                px: 32,
            },
        ] {
            check(&load(&key).unwrap_or_else(|| panic!("{key:?}")), 32);
        }
        assert!(
            load(&ImageKey::Item {
                path: r"C:\no such file.exe".into(),
                px: 32
            })
            .is_none()
        );
    }

    /// Also when several threads ask at once for an icon that nobody has extracted before.
    #[test]
    #[ignore = "uses the Windows shell"]
    fn customised_folders_always_show_their_icon() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("custom");
        std::fs::create_dir(&folder).unwrap();
        let ini = "[.ShellClassInfo]\r\nIconResource=C:\\Windows\\System32\\imageres.dll,20\r\n";
        std::fs::write(folder.join("desktop.ini"), ini).unwrap();
        crate::launch::set_attributes(&folder, 1, 0).unwrap();
        let generic = load(&ImageKey::Folder { px: 40 }).unwrap().rgba;
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    let icon = load(&ImageKey::Item {
                        path: folder.clone(),
                        px: 40,
                    })
                    .unwrap();
                    assert!(icon.rgba != generic);
                });
            }
        });
        crate::launch::set_attributes(&folder, 0, 1).unwrap();
    }

    #[test]
    fn mask_is_used_without_alpha() {
        let mut image = Image {
            width: 2,
            height: 1,
            rgba: vec![10, 20, 30, 0, 40, 50, 60, 0],
        };
        assert!(!has_alpha(&image));
        apply_mask(&mut image, &[0, 0, 0, 0, 255, 255, 255, 0]);
        assert_eq!(image.rgba, [10, 20, 30, 255, 0, 0, 0, 0]);
    }

    #[test]
    #[ignore = "uses the Windows shell"]
    fn loader_dedupes_and_delivers() {
        let woken = Arc::new(AtomicUsize::new(0));
        let loader = ImageLoader::new({
            let woken = woken.clone();
            Arc::new(move || {
                woken.fetch_add(1, Ordering::Relaxed);
            })
        });
        let exts = ["txt", "zip", "png", "mp3", "html", "rs"];
        for _ in 0..3 {
            for e in exts {
                loader.request(ImageKey::Ext {
                    ext: e.into(),
                    px: 32,
                });
            }
        }
        for i in 0..200 {
            loader.request(ImageKey::Thumb {
                path: format!(r"C:\none\{i}").into(),
                px: 32,
                stamp: 0,
                cached_only: true,
            });
        }
        loader.clear_pending();
        let start = Instant::now();
        let mut icons = Vec::new();
        while icons.len() < exts.len() && start.elapsed() < Duration::from_secs(10) {
            icons.extend(
                loader
                    .poll()
                    .into_iter()
                    .filter(|(k, _)| matches!(k, ImageKey::Ext { .. })),
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        icons.extend(
            loader
                .poll()
                .into_iter()
                .filter(|(k, _)| matches!(k, ImageKey::Ext { .. })),
        );
        assert_eq!(icons.len(), exts.len());
        assert!(icons.iter().all(|(_, i)| i.is_some()));
        assert!(woken.load(Ordering::Relaxed) >= exts.len());
        // Delivered keys may be requested again.
        loader.request(ImageKey::Ext {
            ext: "txt".into(),
            px: 32,
        });
        while loader.poll().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        let pools = [
            Arc::downgrade(&loader.icons),
            Arc::downgrade(&loader.thumbs),
        ];
        drop(loader);
        while pools.iter().any(|p| p.strong_count() > 0) {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "workers did not stop"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn one_more_try() {
        let key = |px| ImageKey::Folder { px };
        let mut state = State {
            queue: vec![key(1)],
            ..State::default()
        };
        assert!(state.finish(key(2), Outcome::Later));
        assert!(state.queue == [key(2), key(1)] && state.done.is_empty());
        state.queue.clear();
        assert!(!state.finish(key(2), Outcome::Later), "a third time");
        assert!(state.queue.is_empty() && state.done.len() == 1);
        // Asked for anew, it has both chances again.
        assert!(state.finish(key(2), Outcome::Later));
        assert!(!state.finish(key(2), Outcome::Done(None)));
        state.closed = true;
        assert!(!state.finish(key(3), Outcome::Later));
        assert!(state.again.is_empty());
    }

    #[test]
    fn loader_delivers_thumbnails() {
        let dir = tempfile::tempdir().unwrap();
        let picture =
            |i: u32| image::RgbImage::from_pixel(300, 150, image::Rgb([i as u8 * 10, 0, 0]));
        let key = |i: u32, cached_only| ImageKey::Thumb {
            path: dir.path().join(format!("{i}.png")),
            px: 64,
            stamp: 0,
            cached_only,
        };
        for i in 0..20 {
            picture(i)
                .save(dir.path().join(format!("{i}.png")))
                .unwrap();
        }
        let loader = ImageLoader::new(Arc::new(|| {}));
        for i in (0..20).chain(0..21) {
            loader.request(key(i, false));
        }
        loader.request(key(1, true));
        let start = Instant::now();
        let mut done = Vec::new();
        while done.len() < 22 {
            done.extend(loader.poll());
            assert!(start.elapsed() < Duration::from_secs(20), "{}", done.len());
            std::thread::sleep(Duration::from_millis(2));
        }
        for (k, image) in done {
            match image {
                Some(image) => {
                    let ImageKey::Thumb { path, .. } = &k else {
                        panic!("{k:?}")
                    };
                    let i: u8 = path.file_stem().unwrap().to_str().unwrap().parse().unwrap();
                    assert_eq!((image.width, image.height, image.rgba[0]), (64, 32, i * 10));
                }
                None => assert!(k == key(20, false) || k == key(1, true), "{k:?}"),
            }
        }
        // What was cleared may be asked for again, and closing does not wait for the queue.
        for i in 0..20 {
            loader.request(key(i, false));
        }
        loader.clear_pending();
        loader.request(key(3, false));
        while !loader.poll().iter().any(|(k, _)| *k == key(3, false)) {
            assert!(start.elapsed() < Duration::from_secs(40));
            std::thread::sleep(Duration::from_millis(2));
        }
        let pool = Arc::downgrade(&loader.thumbs);
        drop(loader);
        while pool.strong_count() > 0 {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "workers did not stop"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
