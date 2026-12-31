//! The last resort before an original is deleted: reading both files. Only needed if something has happened to the original
//! since it was copied, or if the drive could not tell.
use super::crew::Crew;
use super::disk::{self, Trouble};
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use windows::Win32::Storage::FileSystem::FILE_FLAG_SEQUENTIAL_SCAN;

/// Read at a time from each file.
const PIECE: u64 = 1 << 20;

/// The originals that have been compared.
#[cfg(test)]
pub static COMPARED: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

/// What is to happen to copies in this folder, or to their originals, before they are compared.
#[cfg(test)]
pub type Spoiling = fn(copy: &Path, original: &Path);
#[cfg(test)]
pub static SPOILING: parking_lot::Mutex<Vec<(PathBuf, Spoiling)>> =
    parking_lot::Mutex::new(Vec::new());

#[cfg(test)]
pub fn spoil(copy: &Path, original: &Path) {
    let plain = crate::util::plain(copy);
    let all = SPOILING.lock().clone();
    for (_, how) in all.iter().filter(|(dir, _)| plain.starts_with(dir)) {
        how(copy, original);
    }
}

/// What could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Original,
    Copy,
}

/// Whether `copy` has all the contents of `original`. The caller sees to it that nobody writes to the original.
/// `streams`: also those besides the main one. What has been compared is added to the progress and to `counted`.
pub fn has_contents_of(
    copy: &Path,
    original: &Path,
    streams: bool,
    crew: &Crew,
    counted: &mut u64,
) -> Result<bool, (Side, Trouble)> {
    #[cfg(test)]
    COMPARED.lock().push(crate::util::plain(original));
    let of_original = |e: std::io::Error| (Side::Original, e.into());
    let mut names = vec!["".into()];
    if streams {
        names.extend(disk::named_streams(original).map_err(|e| (Side::Original, e))?);
    }
    for stream in names {
        let there = match open(copy, &stream) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            other => other.map_err(|e| (Side::Copy, e.into()))?,
        };
        let here = open(original, &stream).map_err(of_original)?;
        if !are_equal(here, there, crew, counted)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn open(path: &Path, stream: &OsStr) -> std::io::Result<File> {
    let mut name = path.as_os_str().to_owned();
    name.push(stream);
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN.0)
        .open(PathBuf::from(name))
}

fn are_equal(
    original: File,
    copy: File,
    crew: &Crew,
    counted: &mut u64,
) -> Result<bool, (Side, Trouble)> {
    let of_original = |e: std::io::Error| (Side::Original, e.into());
    let of_copy = |e: std::io::Error| (Side::Copy, e.into());
    let len = original.metadata().map_err(of_original)?.len();
    if copy.metadata().map_err(of_copy)?.len() != len {
        return Ok(false);
    }
    // One more than there is, so that the end shows.
    let size = PIECE.min(len + 1) as usize;
    let (mut left, mut right) = (vec![0; size], vec![0; size]);
    loop {
        if !crew.go_on() {
            return Err((Side::Copy, Trouble::Cancelled));
        }
        let n = fill(&original, &mut left).map_err(of_original)?;
        if fill(&copy, &mut right).map_err(of_copy)? != n || left[..n] != right[..n] {
            return Ok(false);
        }
        crew.add(n as u64);
        *counted += n as u64;
        if n < size {
            return Ok(true);
        }
    }
}

/// Less than the whole piece only at the end of the file.
fn fill(mut file: &File, piece: &mut [u8]) -> std::io::Result<usize> {
    let mut done = 0;
    while done < piece.len() {
        match file.read(&mut piece[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::sink::Shared;
    use crate::ops::tests::{quiet, temp};
    use std::sync::Arc;

    #[test]
    fn every_difference_is_found() {
        let (_t, d) = temp();
        let shared = Shared::new(Arc::default(), Arc::default(), quiet());
        let crew = Crew::new(&shared, 0, false);
        let (a, b) = (d.join("a"), d.join("b"));
        let is_copy = || has_contents_of(&b, &a, true, &crew, &mut 0);
        let piece = PIECE as usize;
        for len in [0, 1, piece - 1, piece, piece + 1, 2 * piece + 5] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            std::fs::write(&a, &data).unwrap();
            std::fs::write(&b, &data).unwrap();
            assert_eq!(is_copy(), Ok(true), "{len}");
            std::fs::write(&b, [&*data, b"x"].concat()).unwrap();
            assert_eq!(is_copy(), Ok(false), "{len}");
            for place in [0, len / 2, len.saturating_sub(1)] {
                let mut other = data.clone();
                if let Some(byte) = other.get_mut(place) {
                    *byte ^= 0x80;
                    std::fs::write(&b, &other).unwrap();
                    assert_eq!(is_copy(), Ok(false), "{len} at {place}");
                }
            }
        }
        crew.stop.store(1, std::sync::atomic::Ordering::Relaxed);
        std::fs::write(&b, std::fs::read(&a).unwrap()).unwrap();
        assert_eq!(is_copy(), Err((Side::Copy, Trouble::Cancelled)));
        std::fs::remove_file(&b).unwrap();
        assert_eq!(is_copy(), Ok(false));
    }
}
