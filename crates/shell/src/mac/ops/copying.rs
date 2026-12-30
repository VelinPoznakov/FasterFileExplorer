//! The contents of one file, and what is said about it.
use super::Moment;
use super::disk::{self, Dir, Facts, Kind, Result, Trouble};
use super::transfer::{Mode, Transfer};
use std::ffi::{CStr, OsStr};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::Path;

const PIECE: usize = 1 << 20;
/// Smallest hole worth keeping.
const HOLE: usize = 1 << 16;

pub struct Buffer(Vec<u8>);

impl Default for Buffer {
    fn default() -> Self {
        Self(vec![0; PIECE])
    }
}

/// Kept by the system itself. Programs may not write some of these, and nobody misses them.
fn is_of_the_system(name: &CStr) -> bool {
    const NAMES: [&[u8]; 4] = [
        b"com.apple.macl",
        b"com.apple.provenance",
        b"com.apple.root.installed",
        b"com.apple.rootless",
    ];
    NAMES.contains(&name.to_bytes()) || name.to_bytes().starts_with(b"com.apple.system.")
}

/// Removes something unfinished of ours, unless its name belongs to something else by now.
pub fn discard(dir: &Dir, name: &OsStr, file: &impl AsRawFd) {
    if let (Ok(ours), Ok(there)) = (disk::facts(file), dir.stat(name))
        && ours.id() == there.id()
    {
        let _ = dir.unlink(name, false);
    }
}

/// Extended attributes of a folder that goes, for the one that takes its contents. What the Finder and other parts of the
/// system have noted there stays as it is.
pub fn hand_over(from: &impl AsRawFd, to: &impl AsRawFd) -> Result<()> {
    for name in disk::attribute_names(from)? {
        if is_of_the_system(&name) {
            continue;
        }
        let Some(value) = disk::attribute(from, &name)? else {
            continue;
        };
        match disk::attribute(to, &name)? {
            None => disk::set_attribute(to, &name, &value)?,
            Some(there) if there == value || name.to_bytes().starts_with(b"com.apple.") => {}
            Some(_) => return Err(Trouble::Exists),
        }
    }
    Ok(())
}

impl Transfer<'_> {
    /// Makes a new file with everything that belongs to `source`. Returns it, and what was read. On failure, nothing is left.
    pub(super) fn fill(&mut self, source: &File, dir: &Dir, name: &OsStr) -> Result<(File, Facts)> {
        const ATTEMPTS: usize = 3;
        for _ in 0..ATTEMPTS {
            let before = disk::facts(source)?;
            if before.kind != Kind::File {
                return Err(disk::CHANGED.into());
            }
            // A clone of a locked file would be locked as well, before anybody has checked it.
            let plain = before.flags & disk::SF_DATALESS == 0 && !before.is_locked();
            if self.can_clone() && plain {
                match clone(source, dir, name, &before) {
                    Ok(Some(copy)) => {
                        self.done += before.size;
                        return Ok((copy, before));
                    }
                    Err(e) if e == Trouble::Exists || e.is_full() => return Err(e),
                    // Another volume, or one that cannot do this.
                    _ => {}
                }
            }
            let copy = dir.create(name, 0o600)?;
            let done = self.done;
            let result = self
                .pour(source, &copy, &before)
                .and_then(|size| self.finish(source, &copy, &before, size));
            match result {
                Ok(true) => return Ok((copy, before)),
                Ok(false) => {
                    discard(dir, name, &copy);
                    self.done = done;
                }
                Err(e) => {
                    discard(dir, name, &copy);
                    return Err(e);
                }
            }
        }
        Err("The file kept changing while it was being copied. Close the program that uses it and try again.".into())
    }

    /// Copies the bytes. Returns how many there were.
    fn pour(&mut self, source: &File, copy: &File, before: &Facts) -> Result<u64> {
        // Reading holes is fast, but writing them would fill the disk. Asking where they are is not reliable for files that
        // have just been written, so what is empty in such a file is left out.
        let sparse = before.blocks.saturating_mul(512) < before.size;
        let name = self.engine.shared.current();
        let mut at = 0;
        loop {
            if !self.engine.shared.checkpoint() {
                return Err(Trouble::Cancelled);
            }
            self.engine.moment(Moment::Reading, OsStr::new(&name))?;
            let size = match source.read_at(&mut self.buffer.0, at) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                size => size?,
            };
            if size == 0 {
                break;
            }
            let data = &self.buffer.0[..size];
            if sparse {
                for (number, piece) in data.chunks(HOLE).enumerate() {
                    if piece.iter().any(|&b| b != 0) {
                        copy.write_all_at(piece, at + (number * HOLE) as u64)?;
                    }
                }
            } else {
                copy.write_all_at(data, at)?;
            }
            at += size as u64;
            self.done += size as u64;
            self.engine.shared.advance(self.done);
            // Somebody keeps adding to it.
            if at > before.size {
                break;
            }
        }
        if sparse {
            copy.set_len(at)?;
        }
        Ok(at)
    }

    /// False: the source has changed in the meantime, so the copy may be a mixture.
    fn finish(&mut self, source: &File, copy: &File, before: &Facts, size: u64) -> Result<bool> {
        let path = self.engine.shared.current();
        self.copy_attributes(source, copy, before, Path::new(&path))?;
        self.engine.moment(Moment::Checking, OsStr::new(&path))?;
        if size != before.size || !disk::facts(source)?.is_unchanged(before, true) {
            return Ok(false);
        }
        if disk::facts(copy)?.size != size {
            return Err("The copy is not complete. The original was kept.".into());
        }
        // Servers may report only now that they have no space or have lost the connection.
        if self.mode == Mode::Far || !self.to.local {
            disk::sync_file(copy, false)?;
        }
        Ok(true)
    }

    /// Everything but the contents: extended attributes with the resource fork, rights, times, and being hidden. Not being
    /// locked: that protects the original, and nobody could clean up after an unfinished copy.
    pub(super) fn copy_attributes(
        &mut self,
        from: &impl AsRawFd,
        to: &impl AsRawFd,
        facts: &Facts,
        path: &Path,
    ) -> Result<()> {
        for name in disk::attribute_names(from)? {
            let copied = disk::attribute(from, &name)
                .and_then(|value| value.map_or(Ok(()), |v| disk::set_attribute(to, &name, &v)));
            match copied {
                Err(_) if is_of_the_system(&name) => {}
                Err(e) if e.is_full() => return Err(e),
                Err(_) if self.mode == Mode::Copy => {
                    self.incomplete.get_or_insert_with(|| path.to_owned());
                }
                Err(_) => {
                    let text = "The destination cannot store the file's additional data. The original was kept.";
                    return Err(text.into());
                }
                Ok(()) => {}
            }
        }
        // Not every volume can store these.
        if facts.kind != Kind::Link {
            // Without the right to act as the owner, who is somebody else now.
            let _ = disk::set_mode(to, facts.mode & 0o777);
        }
        let flags = facts.flags & (libc::UF_HIDDEN | libc::UF_NODUMP);
        if flags != 0 {
            let _ = disk::set_flags(to, flags);
        }
        let _ = disk::set_times(to, facts);
        Ok(())
    }
}

/// `None`: the clone cannot be used, and is gone.
fn clone(source: &File, dir: &Dir, name: &OsStr, before: &Facts) -> Result<Option<File>> {
    dir.clone_file(source, name)?;
    let usable = dir.item(name).and_then(|copy| {
        disk::set_times(&copy, before)?;
        Ok(copy)
    });
    match usable {
        Ok(copy) => Ok(Some(copy)),
        Err(_) => {
            dir.unlink(name, false)?;
            Ok(None)
        }
    }
}
