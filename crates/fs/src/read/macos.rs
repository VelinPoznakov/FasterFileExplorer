use super::cloud_only;
use crate::mac::{IOPOL_MATERIALIZE_DATALESS_FILES_OFF, set_download_policy};
use std::ffi::c_int;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::macos::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// `st_flags` of files and folders whose content is only in the cloud.
pub(crate) const SF_DATALESS: u32 = 0x4000_0000;

/// Regular files only: devices may have no end, and a pipe would let us wait for somebody who writes into it.
pub(crate) fn open(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::EDEADLK) => cloud_only(),
            _ => e,
        })?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "This is not a regular file",
        ));
    }
    Ok(file)
}

/// The system notices by itself that a file is read from front to back.
pub(crate) fn open_sequential(path: &Path) -> io::Result<File> {
    open(path)
}

pub(crate) fn is_cloud_only(file: &File) -> io::Result<bool> {
    Ok(file.metadata()?.st_flags() & SF_DATALESS != 0)
}

/// During `work`, reading what is only in the cloud fails on this thread (EDEADLK) instead of downloading it. That
/// includes folders whose list of names has not been fetched yet.
pub(crate) fn without_downloads<T>(work: impl FnOnce() -> T) -> T {
    struct Restore(Option<c_int>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(policy) = self.0 {
                let _ = set_download_policy(policy);
            }
        }
    }
    // Should it fail, files that are marked as being in the cloud are still left alone by all callers.
    let _restore = Restore(set_download_policy(IOPOL_MATERIALIZE_DATALESS_FILES_OFF).ok());
    work()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipes_and_folders_are_refused_at_once() {
        let t = tempfile::tempdir().unwrap();
        let pipe = t.path().join("pipe");
        crate::testing::pipe(&pipe);
        for path in [pipe.as_path(), t.path()] {
            assert_eq!(open(path).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        assert!(open(Path::new("/dev/zero")).is_err());
    }

    #[test]
    fn the_policy_is_set_only_meanwhile() {
        const OFF: c_int = IOPOL_MATERIALIZE_DATALESS_FILES_OFF;
        let now = || {
            let policy = set_download_policy(OFF).unwrap();
            set_download_policy(policy).unwrap();
            policy
        };
        let before = now();
        assert_ne!(before, OFF);
        without_downloads(|| {
            assert_eq!(now(), OFF);
            without_downloads(|| assert_eq!(now(), OFF));
            assert_eq!(now(), OFF);
        });
        assert_eq!(now(), before);
    }
}
