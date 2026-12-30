use crate::archive::apple_double::{self, QUARANTINE};
use crate::archive::folder::Folder;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::Path;

/// macOS remembers in an extended attribute that a file comes from the internet and checks it before running it. The
/// content of a downloaded archive is just as suspicious as the archive.
pub(super) struct Mark(Vec<u8>);

impl Mark {
    pub fn of(zip: &Path) -> Option<Self> {
        let zip = File::open(zip).ok()?;
        apple_double::get(&zip, QUARANTINE).ok()?.map(Self)
    }

    /// Before there is any content, so that there never is a program without it. Better no file than one that seems safe.
    pub fn begin(&self, item: &File, name: &str) -> io::Result<()> {
        match apple_double::set(item, QUARANTINE, &self.0) {
            // Some servers have no room for it.
            Err(e) if e.raw_os_error() == Some(libc::ENOTSUP) => Ok(()),
            // Where the system keeps attributes in files with such names, these cannot have any.
            Err(e) if e.raw_os_error() == Some(libc::EPERM) && name.starts_with("._") => Ok(()),
            result => result,
        }
    }

    /// When all the content is there.
    pub fn complete(&self, _: &Path) {}
}

/// Folders are marked, too: a program is one.
pub(super) fn create_dir(
    parent: &Folder,
    name: &OsStr,
    mode: u32,
    mark: Option<&Mark>,
) -> io::Result<()> {
    parent.create_dir(name, mode)?;
    let Some(mark) = mark else {
        return Ok(());
    };
    let marked = parent
        .below(Path::new(name))
        .and_then(|dir| mark.begin(dir.handle(), &name.to_string_lossy()));
    if marked.is_err() {
        parent.remove_empty_dir(name);
    }
    marked
}

/// For changing its times.
pub(super) fn dir_handle(folder: &Folder) -> io::Result<File> {
    folder.handle().try_clone()
}
