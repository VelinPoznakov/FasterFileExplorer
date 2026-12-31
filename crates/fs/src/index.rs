//! Remembers what is in the folders of the drives in this computer, so that searching a whole drive and adding up sizes
//! need not read every folder again.
//!
//! Nothing outdated is ever used. NTFS keeps a list of all changes, and says in which folder each one was. A listing is
//! taken from the index only if its folder is not on that list since it was read; all others are read from the drive as
//! ever. If the list does not reach back far enough, or anything else is not as expected, the whole index is dropped.
//! Folders are known by their numbers, so moving or renaming one does not touch what is known about those in it.
//!
//! The date of a folder is not on the list: it changes with every item in it. So it is never taken from the index.
//!
//! Known limits: other systems that write to the drive (dual boot) may leave no trace in the list, therefore everything is
//! read anew after some days, and external drives have no index. The size that a folder shows for a file with several names (hard links) can lag behind, as it
//! does without an index. The same goes for a file that a program has kept open since before the list begins: NTFS itself
//! brings the size in the folder up to date late, and the list has it only when the file is closed.
mod build;
mod file;
pub(crate) mod journal;
mod keeper;

pub(crate) use build::{Loud, Quiet, Reading, is_paused, now};
pub use build::{Pause, pause};
use file::Content;
pub(crate) use file::{Items, Listing};
pub use keeper::{forget, start, stop};
pub(crate) use keeper::{free, is_saving_power};

use crate::list::{self, Chunk, DirBuffer, Ids, RawEntry};
use crate::win::{self, Handle};
use file::{Index, Marks, Origin};
use journal::{Change, Journal};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::Storage::FileSystem::{
    BusType1394, BusTypeSd, BusTypeUsb, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FileIdInfo,
    GetDriveTypeW, GetFileInformationByHandleEx, GetVolumeInformationByHandleW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_ADAPTER_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageAdapterProperty,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PCWSTR;

/// Missing from the metadata.
const DRIVE_FIXED: u32 = 3;

/// The numbers of NTFS are well spread once they are multiplied.
#[derive(Default)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b.into());
        }
    }
    fn write_u64(&mut self, n: u64) {
        let n = (self.0 ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = n ^ n >> 32;
    }
}

type IdSet = HashSet<u64, BuildHasherDefault<IdHasher>>;
type IdMap = HashMap<u64, u64, BuildHasherDefault<IdHasher>>;

/// Which folder this is, whatever its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub volume: u64,
    pub id: u64,
}

pub(crate) fn identity(item: &Handle) -> io::Result<Identity> {
    identity_of(item.raw())
}

pub(crate) fn identity_of(item: HANDLE) -> io::Result<Identity> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the structure belongs to this class and has the size passed.
    unsafe {
        GetFileInformationByHandleEx(
            item,
            FileIdInfo,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
        )
    }?;
    // NTFS only uses the first half.
    let [id, rest] = [0, 8].map(|at| {
        let half = info.FileId.Identifier[at..at + 8].try_into();
        u64::from_le_bytes(half.unwrap_or_default())
    });
    if rest != 0 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(Identity {
        volume: info.VolumeSerialNumber,
        id,
    })
}

/// `None` if there cannot be an index for this folder: only drives in this computer with NTFS have a list of changes that
/// can be relied on. An external one may have been written to by other systems in the meantime.
pub(crate) fn locate(folder: &Path) -> Option<Identity> {
    let handle = win::open_existing(folder, 0, FILE_FLAG_BACKUP_SEMANTICS).ok()?;
    let mut system = [0u16; 16];
    // SAFETY: the handle is open; the buffer is passed with its length.
    unsafe {
        GetVolumeInformationByHandleW(handle.raw(), None, None, None, None, Some(&mut system))
    }
    .ok()?;
    let len = system.iter().position(|&c| c == 0)?;
    if String::from_utf16_lossy(&system[..len]) != "NTFS" {
        return None;
    }
    let path = win::wide(folder).ok()?;
    let mut volume = vec![0u16; path.len().max(260) + 1];
    // SAFETY: a terminated string and a buffer with its length; then a terminated string again.
    let kind = unsafe {
        GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut volume).ok()?;
        GetDriveTypeW(PCWSTR(volume.as_ptr()))
    };
    if kind != DRIVE_FIXED {
        return None;
    }
    let mut name = [0u16; 64];
    // Fails for letters that stand for a folder (`subst`).
    // SAFETY: as above.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(volume.as_ptr()), &mut name) }.ok()?;
    let name = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0)?]);
    if is_external(&name) {
        return None;
    }
    let Identity { volume, id } = identity(&handle).ok()?;
    // A copy of a drive has the same serial number.
    let mut key = IdHasher(volume);
    key.write(name.as_bytes());
    Some(Identity {
        volume: key.finish(),
        id,
    })
}

/// Whether the drive is connected in a way that is meant for unplugging. Windows calls large ones "fixed" as well.
/// `volume`: its name, \\?\Volume{...}\
fn is_external(volume: &str) -> bool {
    // Without the backslash it is the drive and not its root folder.
    let device = Path::new(volume.trim_end_matches('\\'));
    let Ok(device) = win::open_existing(device, 0, Default::default()) else {
        return false;
    };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageAdapterProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut answer = STORAGE_ADAPTER_DESCRIPTOR::default();
    let mut len = 0;
    // SAFETY: both structures are passed with their sizes.
    let result = unsafe {
        DeviceIoControl(
            device.raw(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of_val(&query) as u32,
            Some((&raw mut answer).cast()),
            size_of_val(&answer) as u32,
            Some(&mut len),
            None,
        )
    };
    let external = [BusTypeUsb, BusType1394, BusTypeSd].map(|b| b.0);
    result.is_ok()
        && len as usize >= size_of_val(&answer)
        && external.contains(&i32::from(answer.BusType))
}

pub(crate) fn is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| {
        let mut token = HANDLE::default();
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        // SAFETY: valid out pointers; the token is owned right after it was opened.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let token = Handle::new(token);
            GetTokenInformation(
                token.raw(),
                TokenElevation,
                Some((&raw mut elevation).cast()),
                size_of_val(&elevation) as u32,
                &mut len,
            )
            .is_ok()
                && elevation.TokenIsElevated != 0
        }
    })
}

// ---------------------------------------------------------------------------------------------------------------------

/// The index files in one folder.
pub(crate) struct Store {
    dir: PathBuf,
    volumes: Mutex<HashMap<u64, Arc<Mutex<State>>>>,
}

/// What has happened on a drive since a certain moment.
#[derive(Clone, Default)]
struct Changes {
    /// Up to here they are known.
    next: i64,
    changed: Arc<IdSet>,
    /// Files being written, with their folders.
    open: IdMap,
}

impl Changes {
    fn new(marks: &Marks) -> Self {
        Self {
            next: marks.next,
            changed: Arc::new(marks.changed.iter().copied().collect()),
            open: marks.open.iter().copied().collect(),
        }
    }

    fn marks(&self, of: &Origin) -> Marks {
        Marks {
            of: of.written,
            next: self.next,
            changed: self.changed.iter().copied().collect(),
            open: self.open.iter().map(|(&i, &f)| (i, f)).collect(),
        }
    }

    fn note(&mut self, change: Change) {
        let changed = Arc::make_mut(&mut self.changed);
        changed.insert(change.folder);
        // Its access rights may have changed, and with them what can be seen in it.
        if change.is_folder {
            changed.insert(change.item);
        }
        if change.closed {
            self.open.remove(&change.item);
        } else {
            self.open.insert(change.item, change.folder);
        }
    }

    /// Catch up. After an error some changes are lost, and there is no telling which.
    fn follow(&mut self, journal: &Journal, id: u64) -> io::Result<()> {
        if !journal.reaches(id, self.next) {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.next = journal.read(self.next, &mut |change| self.note(change))?;
        Ok(())
    }
}

/// What is known about one drive at the moment.
#[derive(Default)]
struct State(Option<(Arc<Index>, Changes)>);

/// The same at a certain moment.
struct Snapshot {
    index: Arc<Index>,
    content: Content,
    changes: Changes,
    /// Folders with files that are being written.
    busy: IdSet,
}

impl Snapshot {
    /// `None`: it has to be read from the drive.
    fn listing<'a>(&'a self, folder: u64, scratch: &'a mut Vec<u8>) -> Option<&'a [u8]> {
        if self.changes.changed.contains(&folder) || self.busy.contains(&folder) {
            return None;
        }
        self.index.listing(folder, &self.content, scratch)
    }
}

/// Of the large files and the small ones.
const LISTINGS: &str = "index";
const MARKS: &str = "changes";

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            volumes: Mutex::default(),
        }
    }

    fn state(&self, volume: u64) -> Arc<Mutex<State>> {
        self.volumes.lock().entry(volume).or_default().clone()
    }

    fn path(&self, origin: &Origin, extension: &str) -> PathBuf {
        let Origin {
            volume, written, ..
        } = origin;
        self.dir
            .join(format!("{volume:016x}-{written:016x}.{extension}"))
    }

    /// The large files for this drive, latest first.
    fn files(&self, volume: u64) -> Vec<PathBuf> {
        let start = format!("{volume:016x}-");
        let mut names: Vec<_> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with(&start) && n.ends_with(LISTINGS))
            .collect();
        names.sort_unstable_by(|a, b| b.cmp(a));
        names.into_iter().map(|n| self.dir.join(n)).collect()
    }

    /// The latest files that go together with the list of changes.
    fn load(&self, volume: u64, journal: &Journal) -> Option<(Arc<Index>, Changes)> {
        self.files(volume).into_iter().find_map(|path| {
            let marks = std::fs::read(path.with_extension(MARKS)).ok()?;
            let marks = Marks::from_bytes(&marks)?;
            let index = Index::open(&path).ok()?;
            let origin = &index.origin;
            // One that is not good for us may be so for somebody with other rights.
            let good = origin.volume == volume
                && origin.written == marks.of
                && origin.elevated == is_elevated()
                && journal.reaches(origin.journal, marks.next);
            good.then(|| (Arc::new(index), Changes::new(&marks)))
        })
    }

    /// Everything that is known about the drive with `folder` right now. Takes a moment the first time.
    fn snapshot(&self, volume: u64, folder: &Path) -> Option<Snapshot> {
        let state = self.state(volume);
        let mut state = state.lock();
        let journal = Journal::open(folder).ok()?;
        // Several windows can be programs of their own, and one of them may have written a new file.
        let latest = self.files(volume).into_iter().next();
        let mut now = state.0.take().filter(|(index, _)| {
            latest.is_some_and(|latest| latest == self.path(&index.origin, LISTINGS))
        });
        if let Some((index, changes)) = &mut now
            && changes.follow(&journal, index.origin.journal).is_err()
        {
            now = None;
        }
        if now.is_none() {
            let (index, mut changes) = self.load(volume, &journal)?;
            changes.follow(&journal, index.origin.journal).ok()?;
            now = Some((index, changes));
        }
        let (index, changes) = state.0.insert(now?);
        Some(Snapshot {
            index: index.clone(),
            content: Content::new(index),
            busy: changes.open.values().copied().collect(),
            changes: changes.clone(),
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------------

/// Where a traversal is: the number of a folder and its drive.
#[derive(Clone, Copy)]
pub(crate) struct At {
    volume: u16,
    folder: u64,
}

/// What is known about the folders of a traversal. It does not wait for that: while the index is being opened, folders are
/// read from their drive, so small folders are not held up by a large index.
#[derive(Default)]
pub(crate) struct Known {
    snapshots: Vec<Arc<OnceLock<Snapshot>>>,
    volumes: Vec<u64>,
}

impl Known {
    /// Also returns where each root is.
    pub fn below(roots: &[PathBuf]) -> (Self, Vec<Option<At>>) {
        match keeper::store() {
            Some(store) => Self::below_with(Some(&store), roots, false),
            None => (Self::default(), vec![None; roots.len()]),
        }
    }

    /// The same, but where everything is will be known even if there is no index.
    pub fn numbered(roots: &[PathBuf]) -> (Self, Vec<Option<At>>) {
        Self::below_with(keeper::store().as_ref(), roots, false)
    }

    fn below_with(
        store: Option<&Arc<Store>>,
        roots: &[PathBuf],
        wait: bool,
    ) -> (Self, Vec<Option<At>>) {
        let mut volumes = Vec::new();
        let mut known = Vec::new();
        let places = roots.iter().map(|root| {
            let place = locate(root)?;
            let volume = volumes.iter().position(|v| *v == place.volume);
            let volume = volume.unwrap_or_else(|| {
                let slot = Arc::new(OnceLock::new());
                known.push(slot.clone());
                volumes.push(place.volume);
                let Some(store) = store.cloned() else {
                    return volumes.len() - 1;
                };
                let root = root.clone();
                let open = move || {
                    if let Some(snapshot) = store.snapshot(place.volume, &root) {
                        let _ = slot.set(snapshot);
                    }
                };
                if wait {
                    open();
                } else {
                    // Without a thread there is no index, which is only slower.
                    let thread = std::thread::Builder::new().name("fx-index-open".into());
                    let _ = thread.spawn(open);
                }
                volumes.len() - 1
            });
            Some(At {
                volume: u16::try_from(volume).ok()?,
                folder: place.id,
            })
        });
        let places = places.collect();
        let known = Self {
            snapshots: known,
            volumes,
        };
        (known, places)
    }

    /// The drive and the number of what is there.
    pub fn identity(&self, at: At) -> Option<Identity> {
        Some(Identity {
            volume: *self.volumes.get(usize::from(at.volume))?,
            id: at.folder,
        })
    }

    /// Where an item in the folder `of` is.
    pub fn child(&self, of: Option<At>, item: &RawEntry) -> Option<At> {
        of.filter(|_| item.id != 0).map(|at| At {
            folder: item.id,
            ..at
        })
    }

    /// Like `list::enumerate`, from memory if possible.
    pub fn enumerate(
        &self,
        path: &Path,
        at: Option<At>,
        buffers: &mut Buffers,
        stop: &dyn Fn() -> bool,
        on_chunk: &mut dyn FnMut(Chunk<'_>),
    ) -> io::Result<()> {
        let known = at.and_then(|at| {
            let volume = self.snapshots.get(usize::from(at.volume))?;
            volume.get()?.listing(at.folder, &mut buffers.scratch)
        });
        if let Some(listing) = known
            && buffers.listing.decode(listing)
        {
            if !stop() {
                on_chunk(Chunk::Known(buffers.listing.items()));
            }
            return Ok(());
        }
        self.enumerate_drive(path, at, buffers, stop, on_chunk)
    }

    /// The same without the index.
    pub fn enumerate_drive(
        &self,
        path: &Path,
        at: Option<At>,
        buffers: &mut Buffers,
        stop: &dyn Fn() -> bool,
        on_chunk: &mut dyn FnMut(Chunk<'_>),
    ) -> io::Result<()> {
        let ids = if at.is_some() {
            Ids::With
        } else {
            Ids::Without
        };
        list::enumerate_with(path, ids, &mut buffers.dir, stop, on_chunk)
    }
}

/// Of one thread.
pub(crate) struct Buffers {
    dir: DirBuffer,
    listing: Listing,
    scratch: Vec<u8>,
}

impl Buffers {
    pub fn new() -> Self {
        Self {
            dir: DirBuffer::new(),
            listing: Listing::default(),
            scratch: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests;
