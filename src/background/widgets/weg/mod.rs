pub mod cli;
pub mod handler;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
use self::windows as imp;

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use seelen_core::state::WegItemData;
use slu_ipc::{ServiceIpc, messages::SvcAction};

use crate::{
    cli::ServicePipe, error::Result, get_tokio_handle, platform::monitor::Monitor,
    state::FULL_STATE, widgets::manager::WIDGET_MANAGER,
};

static REHIDE_REQUESTED: AtomicBool = AtomicBool::new(false);
static TASKBAR_MONITOR_STOPPED: AtomicBool = AtomicBool::new(false);
const TASKBAR_CHECK_INTERVAL: Duration = Duration::from_millis(500);
const TASKBAR_VISIBILITY_CHECK_INTERVAL: Duration = Duration::from_secs(2);

pub struct SeelenWeg {}

impl SeelenWeg {
    #[allow(dead_code)]
    pub fn get_weg_size_on_monitor(monitor: &Monitor) -> Result<i32> {
        let state = FULL_STATE.load();
        let settings: &seelen_core::state::SeelenWegSettings = &state.settings.by_widget.weg;
        let total_size = (settings.total_size() as f64 * monitor.scale_factor()?) as i32;
        Ok(total_size)
    }

    // ====================
    // TASKBAR HIDDEN LOGIC
    // ====================
    //
    pub fn monitor_native_taskbar() {
        get_tokio_handle().spawn(async {
            let mut interval = tokio::time::interval(TASKBAR_CHECK_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut replaced = None;
            let mut logged_ipc_warning = false;
            let mut next_visibility_check = tokio::time::Instant::now();
            loop {
                interval.tick().await;
                if TASKBAR_MONITOR_STOPPED.load(Ordering::Acquire) {
                    return;
                }
                let rehide = REHIDE_REQUESTED.swap(false, Ordering::AcqRel);
                // A Dock may intentionally hide itself in fullscreen after taking over.
                let ready = WIDGET_MANAGER.docks_are_ready(replaced != Some(true));
                // A service restart or Explorer can leave the taskbar shown without a show event.
                let now = tokio::time::Instant::now();
                let taskbar_visible =
                    if ready && replaced == Some(true) && now >= next_visibility_check {
                        next_visibility_check = now + TASKBAR_VISIBILITY_CHECK_INTERVAL;
                        imp::has_visible_native_taskbar()
                    } else {
                        false
                    };
                let Some(action) =
                    native_taskbar_action(replaced, ready, rehide || taskbar_visible)
                else {
                    continue;
                };
                match ServiceIpc::send(action).await {
                    Ok(()) => {
                        replaced = Some(ready);
                        logged_ipc_warning = false;
                    }
                    Err(error) => {
                        if TASKBAR_MONITOR_STOPPED.load(Ordering::Acquire)
                            || !ServicePipe::is_running()
                        {
                            log::debug!(
                                "Skipping taskbar visibility update while service pipe is unavailable: {error}"
                            );
                        } else if !logged_ipc_warning {
                            log::warn!("Failed to update Windows taskbar visibility: {error}");
                            logged_ipc_warning = true;
                        } else {
                            log::debug!(
                                "Failed to update Windows taskbar visibility (repeated): {error}"
                            );
                        }
                    }
                }
            }
        });
    }

    pub fn stop_native_taskbar_monitor() -> Result<()> {
        TASKBAR_MONITOR_STOPPED.store(true, Ordering::Release);
        ServicePipe::request_sync(SvcAction::RestoreNativeTaskbar)
    }

    fn request_taskbar_rehide() {
        REHIDE_REQUESTED.store(true, Ordering::Release);
    }

    /// Apps pinned to the native taskbar of the OS, used to import them on the first run.
    pub fn native_pinned_apps() -> Result<Vec<WegItemData>> {
        imp::native_pinned_apps()
    }
}

fn native_taskbar_action(replaced: Option<bool>, ready: bool, rehide: bool) -> Option<SvcAction> {
    if ready && (replaced != Some(true) || rehide) {
        Some(SvcAction::HideNativeTaskbar)
    } else if !ready && replaced != Some(false) {
        Some(SvcAction::RestoreNativeTaskbar)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_and_dock_failure_restore_the_native_taskbar() {
        for previous in [None, Some(true)] {
            assert!(matches!(
                native_taskbar_action(previous, false, true),
                Some(SvcAction::RestoreNativeTaskbar)
            ));
        }
        assert!(native_taskbar_action(Some(false), false, true).is_none());
    }

    #[test]
    fn readiness_and_explorer_reshow_can_hide_the_native_taskbar() {
        for (previous, rehide) in [(Some(false), false), (Some(true), true)] {
            assert!(matches!(
                native_taskbar_action(previous, true, rehide),
                Some(SvcAction::HideNativeTaskbar)
            ));
        }
        assert!(native_taskbar_action(Some(true), true, false).is_none());
    }
}
