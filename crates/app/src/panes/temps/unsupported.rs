//! No temporary copies are made on macOS yet, because nothing is written there. So files inside of a .zip cannot be opened.
use fx_core::i18n::tr;
use std::io;
use std::path::{Path, PathBuf};

pub struct Temp(PathBuf);

#[derive(Default)]
pub struct Temps;

impl Temps {
    pub fn add(&mut self, _: Temp) {}
}

impl Temp {
    pub fn dir(&self) -> &Path {
        &self.0
    }
    pub fn note(&mut self, _: &Path) -> io::Result<()> {
        Err(not_yet())
    }
}

fn not_yet() -> io::Error {
    io::Error::other(tr("Changing files is not available on macOS yet."))
}

pub fn base() -> PathBuf {
    std::env::temp_dir()
}

pub fn create(_: &Path) -> io::Result<Temp> {
    Err(not_yet())
}

pub fn clean_up(_: &Path) -> Vec<PathBuf> {
    Vec::new()
}

pub fn acknowledge(_: &Path) {}
