//! Icons and thumbnails, made in the background.
pub use super::icon::symbol;
use super::{icon, thumbnail};
pub use crate::types::{Image, ImageKey};
use fx_core::ops::Wake;
use objc2::rc::autoreleasepool;
use parking_lot::{Condvar, Mutex};
use std::collections::HashSet;
use std::ffi::{c_int, c_uint};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Three pools of worker threads, as on Windows: icons come from the system, pictures are decoded in this process, videos
/// and documents by Quick Look in processes of its own. So slow ones never delay the others. LIFO: newest requests first,
/// so what is on screen now wins while scrolling.
pub struct ImageLoader {
    icons: Arc<Pool>,
    thumbs: Arc<Pool>,
    foreign: Arc<Pool>,
}

impl ImageLoader {
    pub fn new(wake: Wake) -> Self {
        // Decoding keeps a processor core busy. Half of them are left to other programs, which also go first.
        let decoders =
            std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 6));
        Self {
            icons: Pool::new("fx-icons", 2, wake.clone()),
            thumbs: Pool::new("fx-thumbs", decoders, wake.clone()),
            foreign: Pool::new("fx-foreign", 2, wake),
        }
    }

    /// Non-blocking; a key already queued or in flight is ignored.
    pub fn request(&self, key: ImageKey) {
        let pool = match &key {
            ImageKey::Thumb { path, .. } if thumbnail::is_foreign(&extension(path)) => {
                &self.foreign
            }
            ImageKey::Thumb { .. } => &self.thumbs,
            _ => &self.icons,
        };
        pool.request(key);
    }

    /// Forget queued (not started) thumbnail requests, e.g. on navigation. They may be requested again.
    pub fn clear_pending(&self) {
        for pool in [&self.thumbs, &self.foreign] {
            let mut state = pool.state.lock();
            let State { queue, known, .. } = &mut *state;
            for key in queue.drain(..) {
                known.remove(&key);
            }
        }
    }

    /// Finished images since the last call; `None` = no image available.
    pub fn poll(&self) -> Vec<(ImageKey, Option<Image>)> {
        let pools = [&self.icons, &self.thumbs, &self.foreign];
        pools.into_iter().flat_map(|p| p.take_done()).collect()
    }
}

impl Drop for ImageLoader {
    fn drop(&mut self) {
        for pool in [&self.icons, &self.thumbs, &self.foreign] {
            let mut state = pool.state.lock();
            state.closed = true;
            state.queue.clear();
            pool.signal.notify_all();
        }
    }
}

pub(super) fn extension(path: &Path) -> String {
    path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase()
}

/// A worker busy with one image for this long is written off and replaced.
const STUCK: Duration = Duration::from_secs(30);
/// How many more threads than intended there can be: those written off.
const MAX_STUCK: usize = 2;

struct Pool {
    name: &'static str,
    size: usize,
    wake: Wake,
    signal: Condvar,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Newest last.
    queue: Vec<ImageKey>,
    /// Queued, in flight or finished but not polled yet.
    known: HashSet<ImageKey>,
    done: Vec<(ImageKey, Option<Image>)>,
    /// Number of each thread, and since when it has been busy with one image.
    workers: Vec<(u32, Option<Instant>)>,
    next_id: u32,
    closed: bool,
}

impl State {
    fn healthy(&self) -> usize {
        let healthy = |busy: Option<Instant>| busy.is_none_or(|t| t.elapsed() < STUCK);
        self.workers.iter().filter(|w| healthy(w.1)).count()
    }
}

impl Pool {
    fn new(name: &'static str, size: usize, wake: Wake) -> Arc<Self> {
        Arc::new(Self {
            name,
            size,
            wake,
            signal: Condvar::new(),
            state: Mutex::default(),
        })
    }

    fn request(self: &Arc<Self>, key: ImageKey) {
        let mut state = self.state.lock();
        if !state.known.insert(key.clone()) {
            return;
        }
        state.queue.push(key);
        while state.healthy() < self.size && state.workers.len() < self.size + MAX_STUCK {
            let id = state.next_id;
            state.next_id += 1;
            state.workers.push((id, None));
            let pool = self.clone();
            let started = std::thread::Builder::new()
                .name(self.name.into())
                .spawn(move || {
                    pool.work(id);
                    pool.state.lock().workers.retain(|w| w.0 != id);
                });
            if started.is_err() {
                state.workers.pop();
                break;
            }
        }
        self.signal.notify_one();
    }

    fn take_done(&self) -> Vec<(ImageKey, Option<Image>)> {
        let mut state = self.state.lock();
        let done = std::mem::take(&mut state.done);
        for (key, _) in &done {
            state.known.remove(key);
        }
        done
    }

    fn work(&self, id: u32) {
        in_background();
        let stopped = || self.state.lock().closed;
        loop {
            let Some(key) = self.next(id) else { return };
            let load = || autoreleasepool(|_| load(&key, &stopped));
            let image = catch_unwind(AssertUnwindSafe(load)).unwrap_or(None);
            self.state.lock().done.push((key, image));
            (self.wake)();
        }
    }

    /// Waits for something to do; `None` = the thread is not needed any more.
    fn next(&self, id: u32) -> Option<ImageKey> {
        let mut state = self.state.lock();
        loop {
            if let Some(me) = state.workers.iter_mut().find(|w| w.0 == id) {
                me.1 = None;
            }
            // One that was written off and came back after all is surplus once it has been replaced.
            if state.closed || state.healthy() > self.size {
                return None;
            }
            if let Some(key) = state.queue.pop() {
                if let Some(me) = state.workers.iter_mut().find(|w| w.0 == id) {
                    me.1 = Some(Instant::now());
                }
                return Some(key);
            }
            self.signal.wait(&mut state);
        }
    }
}

unsafe extern "C" {
    fn pthread_set_qos_class_self_np(class: c_uint, relative_priority: c_int) -> c_int;
    fn setiopolicy_np(kind: c_int, scope: c_int, policy: c_int) -> c_int;
}

/// For the threads of the pools: they give way to everything else, and what is only in the cloud can't be read by them
/// instead of being downloaded.
fn in_background() {
    const QOS_CLASS_UTILITY: c_uint = 0x11;
    const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: c_int = 3;
    const IOPOL_SCOPE_THREAD: c_int = 1;
    const IOPOL_MATERIALIZE_DATALESS_FILES_OFF: c_int = 1;
    // SAFETY: both affect this thread only. Should the second fail, files marked as being in the cloud are still left alone.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
        setiopolicy_np(
            IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
            IOPOL_SCOPE_THREAD,
            IOPOL_MATERIALIZE_DATALESS_FILES_OFF,
        );
    }
}

fn load(key: &ImageKey, stopped: &dyn Fn() -> bool) -> Option<Image> {
    match key {
        ImageKey::Thumb {
            cached_only: true, ..
        } => None,
        ImageKey::Thumb { path, px, .. } => thumbnail::load(path, *px, stopped),
        _ => icon::load(key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn thumb(path: &Path, cached_only: bool) -> ImageKey {
        ImageKey::Thumb {
            path: path.to_path_buf(),
            px: 64,
            stamp: 0,
            cached_only,
        }
    }

    fn wait_for(
        loader: &ImageLoader,
        count: usize,
        start: Instant,
    ) -> Vec<(ImageKey, Option<Image>)> {
        let mut done = Vec::new();
        while done.len() < count {
            done.extend(loader.poll());
            assert!(start.elapsed() < Duration::from_secs(60), "{}", done.len());
            std::thread::sleep(Duration::from_millis(2));
        }
        done
    }

    #[test]
    fn every_picture_arrives_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = |i: usize| dir.path().join(format!("{i}.bmp"));
        for i in 0..20 {
            std::fs::write(path(i), thumbnail::bitmap(200, 100, [i as u8 * 10, 0, 0])).unwrap();
        }
        let woken = Arc::new(AtomicUsize::new(0));
        let counter = woken.clone();
        let loader = ImageLoader::new(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        let start = Instant::now();
        // The last one does not exist.
        for i in (0..20).chain(0..21) {
            loader.request(thumb(&path(i), false));
        }
        loader.request(thumb(&path(1), true));
        let done = wait_for(&loader, 22, start);
        assert_eq!(done.len(), 22);
        assert!(woken.load(Ordering::Relaxed) >= 22);
        for (key, image) in done {
            let expected = (0..20).find(|&i| key == thumb(&path(i), false));
            let Some(i) = expected else {
                assert!(image.is_none(), "{key:?}");
                continue;
            };
            let image = image.unwrap();
            assert_eq!((image.width, image.height), (64, 32));
            assert!(
                image.rgba[0].abs_diff(i as u8 * 10) < 3,
                "{}",
                image.rgba[0]
            );
        }
        // What was cleared may be asked for again, and closing does not wait for the queue.
        for i in 0..20 {
            loader.request(thumb(&path(i), false));
        }
        loader.clear_pending();
        loader.request(thumb(&path(3), false));
        while !loader.poll().iter().any(|d| d.0 == thumb(&path(3), false)) {
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(2));
        }
        let pool = Arc::downgrade(&loader.thumbs);
        drop(loader);
        while pool.strong_count() > 0 {
            assert!(start.elapsed() < Duration::from_secs(90), "still running");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn icons_arrive() {
        let loader = ImageLoader::new(Arc::new(|| {}));
        let item = |path: &str| ImageKey::Item {
            path: path.into(),
            px: 48,
        };
        let keys = [
            item("/System/Library/CoreServices/Finder.app"),
            item("/"),
            ImageKey::Folder { px: 48 },
        ];
        for key in &keys {
            loader.request(key.clone());
        }
        loader.request(item("/no such file.app"));
        for (key, image) in wait_for(&loader, 4, Instant::now()) {
            assert_eq!(image.is_some(), keys.contains(&key), "{key:?}");
        }
    }
}
