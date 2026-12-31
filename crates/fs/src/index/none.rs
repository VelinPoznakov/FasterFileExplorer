//! Only NTFS keeps a list of changes that anybody may read. Elsewhere every search looks at the drive itself.
use crate::list::{self, Chunk, DirBuffer, RawEntry};
use std::io;
use std::path::{Path, PathBuf};

pub fn start(_dir: PathBuf) {}
pub fn stop() {}
pub fn forget(_dir: &Path) {}

#[derive(Debug)]
pub struct Pause(());

pub fn pause() -> Pause {
    Pause(())
}

#[derive(Clone, Copy)]
pub(crate) enum At {}

pub(crate) struct Known;

impl Known {
    pub fn below(roots: &[PathBuf]) -> (Self, Vec<Option<At>>) {
        (Self, vec![None; roots.len()])
    }
    pub fn numbered(roots: &[PathBuf]) -> (Self, Vec<Option<At>>) {
        Self::below(roots)
    }
    pub fn child(&self, _of: Option<At>, _item: &RawEntry) -> Option<At> {
        None
    }
    pub fn enumerate(
        &self,
        path: &Path,
        _at: Option<At>,
        buffers: &mut Buffers,
        stop: &dyn Fn() -> bool,
        on_chunk: &mut dyn FnMut(Chunk<'_>),
    ) -> io::Result<()> {
        list::enumerate(path, &mut buffers.0, stop, on_chunk)
    }
    pub fn enumerate_drive(
        &self,
        path: &Path,
        at: Option<At>,
        buffers: &mut Buffers,
        stop: &dyn Fn() -> bool,
        on_chunk: &mut dyn FnMut(Chunk<'_>),
    ) -> io::Result<()> {
        self.enumerate(path, at, buffers, stop, on_chunk)
    }
}

pub(crate) struct Buffers(DirBuffer);

impl Buffers {
    pub fn new() -> Self {
        Self(DirBuffer::new())
    }
}
