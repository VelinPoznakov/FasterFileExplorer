//! Folder sizes computed in the background, newest request first.
use crossbeam_channel::{Receiver, Sender, unbounded};
use fx_core::CancelToken;
use fx_core::ops::Wake;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Default)]
struct Queue {
    waiting: Vec<PathBuf>,
    running: bool,
    cancel: CancelToken,
}

pub struct Sizes {
    known: HashMap<PathBuf, Option<u64>>,
    queue: Arc<Mutex<Queue>>,
    tx: Sender<(PathBuf, Option<u64>)>,
    rx: Receiver<(PathBuf, Option<u64>)>,
}

impl Default for Sizes {
    fn default() -> Self {
        let (tx, rx) = unbounded();
        Self {
            known: HashMap::new(),
            queue: Arc::default(),
            tx,
            rx,
        }
    }
}

impl Sizes {
    /// Size if known; otherwise it is computed and `wake` called.
    pub fn get(&mut self, path: &Path, wake: impl FnOnce() -> Wake) -> Option<u64> {
        if let Some(known) = self.known.get(path) {
            return *known;
        }
        self.known.insert(path.to_path_buf(), None);
        let mut q = self.queue.lock();
        q.waiting.push(path.to_path_buf());
        if !q.running {
            q.running = true;
            let (queue, tx, wake) = (self.queue.clone(), self.tx.clone(), wake());
            let started = std::thread::Builder::new()
                .name("folder sizes".into())
                .spawn(move || work(&queue, &tx, &wake));
            q.running = started.is_ok();
        }
        None
    }

    pub fn poll(&mut self) -> bool {
        let mut any = false;
        for (path, size) in self.rx.try_iter() {
            any = true;
            match size {
                Some(s) => self.known.insert(path, Some(s)),
                // Cancelled: may be asked for again.
                None => self.known.remove(&path),
            };
        }
        any
    }

    /// Stop computing sizes for folders that are no longer on screen; finished results stay.
    pub fn forget_requests(&mut self) {
        let mut q = self.queue.lock();
        q.waiting.clear();
        q.cancel.cancel();
        q.cancel = CancelToken::new();
        self.known.retain(|_, v| v.is_some());
    }

    pub fn clear(&mut self) {
        self.forget_requests();
        self.known.clear();
    }
}

fn work(queue: &Mutex<Queue>, tx: &Sender<(PathBuf, Option<u64>)>, wake: &Wake) {
    loop {
        let (path, cancel) = {
            let mut q = queue.lock();
            let Some(path) = q.waiting.pop() else {
                q.running = false;
                return;
            };
            (path, q.cancel.clone())
        };
        let size = fx_fs::size::dir_size(&path, &cancel).map(|s| s.bytes);
        if tx.send((path, size)).is_err() {
            return;
        }
        wake();
    }
}
