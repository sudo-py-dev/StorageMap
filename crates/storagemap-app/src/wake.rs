//! Lets background threads ask the UI thread to refresh.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Runs a one-shot backend operation without borrowing UI state.
pub struct Task<T>(Receiver<Result<T, String>>);

impl<T: Send + 'static> Task<T> {
    pub fn start(
        name: &str,
        waker: Waker,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _ = tx.send(work());
                waker.wake();
            })?;
        Ok(Self(rx))
    }

    pub fn poll(&self) -> Option<Result<T, String>> {
        match self.0.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("background worker disconnected".into())),
        }
    }
}

/// A cheap, thread-safe "something changed, refresh" signal. Workers call
/// [`Waker::wake`] when they finish; the UI thread then polls their state.
#[derive(Clone)]
pub struct Waker(Arc<dyn Fn() + Send + Sync>);

impl Waker {
    pub fn new(f: impl Fn() + Send + Sync + 'static) -> Self {
        Waker(Arc::new(f))
    }

    pub fn wake(&self) {
        (self.0)();
    }
}

impl std::fmt::Debug for Waker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Waker")
    }
}
