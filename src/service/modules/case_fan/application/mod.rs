#[cfg(windows)]
mod pawnio;
#[cfg(windows)]
mod windows;

use std::{
    sync::{Arc, OnceLock},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use parking_lot::{Condvar, Mutex};
use seelen_core::system_state::CaseFanStatus;

use crate::error::Result;

use super::domain::CaseFanSystem;

#[cfg(windows)]
type Platform = windows::WindowsCaseFan;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(18);
static MANAGER: OnceLock<CaseFanManager> = OnceLock::new();

pub struct CaseFanManager {
    platform: Arc<Platform>,
    state: Arc<SharedState>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl CaseFanManager {
    pub fn instance() -> &'static Self {
        MANAGER.get_or_init(|| {
            let mut manager = CaseFanManager::create();
            if let Err(error) = manager.init() {
                log::warn!("Case fan control unavailable: {error}");
                manager.state.data.lock().status.error = Some(error.to_string());
            }
            manager
        })
    }

    fn create() -> Self {
        Self {
            platform: Arc::new(Platform::create()),
            state: Arc::new(SharedState::default()),
            worker: Mutex::new(None),
        }
    }

    fn init(&mut self) -> Result<()> {
        let platform =
            Arc::get_mut(&mut self.platform).expect("platform is initialized before sharing");
        if !platform.init()? {
            return Ok(());
        }
        let enabled = platform.load_enabled()?;
        {
            let mut state = self.state.data.lock();
            state.status.available = true;
            state.status.enabled = enabled;
        }
        let state = Arc::clone(&self.state);
        let platform = Arc::clone(&self.platform);
        let worker = thread::Builder::new()
            .name("case-fan".into())
            .spawn(move || run_worker(&platform, &state));
        match worker {
            Ok(worker) => *self.worker.get_mut() = Some(worker),
            Err(error) => {
                self.state.data.lock().status.available = false;
                return Err(error.into());
            }
        }
        Ok(())
    }

    pub fn status(&self) -> CaseFanStatus {
        self.state.data.lock().status.clone()
    }

    pub fn set_enabled(&self, enabled: bool) -> Result<()> {
        let mut state = self.state.data.lock();
        if state.stopping {
            return Err("The desktop service is stopping".into());
        }
        if enabled && !state.status.available {
            return Err("Automatic case fan control is unavailable on this computer".into());
        }
        if state.status.enabled != enabled {
            self.platform.store_enabled(enabled)?;
            state.status.enabled = enabled;
            state.status.error = None;
            state.revision = state.revision.wrapping_add(1);
            self.state.changed.notify_one();
            log::info!("Case fan automatic control preference set to {enabled}");
        }
        Ok(())
    }

    pub fn stop() {
        let Some(manager) = MANAGER.get() else {
            return;
        };
        manager.state.data.lock().stopping = true;
        manager.state.changed.notify_one();
        let worker = manager.worker.lock().take();
        if let Some(worker) = worker {
            let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(50));
            }
            if !worker.is_finished() {
                log::warn!(
                    "Case fan controller did not stop in time; firmware restoration is unconfirmed"
                );
            } else if worker.join().is_err() {
                log::error!("Case fan controller thread stopped unexpectedly");
            }
        }
    }
}

#[derive(Default)]
struct SharedState {
    data: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    status: CaseFanStatus,
    revision: u64,
    stopping: bool,
}

fn run_worker(platform: &Platform, shared: &SharedState) {
    let mut previous_revision = None;
    loop {
        let revision = {
            let mut state = shared.data.lock();
            while !(state.stopping
                || state.status.enabled && Some(state.revision) != previous_revision)
            {
                shared.changed.wait(&mut state);
            }
            if state.stopping {
                break;
            }
            state.revision
        };
        previous_revision = Some(revision);

        let mut failsafe = None;
        let result = platform.run(
            || {
                let state = shared.data.lock();
                state.stopping || state.revision != revision
            },
            |sample| {
                let mut state = shared.data.lock();
                if !state.status.running {
                    log::info!(
                        "Case fan automatic control started: temperature={:?} °C, speed={:?} RPM, duty={:?}% (target {}%)",
                        sample.temperature_c,
                        sample.rpm,
                        sample.measured_duty_percent,
                        sample.target_duty_percent,
                    );
                }
                if sample.failsafe != failsafe {
                    if let Some(reason) = sample.failsafe {
                        log::warn!("Case fan failsafe requested full duty: {reason}");
                    } else {
                        log::info!("Case fan resumed temperature-based control");
                    }
                    failsafe = sample.failsafe;
                }
                state.status.running = true;
                state.status.temperature_c = sample.temperature_c;
                state.status.rpm = sample.rpm;
                state.status.duty_percent = sample.measured_duty_percent;
                state.status.error = sample.failsafe.map(str::to_owned);
            },
        );

        let mut state = shared.data.lock();
        if let Err(error) = &result {
            log::error!("Case fan automatic control stopped: {error}");
        } else if state.status.running {
            log::info!("Case fan automatic control stopped and firmware control restored");
        }
        state.status.running = false;
        state.status.temperature_c = None;
        state.status.rpm = None;
        state.status.duty_percent = None;
        state.status.error = result.err();
    }
}
