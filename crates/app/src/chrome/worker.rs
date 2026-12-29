//! One-shot background jobs: everything that may touch the disk, the network or the shell runs here, never on the UI thread.
use crossbeam_channel::{Receiver, TryRecvError, bounded};
use eframe::egui;
use fx_core::CancelToken;

/// A value being computed on its own thread. Dropping the job cancels it.
pub struct Job<T> {
    rx: Receiver<T>,
    cancel: CancelToken,
}

/// What a job can tell right now.
pub enum Poll<T> {
    Pending,
    Ready(T),
    /// The worker died (panicked or could not be started); no value will ever come.
    Lost,
}

impl<T: Send + 'static> Job<T> {
    pub fn spawn(
        ctx: &egui::Context,
        name: &str,
        work: impl FnOnce(&CancelToken) -> T + Send + 'static,
    ) -> Self {
        /// Wakes the UI even when the worker panics, so that a lost job is noticed.
        struct Wake(egui::Context);
        impl Drop for Wake {
            fn drop(&mut self) {
                self.0.request_repaint();
            }
        }
        let (tx, rx) = bounded(1);
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let wake = Wake(ctx.clone());
        // A failed spawn drops `tx`, which `poll` reports as `Lost`.
        let _ = std::thread::Builder::new()
            .name(format!("chrome-{name}"))
            .spawn(move || {
                let wake = wake;
                let value = work(&token);
                if !token.is_cancelled() {
                    let _ = tx.send(value);
                    drop(tx);
                    drop(wake);
                }
            });
        Self { rx, cancel }
    }

    pub fn poll(&self) -> Poll<T> {
        match self.rx.try_recv() {
            Ok(v) => Poll::Ready(v),
            Err(TryRecvError::Empty) => Poll::Pending,
            Err(TryRecvError::Disconnected) => Poll::Lost,
        }
    }

    /// Block until the job is over.
    pub fn wait(self) -> Option<T> {
        self.rx.recv().ok()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Take the result out of an optional job slot; the slot is emptied when the job is over.
pub fn take<T: Send + 'static>(slot: &mut Option<Job<T>>) -> Option<T> {
    match slot.as_ref()?.poll() {
        Poll::Pending => None,
        Poll::Lost => {
            *slot = None;
            None
        }
        Poll::Ready(v) => {
            *slot = None;
            Some(v)
        }
    }
}
