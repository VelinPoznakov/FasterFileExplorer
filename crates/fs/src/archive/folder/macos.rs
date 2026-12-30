//! Everything goes through the open folder and not through its path, and the way down from there never leads through a
//! link. So whatever anybody puts in place of a folder meanwhile, nothing is written anywhere else.
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// A folder in which new items are created. Nothing in here replaces anything.
pub(in crate::archive) struct Folder {
    path: PathBuf,
    dir: File,
}

/// A name and nothing else, whatever has been checked before.
fn single(name: &OsStr) -> io::Result<CString> {
    if matches!(name.as_bytes(), b"" | b"." | b"..") || name.as_bytes().contains(&b'/') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(CString::new(name.as_bytes())?)
}

fn check(result: libc::c_int) -> io::Result<()> {
    match result {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

impl Folder {
    /// The user has chosen this one, so a link is followed.
    pub fn open(path: &Path) -> io::Result<Self> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            dir,
        })
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            path: self.path.clone(),
            dir: self.dir.try_clone()?,
        })
    }

    /// The folder at this relative path. No part of it may be a link.
    pub fn below(&self, inner: &Path) -> io::Result<Self> {
        let mut found: Option<File> = None;
        for part in inner {
            found = Some(open_dir(found.as_ref().unwrap_or(&self.dir), part)?);
        }
        Ok(Self {
            path: self.path.join(inner),
            dir: found.ok_or(io::ErrorKind::InvalidInput)?,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The open folder itself, for its times and attributes.
    pub fn handle(&self) -> &File {
        &self.dir
    }

    /// Whether anything has this name.
    pub fn holds(&self, name: &OsStr) -> bool {
        self.facts(name).is_ok()
    }

    pub fn holds_folder(&self, name: &OsStr) -> bool {
        open_dir(&self.dir, name).is_ok()
    }

    /// Device, number and type of an item; links are not followed.
    pub fn facts(&self, name: &OsStr) -> io::Result<libc::stat> {
        let name = single(name)?;
        let mut facts = std::mem::MaybeUninit::uninit();
        // SAFETY: open folder, NUL-terminated name, and room for the structure, which is read only if it has been filled.
        unsafe {
            check(libc::fstatat(
                self.dir.as_raw_fd(),
                name.as_ptr(),
                facts.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            ))?;
            Ok(facts.assume_init())
        }
    }

    /// `mode`: the rights, from which the system takes what the user does not want to give (umask).
    pub fn create_dir(&self, name: &OsStr, mode: u32) -> io::Result<()> {
        let name = single(name)?;
        // SAFETY: open folder and NUL-terminated name.
        check(unsafe {
            libc::mkdirat(
                self.dir.as_raw_fd(),
                name.as_ptr(),
                mode as libc::mode_t & 0o777,
            )
        })
    }

    pub fn create_file(&self, name: &OsStr, mode: u32) -> io::Result<File> {
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
        open_at(&self.dir, name, flags, mode & 0o777)
    }

    /// Give a file of this folder another name in it. Fails with `AlreadyExists` instead of replacing anything.
    pub fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        let dir = self.dir.as_raw_fd();
        let (old, new) = (single(from)?, single(to)?);
        // SAFETY: open folder and NUL-terminated names.
        let exclusive = check(unsafe {
            libc::renameatx_np(dir, old.as_ptr(), dir, new.as_ptr(), libc::RENAME_EXCL)
        });
        if !matches!(&exclusive, Err(e) if e.raw_os_error() == Some(libc::ENOTSUP)) {
            return exclusive;
        }
        // FAT and some servers can't do that. There an empty file of ours takes the name first, and only that is replaced.
        let ours = self.create_file(to, 0o600)?;
        if !self.is_named(&ours, to) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // SAFETY: as above.
        let renamed = check(unsafe { libc::renameat(dir, old.as_ptr(), dir, new.as_ptr()) });
        if renamed.is_err() {
            self.discard(to, &ours);
        }
        renamed
    }

    /// Delete this file, which we have created here, unless something else has got its name.
    pub fn discard(&self, name: &OsStr, file: &File) {
        if self.is_named(file, name) {
            let _ = self.remove(name, 0);
        }
    }

    pub fn remove_empty_dir(&self, name: &OsStr) {
        let _ = self.remove(name, libc::AT_REMOVEDIR);
    }

    pub fn remove(&self, name: &OsStr, flags: libc::c_int) -> io::Result<()> {
        let name = single(name)?;
        // SAFETY: open folder and NUL-terminated name.
        check(unsafe { libc::unlinkat(self.dir.as_raw_fd(), name.as_ptr(), flags) })
    }

    fn is_named(&self, file: &File, name: &OsStr) -> bool {
        let (Ok(open), Ok(named)) = (file.metadata(), self.facts(name)) else {
            return false;
        };
        (open.dev(), open.ino()) == (named.st_dev as u64, named.st_ino)
    }

    /// Bytes available to the user, if known.
    pub fn free_space(&self) -> Option<u64> {
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: open folder, and room for the structure, which is read only if it has been filled.
        let info = unsafe {
            check(libc::fstatfs(self.dir.as_raw_fd(), info.as_mut_ptr())).ok()?;
            info.assume_init()
        };
        info.f_bavail.checked_mul(info.f_bsize.into())
    }
}

fn open_dir(dir: &File, name: &OsStr) -> io::Result<File> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
    open_at(dir, name, flags, 0)
}

fn open_at(dir: &File, name: &OsStr, flags: libc::c_int, mode: u32) -> io::Result<File> {
    let name = single(name)?;
    loop {
        // SAFETY: open folder and NUL-terminated name; nobody else owns the new descriptor.
        unsafe {
            let flags = flags | libc::O_CLOEXEC;
            match libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) {
                -1 => {
                    let e = io::Error::last_os_error();
                    if e.kind() != io::ErrorKind::Interrupted {
                        return Err(e);
                    }
                }
                file => return Ok(File::from_raw_fd(file)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn links_are_never_followed_on_the_way_down() {
        let t = tempfile::tempdir().unwrap();
        let (dest, outside) = (t.path().join("dest"), t.path().join("outside"));
        fs::create_dir_all(dest.join("a/b")).unwrap();
        fs::create_dir_all(outside.join("b")).unwrap();
        symlink(&outside, dest.join("link")).unwrap();
        symlink(outside.join("new"), dest.join("dangling")).unwrap();
        let folder = Folder::open(&dest).unwrap();
        assert!(folder.below(Path::new("a/b")).is_ok());
        for path in ["link", "link/b", "a/../../outside", "..", "", "/tmp"] {
            assert!(folder.below(Path::new(path)).is_err(), "{path}");
        }
        assert!(folder.holds_folder("a".as_ref()) && !folder.holds_folder("link".as_ref()));
        assert!(folder.holds("dangling".as_ref()) && !folder.holds("none".as_ref()));
        for name in ["dangling", "link", "a"] {
            let taken = |e: io::Error| e.kind() == io::ErrorKind::AlreadyExists;
            assert!(folder.create_file(name.as_ref(), 0o666).is_err_and(taken));
            assert!(folder.create_dir(name.as_ref(), 0o777).is_err_and(taken));
        }
        for name in ["a/x", "../x", "..", ".", "", "x\0y"] {
            assert!(folder.create_file(name.as_ref(), 0o666).is_err(), "{name}");
            assert!(folder.create_dir(name.as_ref(), 0o777).is_err(), "{name}");
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    }

    #[test]
    fn only_our_own_file_is_discarded() {
        let t = tempfile::tempdir().unwrap();
        let folder = Folder::open(t.path()).unwrap();
        let name = OsStr::new("report.txt");
        let ours = folder.create_file(name, 0o666).unwrap();
        // Another program has saved its own file under this name.
        fs::write(t.path().join("saved"), "theirs").unwrap();
        fs::rename(t.path().join("saved"), t.path().join(name)).unwrap();
        folder.discard(name, &ours);
        assert_eq!(fs::read(t.path().join(name)).unwrap(), b"theirs");
        let ours = folder.create_file("x".as_ref(), 0o666).unwrap();
        folder.discard("x".as_ref(), &ours);
        assert!(!folder.holds("x".as_ref()));
    }
}
