//! The fast way for one large file on a fast local drive: the source is read through the file cache by several threads,
//! and written past the cache in large pieces, one after the other. Compared with the system's own copy
//! function this saves half of the copying in memory, and the drive starts to work at once instead of some time later.
//!
//! It only takes on plain files between plain NTFS folders, and gives back everything else, also when something
//! unexpected happens on the way: then nothing is left behind, and the usual way is taken from the start.
use super::crew::Crew;
use super::disk::{self, Trouble, handle};
use fx_core::entry::{ATTR_ARCHIVE, ATTR_HIDDEN, ATTR_READONLY, ATTR_SYSTEM};
use parking_lot::{Condvar, Mutex};
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Wdk::Storage::FileSystem::{
    FILE_EA_INFORMATION, FileEaInformation, NtQueryInformationFile,
};
use windows::Wdk::System::SystemInformation::{
    NtQuerySystemInformation, SystemPerformanceInformation,
};
use windows::Win32::Foundation::{
    ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
    HLOCAL, LocalFree, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{ACL, ATTRIBUTE_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_BASIC_INFO,
    FILE_FLAG_NO_BUFFERING, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED,
    FILE_INFO_BY_HANDLE_CLASS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STANDARD_INFO, FILE_STREAM_INFO, FileBasicInfo, FileStandardInfo, FileStreamInfo,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, ReOpenFile, ReadFile,
    SetFileInformationByHandle, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, IO_STATUS_BLOCK, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY,
    THREAD_PRIORITY_ABOVE_NORMAL, WaitForSingleObject,
};
use windows::core::{Error, Result as WinResult};

/// From this size on it is worth the preparations.
pub const WORTH: u64 = 64 << 20;
/// Read and written at a time. Smaller pieces do not keep the drive busy, larger ones gained nothing.
const PIECE: usize = 4 << 20;
/// One of them writes while the others fetch what comes next. Together with `PIECE` this is all the memory needed.
const THREADS: usize = 4;
/// Through the cache smaller steps are as fast, and cancelling need not wait for a whole piece.
const CACHED_STEP: usize = 1 << 20;
/// Unbuffered writing goes in multiples of this. No drive has larger sectors.
const SECTOR: usize = 4096;
/// Marks of downloaded files are tiny. Anything larger is something else.
const MAX_MARK: u64 = 64 << 10;

/// When to give up writing past the cache. Drives are fast only until their quick memory is used up, and older ones never
/// are; then going through the cache takes less time, as long as there is room in it.
#[derive(Clone, Copy)]
struct Patience {
    /// Bytes per second.
    too_slow: f64,
    /// How far writing may fall behind that speed. Being ahead of it makes up for stutters, which every drive has now and
    /// then, and more of them when it still has other things to write.
    behind: Duration,
    /// Leaves the file to the system where that is faster: if it has to be read from the drive first, and if the drive
    /// turns out to be slow soon after the beginning.
    or_system: bool,
    /// With more than this in the file cache that is not on the drives yet, it is left to the system as well.
    unwritten: u64,
    /// Reports less than was transferred, once: whether when writing, and at which place in the file.
    #[cfg(test)]
    cut: Option<(bool, u64)>,
}
const PATIENCE: Patience = Patience {
    // The system's copy function manages 2.2 to 3.4 GB/s as long as it only fills the cache.
    too_slow: 2.5e9,
    behind: Duration::from_millis(40),
    or_system: true,
    // After the system has copied a very large file, 530 MB are left for one or two seconds (2 GB: ours 1400 ms, the system's
    // 1160). Right after 256 MB from another program it is similar (1560 against 1010), but the 200 that are left of them after
    // four seconds do no harm (920 against 1300).
    unwritten: 240 << 20,
    #[cfg(test)]
    cut: None,
};
/// What a drive can be ahead at most, so that one whose quick memory is used up in the middle of a file is noticed.
const AHEAD: Duration = Duration::from_millis(250);
/// A drive found to be slow is not tried again before that.
const REST: Duration = Duration::from_secs(60);
static SLOW: Mutex<Option<(u32, Instant)>> = Mutex::new(None);

const PLAIN: u32 = ATTR_READONLY
    | ATTR_HIDDEN
    | ATTR_SYSTEM
    | ATTR_ARCHIVE
    | FILE_ATTRIBUTE_NORMAL.0
    | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0;

/// Why a copy ended early.
#[derive(Debug)]
enum Stop {
    /// Not for us; the usual way will do it, or find the right words for what is wrong.
    Unsuited,
    Trouble(Trouble),
}

impl From<Error> for Stop {
    fn from(e: Error) -> Self {
        if e.code() == ERROR_DISK_FULL.to_hresult()
            || e.code() == ERROR_HANDLE_DISK_FULL.to_hresult()
        {
            Self::Trouble(Trouble::Full)
        } else {
            Self::Unsuited
        }
    }
}
impl From<std::io::Error> for Stop {
    fn from(e: std::io::Error) -> Self {
        Error::from(e).into()
    }
}

/// How the contents are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// Past the cache.
    Direct,
    /// Like the system's copy function.
    Cached,
}

/// Copies the file `from` with everything belonging to it to the new file `to`, both literal paths.
/// `over`: it is there already, as an empty file of ours.
/// `Ok(false)`: not suitable for this, there is no `to` (unless `over`), and `crew` knows of no progress.
pub fn copy(from: &Path, to: &Path, over: bool, crew: &Crew) -> Result<bool, Trouble> {
    let fast = |path: &Path| path.parent().is_some_and(disk::is_fast);
    if !fast(from) || !fast(to) {
        return Ok(false);
    }
    copy_by(from, to, over, crew, PATIENCE)
}

fn copy_by(
    from: &Path,
    to: &Path,
    over: bool,
    crew: &Crew,
    patience: Patience,
) -> Result<bool, Trouble> {
    // Writing past the cache and writing out the cache would only hold each other up.
    if patience.or_system && unwritten() > patience.unwritten {
        return Ok(false);
    }
    let counted = AtomicU64::new(0);
    let result = Source::open(from).and_then(|source| {
        if patience.or_system && !source.is_cached(crew)? {
            return Err(Stop::Unsuited);
        }
        let target = Target::create(to, over, source.size)?;
        Line::new(&source, &target, crew, &counted, patience).run()?;
        target.finish(&source)
    });
    match result {
        Ok(()) => Ok(true),
        Err(stop) => {
            crew.take_back(counted.into_inner());
            match stop {
                Stop::Unsuited => Ok(false),
                Stop::Trouble(trouble) => Err(trouble),
            }
        }
    }
}

/// Bytes in the file cache that still have to be written to some drive. 0 if this Windows does not say.
fn unwritten() -> u64 {
    // SYSTEM_PERFORMANCE_INFORMATION has 312 bytes in the documentation. The number of these pages follows after them.
    const PAGES: usize = 312 / 8;
    let (mut info, mut len) = ([0u64; 128], 0);
    // SAFETY: the buffer is aligned and passed with its size.
    let status = unsafe {
        NtQuerySystemInformation(
            SystemPerformanceInformation,
            info.as_mut_ptr().cast(),
            size_of_val(&info) as u32,
            &mut len,
        )
    };
    if status.is_ok() && len as usize >= (PAGES + 1) * 8 {
        info[PAGES].saturating_mul(4096)
    } else {
        0
    }
}

/// Has been found to be slow just now.
fn is_resting(volume: u32) -> bool {
    SLOW.lock()
        .is_some_and(|(slow, since)| slow == volume && since.elapsed() < REST)
}

fn query<T: Default>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> WinResult<T> {
    let mut info = T::default();
    // SAFETY: callers pair each class with its structure; the size is passed along.
    unsafe {
        let size = size_of::<T>() as u32;
        GetFileInformationByHandleEx(handle(file), class, (&raw mut info).cast(), size)
    }?;
    Ok(info)
}

/// Serial number of the volume if it is NTFS.
fn ntfs_volume(file: &File) -> Result<u32, Stop> {
    let (mut serial, mut name) = (0, [0u16; 16]);
    // SAFETY: pointers to live locals; the buffer is passed with its length.
    unsafe {
        GetVolumeInformationByHandleW(
            handle(file),
            None,
            Some(&mut serial),
            None,
            None,
            Some(&mut name),
        )
    }?;
    let ntfs: Vec<u16> = "NTFS\0".encode_utf16().collect();
    if name.starts_with(&ntfs) {
        Ok(serial)
    } else {
        Err(Stop::Unsuited)
    }
}

struct Source {
    file: File,
    size: u64,
    basic: FILE_BASIC_INFO,
    /// The mark of a downloaded file.
    mark: Option<Vec<u8>>,
}

const MARK: &str = ":Zone.Identifier";

fn mark_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(MARK);
    name.into()
}

impl Source {
    /// Only if it has nothing about it that this way of copying does not know.
    fn open(path: &Path) -> Result<Self, Stop> {
        // Like the system's copy function: nobody can begin to write to it before we are done, or the copy would be a
        // mixture that never existed. Whoever is writing already makes this fail, and the system decides.
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OVERLAPPED.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        ntfs_volume(&file)?;
        let basic: FILE_BASIC_INFO = query(&file, FileBasicInfo)?;
        let standard: FILE_STANDARD_INFO = query(&file, FileStandardInfo)?;
        if basic.FileAttributes & !PLAIN != 0
            || standard.EndOfFile <= 0
            || has_extended_attributes(&file)?
            || has_resource_attributes(&file)?
        {
            return Err(Stop::Unsuited);
        }
        let mark = if has_mark(&file)? {
            let mark = std::fs::read(mark_of(path))?;
            Some(mark)
        } else {
            None
        };
        Ok(Self {
            file,
            size: standard.EndOfFile as u64,
            basic,
            mark,
        })
    }
}

impl Source {
    /// Whether most of it is in the file cache, judged by samples. Reading everything and writing at the same time keeps
    /// the drive so busy that the system's way is done sooner (2 GB: 870 against 1220 ms). With half of it in the cache
    /// ours is ahead (710 against 870 ms), and of very large files a part is often missing.
    fn is_cached(&self, crew: &Crew) -> Result<bool, Stop> {
        const SAMPLES: u64 = 16;
        const MAY_LACK: usize = 6;
        /// From the cache it takes 4 to 10 µs, from the drive at least 65. On a busy processor cached pieces can take
        /// longer as well; then the file is left to the system, which is no loss.
        const AT_ONCE: Duration = Duration::from_micros(30);
        let mut buffer = Buffer::new().ok_or(Stop::Unsuited)?;
        let sample = &mut buffer.bytes()[..SECTOR];
        let event = Event::new()?;
        let mut lacking = 0;
        for i in 0..SAMPLES {
            let start = Instant::now();
            event.access(&self.file, self.size / SAMPLES * i, crew, |state| {
                // SAFETY: `sample` is borrowed until `access` returns, and by then the system is done with it.
                unsafe { ReadFile(handle(&self.file), Some(&mut *sample), None, Some(state)) }
            })?;
            lacking += usize::from(start.elapsed() > AT_ONCE);
            if lacking > MAY_LACK {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn has_extended_attributes(file: &File) -> Result<bool, Stop> {
    let (mut info, mut status) = (FILE_EA_INFORMATION::default(), IO_STATUS_BLOCK::default());
    // SAFETY: structure and size match the class. This query never waits, so nothing outlives the call.
    unsafe {
        let size = size_of_val(&info) as u32;
        NtQueryInformationFile(
            handle(file),
            &mut status,
            (&raw mut info).cast(),
            size,
            FileEaInformation,
        )
    }
    .ok()?;
    Ok(info.EaSize != 0)
}

/// Classification of files on company networks, which the system's copy function carries over.
fn has_resource_attributes(file: &File) -> Result<bool, Stop> {
    let mut list: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `list` points into the descriptor, which is freed only after the last look at it.
    unsafe {
        GetSecurityInfo(
            handle(file),
            SE_FILE_OBJECT,
            ATTRIBUTE_SECURITY_INFORMATION,
            None,
            None,
            None,
            Some(&mut list),
            Some(&mut descriptor),
        )
        .ok()?;
        let any = list.as_ref().is_some_and(|l| l.AceCount > 0);
        LocalFree(Some(HLOCAL(descriptor.0)));
        Ok(any)
    }
}

/// Fails if there are other named streams than the mark of a downloaded file.
fn has_mark(file: &File) -> Result<bool, Stop> {
    // Room for a few names; with more of them the file is not for us anyway.
    let mut buf = [0u64; 128];
    // SAFETY: the buffer is passed with its size and is aligned for the structure.
    unsafe {
        let size = size_of_val(&buf) as u32;
        GetFileInformationByHandleEx(handle(file), FileStreamInfo, buf.as_mut_ptr().cast(), size)
    }?;
    let mut mark = false;
    let mut offset = 0;
    loop {
        // SAFETY: the system has filled the buffer with a chain of these structures, each followed by its name.
        let (info, name) = unsafe {
            let info = buf.as_ptr().byte_add(offset).cast::<FILE_STREAM_INFO>();
            let name = (&raw const (*info).StreamName).cast::<u16>();
            let len = (*info).StreamNameLength as usize / 2;
            (&*info, std::slice::from_raw_parts(name, len))
        };
        match OsString::from_wide(name).to_str() {
            Some("::$DATA") => {}
            Some(":Zone.Identifier:$DATA") if info.StreamSize as u64 <= MAX_MARK => mark = true,
            _ => return Err(Stop::Unsuited),
        }
        if info.NextEntryOffset == 0 {
            return Ok(mark);
        }
        offset += info.NextEntryOffset as usize;
    }
}

/// The new file. Removed again unless it gets finished.
struct Target<'a> {
    path: &'a Path,
    direct: File,
    volume: u32,
    /// Those every new file has ("to be backed up"), and those it has from its folder.
    attrs: u32,
    finished: bool,
}

impl<'a> Target<'a> {
    fn create(path: &'a Path, over: bool, size: u64) -> Result<Self, Stop> {
        let direct = OpenOptions::new()
            .write(true)
            .create_new(!over)
            .access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0)
            // Nobody may move or delete it meanwhile. Writing is for our own second handle.
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(FILE_FLAG_OVERLAPPED.0 | FILE_FLAG_NO_BUFFERING.0)
            .open(path)?;
        let mut this = Self {
            path,
            direct,
            volume: 0,
            attrs: ATTR_ARCHIVE,
            finished: false,
        };
        this.volume = ntfs_volume(&this.direct)?;
        if is_resting(this.volume) {
            return Err(Stop::Unsuited);
        }
        // Compression and encryption are taken over from the folder.
        let basic: FILE_BASIC_INFO = query(&this.direct, FileBasicInfo)?;
        if basic.FileAttributes & !PLAIN != 0 {
            return Err(Stop::Unsuited);
        }
        this.attrs |= basic.FileAttributes & FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0;
        // Reserves the space in one piece, and says at once if there is not enough.
        this.direct.set_len(size.next_multiple_of(SECTOR as u64))?;
        Ok(this)
    }

    /// For writing through the cache.
    fn cached(&self) -> WinResult<File> {
        // Has to admit what the first handle may do.
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        // SAFETY: the handle is open; the new one is ours alone.
        unsafe {
            let file = ReOpenFile(
                handle(&self.direct),
                GENERIC_WRITE.0,
                share,
                FILE_FLAG_OVERLAPPED,
            )?;
            Ok(File::from(OwnedHandle::from_raw_handle(file.0)))
        }
    }

    /// Everything but the contents. The other handles for writing are closed by now, which matters for the time.
    fn finish(mut self, source: &Source) -> Result<(), Stop> {
        let now: FILE_STANDARD_INFO = query(&source.file, FileStandardInfo)?;
        if now.EndOfFile as u64 != source.size {
            return Err(Stop::Unsuited);
        }
        self.direct.set_len(source.size)?;
        if let Some(mark) = &source.mark {
            std::fs::write(mark_of(self.path), mark)?;
        }
        // Zero leaves a time as it is: like every copy this one has been created just now.
        let info = FILE_BASIC_INFO {
            LastWriteTime: source.basic.LastWriteTime,
            FileAttributes: self.attrs
                | (source.basic.FileAttributes & (ATTR_READONLY | ATTR_HIDDEN | ATTR_SYSTEM)),
            ..Default::default()
        };
        // SAFETY: structure and size match the class.
        unsafe {
            let size = size_of_val(&info) as u32;
            SetFileInformationByHandle(
                handle(&self.direct),
                FileBasicInfo,
                (&raw const info).cast(),
                size,
            )
        }?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for Target<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = disk::dispose(self.path, &self.direct);
        }
    }
}

/// Memory as unbuffered access needs it.
struct Buffer(NonNull<u8>);

impl Buffer {
    const LAYOUT: Layout = match Layout::from_size_align(PIECE, SECTOR) {
        Ok(layout) => layout,
        Err(_) => panic!(),
    };
    fn new() -> Option<Self> {
        // SAFETY: the size is not zero.
        NonNull::new(unsafe { alloc_zeroed(Self::LAYOUT) }).map(Self)
    }
    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: allocated with this size, initialised, and borrowed for as long as the slice.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_ptr(), PIECE) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with the same layout.
        unsafe { dealloc(self.0.as_ptr(), Self::LAYOUT) }
    }
}

/// Signalled when an access has finished. Each thread has its own.
struct Event(OwnedHandle);

impl Event {
    fn new() -> WinResult<Self> {
        // SAFETY: plain call; the handle is ours.
        unsafe {
            let event = CreateEventW(None, true, false, None)?;
            Ok(Self(OwnedHandle::from_raw_handle(event.0)))
        }
    }

    /// Reads or writes at `offset` and waits for it; returns the number of bytes. Gives up when `crew` has to stop.
    fn access(
        &self,
        file: &File,
        offset: u64,
        crew: &Crew,
        begin: impl FnOnce(*mut OVERLAPPED) -> WinResult<()>,
    ) -> WinResult<usize> {
        let event = HANDLE(self.0.as_raw_handle());
        let mut state = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        state.Anonymous.Anonymous.Offset = offset as u32;
        state.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        if let Err(e) = begin(&mut state) {
            if e.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(e);
            }
            // SAFETY: the event lives as long as `self`; `state` belongs to the access that is under way.
            while unsafe { WaitForSingleObject(event, 20) } == WAIT_TIMEOUT {
                if crew.stop.load(Ordering::Relaxed) != 0 {
                    // SAFETY: as above. The access still has to be waited for, which happens below.
                    let _ = unsafe { CancelIoEx(handle(file), Some(&state)) };
                    break;
                }
            }
        }
        let mut len = 0;
        // SAFETY: waits until the system is done with `state` and the memory used by the caller, whatever the result.
        unsafe { GetOverlappedResult(handle(file), &state, &mut len, true) }?;
        Ok(len as usize)
    }
}

/// How the unbuffered writes get on.
struct Pace {
    /// Seconds by which they are behind the speed that is expected, less than zero if they are ahead.
    behind: f64,
    /// The end of the last one.
    last: Instant,
}

impl Pace {
    fn new() -> Self {
        Self {
            behind: 0.0,
            last: Instant::now(),
        }
    }

    /// After a write of `len` bytes. Whether the drive is too slow.
    fn is_slow(&mut self, len: usize, start: Instant, end: Instant, patience: &Patience) -> bool {
        // The time during which there were any, so that two at once do not count twice.
        let taken = end.saturating_duration_since(start.max(self.last));
        self.last = end;
        self.behind += taken.as_secs_f64() - len as f64 / patience.too_slow;
        self.behind = self.behind.max(-AHEAD.as_secs_f64());
        self.behind >= patience.behind.as_secs_f64()
    }
}

/// Whose turn it is to write, and how.
struct Turn {
    /// The place in the file that is written next.
    offset: u64,
    way: Way,
    /// Writes that have been started and not finished.
    under_way: usize,
    pace: Pace,
    stopped: Option<Stop>,
}

/// Lets this thread go first until dropped. It mostly waits for the drive, and on a busy processor the drive would
/// otherwise wait for it.
struct Urgent(THREAD_PRIORITY);

impl Urgent {
    fn new() -> Self {
        // SAFETY: the pseudo handle of the current thread is always valid.
        unsafe {
            let before = THREAD_PRIORITY(GetThreadPriority(GetCurrentThread()));
            // Without it things only take longer.
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            Self(before)
        }
    }
}

impl Drop for Urgent {
    fn drop(&mut self) {
        // SAFETY: as above.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), self.0) };
    }
}

/// The threads working on one file.
struct Line<'a> {
    source: &'a Source,
    target: &'a Target<'a>,
    crew: &'a Crew<'a>,
    counted: &'a AtomicU64,
    patience: Patience,
    next: AtomicU64,
    turn: Mutex<Turn>,
    changed: Condvar,
    /// Opened when needed, by the one whose turn it is.
    cached: Mutex<Option<File>>,
}

impl<'a> Line<'a> {
    fn new(
        source: &'a Source,
        target: &'a Target<'a>,
        crew: &'a Crew<'a>,
        counted: &'a AtomicU64,
        patience: Patience,
    ) -> Self {
        Self {
            source,
            target,
            crew,
            counted,
            patience,
            next: AtomicU64::new(0),
            turn: Mutex::new(Turn {
                offset: 0,
                way: Way::Direct,
                under_way: 0,
                pace: Pace::new(),
                stopped: None,
            }),
            changed: Condvar::new(),
            cached: Mutex::new(None),
        }
    }

    /// Returns when the contents are complete, and all other handles for writing than the target's own are closed.
    fn run(self) -> Result<(), Stop> {
        std::thread::scope(|scope| {
            for _ in 1..THREADS {
                let builder = std::thread::Builder::new().name("fx-copy-large".into());
                // With fewer threads it only takes longer.
                let _ = builder.spawn_scoped(scope, || self.labour());
            }
            self.labour();
        });
        let turn = self.turn.into_inner();
        match turn.stopped {
            Some(stop) => Err(stop),
            None if turn.offset >= self.source.size => Ok(()),
            None => Err(Stop::Unsuited),
        }
    }

    fn labour(&self) {
        let _urgent = Urgent::new();
        // Whoever leaves early, even by a panic, must not let the others wait for their turn forever.
        struct Leave<'a, 'b>(&'a Line<'b>, Option<Stop>);
        impl Drop for Leave<'_, '_> {
            fn drop(&mut self) {
                if let Some(stop) = self.1.take() {
                    self.0.turn.lock().stopped.get_or_insert(stop);
                    self.0.changed.notify_all();
                }
            }
        }
        let mut leave = Leave(self, Some(Stop::Unsuited));
        leave.1 = self.pieces().err();
    }

    fn pieces(&self) -> Result<(), Stop> {
        let mut buffer = Buffer::new().ok_or(Stop::Unsuited)?;
        let event = Event::new()?;
        loop {
            let offset = self.next.fetch_add(PIECE as u64, Ordering::Relaxed);
            if offset >= self.source.size {
                return Ok(());
            }
            if !self.crew.go_on() {
                return Err(Stop::Trouble(Trouble::Cancelled));
            }
            let len = (self.source.size - offset).min(PIECE as u64) as usize;
            let result = self
                .fetch(&mut buffer.bytes()[..len], offset, &event)
                .and_then(|()| self.store(buffer.bytes(), len, offset, &event));
            match result {
                // Interrupted because of it.
                Err(_) if self.crew.stop.load(Ordering::Relaxed) != 0 => {
                    return Err(Stop::Trouble(Trouble::Cancelled));
                }
                Ok(false) => return Ok(()),
                result => result?,
            };
        }
    }

    fn fetch(&self, piece: &mut [u8], offset: u64, event: &Event) -> Result<(), Stop> {
        let file = &self.source.file;
        let mut done = 0;
        while done < piece.len() {
            let rest = &mut piece[done..];
            // SAFETY: `rest` is borrowed until `access` returns, and by then the system is done with it.
            let read = |state| unsafe { ReadFile(handle(file), Some(rest), None, Some(state)) };
            let at = offset + done as u64;
            let len = event.access(file, at, self.crew, read)?;
            #[cfg(test)]
            let len = self.patience.cut_short(false, at, len);
            match len {
                // Cannot happen before the end, except that the file has become shorter.
                0 => return Err(Stop::Unsuited),
                len => done += len,
            }
        }
        Ok(())
    }

    /// Writes the first `len` bytes when it is their turn. False = somebody has given up.
    fn store(
        &self,
        buffer: &mut [u8],
        len: usize,
        offset: u64,
        event: &Event,
    ) -> Result<bool, Stop> {
        let way = {
            let mut turn = self.turn.lock();
            while turn.stopped.is_none()
                && (turn.offset != offset || turn.way == Way::Cached && turn.under_way > 0)
            {
                self.changed.wait(&mut turn);
            }
            if turn.stopped.is_some() {
                return Ok(false);
            }
            turn.under_way += 1;
            if turn.way == Way::Direct {
                // The next one may line up behind this one in the system already, so that the drive never waits for us.
                // Should it overtake, NTFS fills the gap with zeros first: slower, but as correct.
                turn.offset += PIECE as u64;
            }
            turn.way
        };
        self.changed.notify_all();
        let start = Instant::now();
        match way {
            Way::Direct => {
                // Whole sectors. What is too much is cut off at the end, and must not be old contents of the memory.
                let whole = len.next_multiple_of(SECTOR);
                buffer[len..whole].fill(0);
                self.write(&self.target.direct, &buffer[..whole], offset, event)?;
            }
            Way::Cached => {
                let mut cached = self.cached.lock();
                let file = match &mut *cached {
                    Some(file) => file,
                    none => none.insert(self.target.cached()?),
                };
                for (i, step) in buffer[..len].chunks(CACHED_STEP).enumerate() {
                    if self.crew.stop.load(Ordering::Relaxed) != 0 {
                        return Err(Stop::Trouble(Trouble::Cancelled));
                    }
                    self.write(file, step, offset + (i * CACHED_STEP) as u64, event)?;
                }
            }
        }
        self.crew.add(len as u64);
        self.counted.fetch_add(len as u64, Ordering::Relaxed);
        let mut turn = self.turn.lock();
        turn.under_way -= 1;
        match way {
            Way::Direct => self.judge(&mut turn, len, start),
            Way::Cached => turn.offset += PIECE as u64,
        }
        drop(turn);
        self.changed.notify_all();
        Ok(true)
    }

    fn judge(&self, turn: &mut Turn, len: usize, start: Instant) {
        let now = Instant::now();
        // The others may still have been writing when one of them changed over.
        if !turn.pace.is_slow(len, start, now, &self.patience) || turn.way == Way::Cached {
            return;
        }
        turn.way = Way::Cached;
        if self.patience.or_system && turn.offset < self.source.size / 4 {
            turn.stopped.get_or_insert(Stop::Unsuited);
        }
        *SLOW.lock() = Some((self.target.volume, now));
    }

    fn write(&self, file: &File, bytes: &[u8], offset: u64, event: &Event) -> Result<(), Stop> {
        // SAFETY: `bytes` is borrowed until `access` returns, and by then the system is done with it.
        let write = |state| unsafe { WriteFile(handle(file), Some(bytes), None, Some(state)) };
        let len = event.access(file, offset, self.crew, write)?;
        #[cfg(test)]
        let len = self.patience.cut_short(true, offset, len);
        if len == bytes.len() {
            Ok(())
        } else {
            Err(Stop::Unsuited)
        }
    }
}

#[cfg(test)]
#[path = "large_tests.rs"]
mod tests;
