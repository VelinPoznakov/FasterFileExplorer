//! Finds out where shortcuts lead, on a thread of its own: a target on a dead server takes long and must hold up nothing else.
use crate::kinds;
use crate::pictures::Pic;
use crossbeam_channel::{Receiver, Sender, unbounded};
use fx_core::ops::Wake;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What a shortcut leads to.
#[derive(Clone, Copy)]
pub enum Target {
    /// Has an icon that only the shell knows.
    Program,
    Other(Pic),
}

type Answer = (PathBuf, Target);

pub struct Links {
    known: HashMap<PathBuf, Option<Target>>,
    ask: Option<Sender<PathBuf>>,
    answers: (Sender<Answer>, Receiver<Answer>),
    wake: Wake,
}

impl Links {
    pub fn new(wake: Wake) -> Self {
        Self {
            known: HashMap::new(),
            ask: None,
            answers: unbounded(),
            wake,
        }
    }
    /// Once per frame.
    pub fn poll(&mut self) {
        while let Ok((lnk, target)) = self.answers.1.try_recv() {
            self.known.insert(lnk, Some(target));
        }
    }
    /// `None` = not known yet.
    pub fn get(&mut self, lnk: &Path) -> Option<Target> {
        if let Some(known) = self.known.get(lnk) {
            return *known;
        }
        if self.known.len() > 5000 {
            self.known.clear();
        }
        self.known.insert(lnk.to_path_buf(), None);
        let (tx, wake) = (self.answers.0.clone(), self.wake.clone());
        let ask = self.ask.get_or_insert_with(|| {
            let (ask, asked) = unbounded::<PathBuf>();
            // Without the thread shortcuts simply keep our icon.
            let _ = std::thread::Builder::new()
                .name("links".into())
                .spawn(move || {
                    for lnk in asked {
                        let target = target_of(&lnk);
                        if tx.send((lnk, target)).is_err() {
                            return;
                        }
                        wake();
                    }
                });
            ask
        });
        let _ = ask.send(lnk.to_path_buf());
        None
    }
}

fn target_of(lnk: &Path) -> Target {
    // Merely showing a folder must not make Windows sign in to the server that some downloaded shortcut names. So such
    // a target is judged by its name, and Windows is not asked for its icon either.
    if let Some(target) = fx_shell::launch::shortcut_on_server(lnk) {
        return Target::Other(match target.extension() {
            Some(ext) => kinds::picture(&ext.to_string_lossy()),
            None => Pic::Folder,
        });
    }
    // Store apps and parts of the system have no path.
    let Some(target) = fx_shell::launch::resolve_shortcut(lnk) else {
        return Target::Program;
    };
    if target.is_dir() {
        return Target::Other(Pic::Folder);
    }
    match kinds::picture(&target.extension().unwrap_or_default().to_string_lossy()) {
        Pic::App => Target::Program,
        other => Target::Other(other),
    }
}
