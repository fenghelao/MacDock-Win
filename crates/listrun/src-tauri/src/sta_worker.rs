//! Dedicated COM apartment threads with bounded, fail-open calls.
//!
//! COM interface pointers are not `Send`, so every Shell/UIA object is created,
//! used and released inside a job that runs on the worker's own thread. Callers
//! only send closures over `mpsc` and receive plain data back over a one-shot
//! channel with a hard timeout. A worker that is stuck in a cross-process call
//! (hung Explorer, unresponsive dialog) is abandoned and replaced, so a hung
//! target can never stall the caller for longer than the timeout.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Hard upper bound for any cross-process call (M4.0 acceptance: ≤300 ms).
pub const CROSS_PROCESS_TIMEOUT: Duration = Duration::from_millis(300);

/// Abandoned threads still blocked in a hung call. Past this limit the worker
/// refuses new work instead of leaking more threads.
const MAX_STUCK_THREADS: usize = 4;

type Job = Box<dyn FnOnce() + Send + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WorkerError {
    #[error("worker call timed out")]
    Timeout,
    #[error("worker is saturated by hung calls")]
    Saturated,
    #[error("worker thread is unavailable")]
    Disconnected,
    #[error("worker job panicked")]
    Panicked,
}

struct Handle {
    generation: u64,
    sender: mpsc::Sender<Job>,
}

struct Inner {
    handle: Option<Handle>,
    next_generation: u64,
}

/// A single-threaded COM apartment reachable only through message passing.
pub struct StaWorker {
    name: &'static str,
    timeout: Duration,
    inner: Mutex<Inner>,
    live_threads: Arc<AtomicUsize>,
}

impl StaWorker {
    pub fn new(name: &'static str, timeout: Duration) -> Self {
        Self {
            name,
            timeout,
            inner: Mutex::new(Inner {
                handle: None,
                next_generation: 0,
            }),
            live_threads: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Runs `job` on the worker thread and waits at most the configured timeout.
    pub fn call<R, F>(&self, job: F) -> Result<R, WorkerError>
    where
        R: Send + 'static,
        F: FnOnce() -> R + Send + 'static,
    {
        let (result_sender, result_receiver) = mpsc::sync_channel(1);
        let wrapped: Job = Box::new(move || {
            let result = catch_unwind(AssertUnwindSafe(job));
            let _ = result_sender.send(result);
        });
        let generation = self.submit(wrapped)?;
        match result_receiver.recv_timeout(self.timeout) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Err(WorkerError::Panicked),
            Err(RecvTimeoutError::Timeout) => {
                self.abandon(generation);
                tracing::warn!(worker = self.name, "worker call timed out; thread replaced");
                Err(WorkerError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.abandon(generation);
                Err(WorkerError::Disconnected)
            }
        }
    }

    /// Number of worker threads alive, including abandoned hung ones.
    pub fn live_threads(&self) -> usize {
        self.live_threads.load(Ordering::SeqCst)
    }

    fn submit(&self, mut job: Job) -> Result<u64, WorkerError> {
        let mut inner = self.inner.lock().map_err(|_| WorkerError::Disconnected)?;
        // One retry: a previously spawned thread may have exited on its own.
        for _ in 0..2 {
            if inner.handle.is_none() {
                if self.live_threads.load(Ordering::SeqCst) > MAX_STUCK_THREADS {
                    return Err(WorkerError::Saturated);
                }
                let generation = inner.next_generation;
                inner.next_generation += 1;
                inner.handle = Some(Handle {
                    generation,
                    sender: self.spawn()?,
                });
            }
            let handle = inner.handle.as_ref().ok_or(WorkerError::Disconnected)?;
            match handle.sender.send(job) {
                Ok(()) => return Ok(handle.generation),
                Err(mpsc::SendError(returned)) => {
                    job = returned;
                    inner.handle = None;
                }
            }
        }
        Err(WorkerError::Disconnected)
    }

    fn abandon(&self, generation: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            if inner
                .handle
                .as_ref()
                .is_some_and(|handle| handle.generation == generation)
            {
                // Dropping the sender lets the stuck thread exit once its call returns.
                inner.handle = None;
            }
        }
    }

    fn spawn(&self) -> Result<mpsc::Sender<Job>, WorkerError> {
        let (sender, receiver) = mpsc::channel::<Job>();
        let live_threads = Arc::clone(&self.live_threads);
        live_threads.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new()
            .name(format!("listrun-{}", self.name))
            .spawn(move || {
                let _apartment = apartment::enter();
                while let Ok(job) = receiver.recv() {
                    job();
                    apartment::pump_pending_messages();
                }
                live_threads.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.live_threads.fetch_sub(1, Ordering::SeqCst);
            return Err(WorkerError::Disconnected);
        }
        Ok(sender)
    }
}

#[cfg(windows)]
mod apartment {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };

    pub struct Apartment {
        initialized: bool,
    }

    pub fn enter() -> Apartment {
        // SAFETY: called once at the start of a thread this module owns.
        let result =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Apartment {
            initialized: result.is_ok(),
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.initialized {
                // SAFETY: balances the successful CoInitializeEx on the same thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    /// STA threads must service their queue so COM can deliver replies.
    pub fn pump_pending_messages() {
        let mut message = MSG::default();
        // SAFETY: standard non-blocking message pump on the current thread.
        unsafe {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

#[cfg(not(windows))]
mod apartment {
    pub struct Apartment;

    pub fn enter() -> Apartment {
        Apartment
    }

    pub fn pump_pending_messages() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn returns_values_computed_on_the_worker_thread() {
        let worker = StaWorker::new("test-values", Duration::from_secs(2));
        let caller = std::thread::current().id();
        let (value, worker_thread) = worker
            .call(|| (21 * 2, std::thread::current().id()))
            .unwrap();
        assert_eq!(value, 42);
        assert_ne!(worker_thread, caller);
        // Subsequent calls reuse the same apartment thread.
        let again = worker.call(|| std::thread::current().id()).unwrap();
        assert_eq!(again, worker_thread);
    }

    #[test]
    fn hung_call_times_out_and_the_worker_is_replaced() {
        let worker = StaWorker::new("test-timeout", Duration::from_millis(50));
        let (release, blocked) = mpsc::channel::<()>();
        let started = Instant::now();
        let error = worker
            .call(move || {
                let _ = blocked.recv_timeout(Duration::from_secs(5));
            })
            .unwrap_err();
        assert_eq!(error, WorkerError::Timeout);
        assert!(started.elapsed() < Duration::from_secs(1));
        // A fresh thread serves the next call while the old one is still stuck.
        assert_eq!(worker.call(|| 7).unwrap(), 7);
        assert_eq!(worker.live_threads(), 2);
        release.send(()).unwrap();
    }

    #[test]
    fn panicking_job_is_reported_and_the_worker_survives() {
        let worker = StaWorker::new("test-panic", Duration::from_secs(2));
        let error = worker
            .call(|| -> u8 { panic!("simulated COM failure") })
            .unwrap_err();
        assert_eq!(error, WorkerError::Panicked);
        assert_eq!(worker.call(|| "ok").unwrap(), "ok");
    }

    #[test]
    fn refuses_work_once_too_many_threads_are_hung() {
        let worker = StaWorker::new("test-saturated", Duration::from_millis(20));
        let (release, blocked) = mpsc::channel::<()>();
        let blocked = Arc::new(Mutex::new(blocked));
        let mut saw_saturation = false;
        for _ in 0..(MAX_STUCK_THREADS + 3) {
            let blocked = Arc::clone(&blocked);
            let result = worker.call(move || {
                if let Ok(receiver) = blocked.lock() {
                    let _ = receiver.recv_timeout(Duration::from_secs(5));
                }
            });
            if result == Err(WorkerError::Saturated) {
                saw_saturation = true;
                break;
            }
        }
        assert!(saw_saturation);
        drop(release);
    }
}
