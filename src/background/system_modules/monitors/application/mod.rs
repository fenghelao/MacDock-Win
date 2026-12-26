#[cfg(windows)]
mod windows;

use std::{
    sync::{
        LazyLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use seelen_core::system_state::{MonitorId, PhysicalMonitor};
use slu_utils::{Debounce, debounce};

use crate::{
    error::{Result, ResultLogExt},
    event_manager,
    platform::session,
    system_modules::system_settings::{SystemSettings, SystemSettingsEvent},
    utils::lock_free::SyncVec,
};

use super::domain::{MonitorManagerEvent, MonitorsSysEvent, MonitorsSystem};

#[cfg(windows)]
type Platform = windows::WindowsMonitors;

/// Bursts of display notifications are coalesced by this delay before diffing the state.
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(400);
static RECONCILE_AFTER_RESUME: AtomicBool = AtomicBool::new(false);

pub struct MonitorManager {
    platform: Platform,
    /// Stable ids of the active views, used to report views added/removed.
    view_ids: SyncVec<MonitorId>,
    /// Last known monitors, used to report changes that keep the same views.
    monitors: SyncVec<PhysicalMonitor>,
}

event_manager!(MonitorManager, MonitorManagerEvent);

impl MonitorManager {
    pub fn instance() -> &'static Self {
        static MANAGER: LazyLock<MonitorManager> = LazyLock::new(|| {
            let mut m = MonitorManager::create();
            m.init();
            m
        });
        &MANAGER
    }

    fn create() -> Self {
        Self {
            platform: Platform::create(),
            view_ids: SyncVec::new(),
            monitors: SyncVec::new(),
        }
    }

    /// The monitors don't depend on the display listeners, so they are loaded first: a failing
    /// registration must not leave the monitor data (used to deploy the widgets) empty.
    fn init(&mut self) {
        let monitors = self.platform.physical_monitors();

        // the scale is part of the monitor data
        SystemSettings::subscribe(|event| {
            if event == SystemSettingsEvent::TextScaleChanged {
                log::debug!("Text scale changed, refreshing monitors");
                Self::request_refresh();
            }
        });

        self.platform
            .init(|_event: MonitorsSysEvent| {
                Self::request_refresh();
            })
            .log_error();
        self.view_ids.replace(view_ids_for_layout(
            self.platform.active_view_ids().ok(),
            &monitors,
        ));
        self.monitors.replace(monitors);
    }

    /// Session recovery must reconcile widgets even if the monitor cache is already up to date.
    pub(crate) fn request_refresh_after_resume() {
        RECONCILE_AFTER_RESUME.store(true, Ordering::Release);
        Self::request_refresh();
    }

    /// Coalesces bursts of display notifications before publishing the current layout.
    pub(crate) fn request_refresh() {
        static DEBOUNCER: LazyLock<Debounce<()>> = LazyLock::new(|| {
            debounce(
                |_| {
                    if !session::is_interactive() {
                        return;
                    }
                    let reconcile_after_resume =
                        RECONCILE_AFTER_RESUME.swap(false, Ordering::AcqRel);
                    match MonitorManager::instance().refresh() {
                        Ok(changed) => {
                            if changed || reconcile_after_resume {
                                MonitorManager::send(MonitorManagerEvent::ViewsChanged);
                            } else {
                                log::trace!("Display state refresh requested but nothing changed");
                            }
                        }
                        Err(e) => {
                            if reconcile_after_resume {
                                RECONCILE_AFTER_RESUME.store(true, Ordering::Release);
                            }
                            log::warn!("Failed to check for display changes: {e}");
                        }
                    }
                },
                REFRESH_DEBOUNCE,
            )
        });
        DEBOUNCER.call(());
    }

    /// Diffs the current state against the last known one, sending `ViewAdded`/`ViewRemoved`
    /// for any real differences. Returns whether anything actually changed.
    fn refresh(&self) -> Result<bool> {
        let views = self.platform.active_view_ids().ok();
        if let Some(ids) = views.as_ref().filter(|ids| !ids.is_empty()) {
            self.platform.wait_until_settled(ids.len());
        }
        let monitors = self.platform.physical_monitors();
        if monitors.is_empty() {
            return Err("Display layout is temporarily unavailable".into());
        }
        let current_ids = view_ids_for_layout(views, &monitors);
        let old_ids = self.view_ids.to_vec();
        let geometry_changed = self.monitors.to_vec() != monitors;

        // Widget creation can start as soon as ViewAdded is published.
        self.monitors.replace(monitors);
        self.view_ids.replace(current_ids.clone());

        let mut changed = geometry_changed;
        for id in current_ids.iter().filter(|id| !old_ids.contains(id)) {
            changed = true;
            Self::send(MonitorManagerEvent::ViewAdded { id: id.clone() });
        }
        for id in old_ids.into_iter().filter(|id| !current_ids.contains(id)) {
            changed = true;
            Self::send(MonitorManagerEvent::ViewRemoved { id });
        }

        Ok(changed)
    }

    pub fn get_cached_ids(&self) -> Vec<MonitorId> {
        self.view_ids.to_vec()
    }

    pub fn get_cached_data(&self) -> Vec<PhysicalMonitor> {
        self.monitors.to_vec()
    }

    pub fn set_hdr(&self, id: &MonitorId, enabled: bool) -> Result<()> {
        self.platform.set_hdr(id, enabled)
    }
}

fn view_ids_for_layout(
    views: Option<Vec<MonitorId>>,
    monitors: &[PhysicalMonitor],
) -> Vec<MonitorId> {
    views
        .filter(|ids| {
            ids.len() == monitors.len()
                && ids
                    .iter()
                    .all(|id| monitors.iter().any(|monitor| &monitor.id == id))
        })
        .unwrap_or_else(|| monitors.iter().map(|monitor| monitor.id.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use seelen_core::Rect;

    fn monitor(id: &str, resolution: (i32, i32), scale_factor: f64) -> PhysicalMonitor {
        PhysicalMonitor {
            id: MonitorId(id.into()),
            name: id.into(),
            rect: Rect {
                left: 0,
                top: 0,
                right: resolution.0,
                bottom: resolution.1,
            },
            scale_factor,
            is_primary: true,
            hdr: None,
            brightness: None,
        }
    }

    #[test]
    fn uses_current_layout_when_winrt_still_reports_the_remote_display() {
        let physical = monitor("X27U20", (3840, 2160), 1.5);
        let old_view = MonitorId("remote".into());
        let views = view_ids_for_layout(Some(vec![old_view]), std::slice::from_ref(&physical));
        assert_eq!(views, vec![physical.id]);
    }

    #[test]
    fn retains_current_views_when_their_order_differs_from_the_layout() {
        let first = monitor("first", (1920, 1080), 1.0);
        let second = monitor("second", (3840, 2160), 1.5);
        let expected = vec![second.id.clone(), first.id.clone()];
        assert_eq!(
            view_ids_for_layout(Some(expected.clone()), &[first, second]),
            expected
        );
    }
}
