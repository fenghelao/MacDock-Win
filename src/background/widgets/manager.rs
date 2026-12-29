use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicBool, Ordering},
};

use seelen_core::{
    resource::WidgetId,
    state::{WidgetLoader, WidgetStatus},
    system_state::PowerMode,
};

use crate::{
    error::{Result, ResultLogExt},
    resources::RESOURCES,
    state::FULL_STATE,
    system_modules::{
        monitors::{MonitorManager, MonitorManagerEvent},
        power::{PowerEvent, PowerManager},
    },
    utils::lock_free::SyncHashMap,
    widgets::{WidgetWebviewLabel, loader::WidgetDeployment},
};

pub static WIDGET_MANAGER: LazyLock<WidgetManager> = LazyLock::new(WidgetManager::create);
pub static GAME_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static RECONCILE_PENDING: AtomicBool = AtomicBool::new(false);
static RECONCILE_RUNNING: AtomicBool = AtomicBool::new(false);

pub struct WidgetManager {
    /// group of widgets instances by widget resource id
    pub deployments: SyncHashMap<WidgetId, Arc<WidgetDeployment>>,
}

impl WidgetManager {
    fn create() -> Self {
        let sub_id = MonitorManager::subscribe(|event| {
            if event == MonitorManagerEvent::ViewsChanged {
                crate::widgets::weg::SeelenWeg::request_taskbar_rehide();
                WIDGET_MANAGER.request_reconcile();
                crate::platform::window::Window::constrain_all_windows_to_work_area(
                    crate::platform::window::WorkAreaConstrainMode::FitWorkArea {
                        expand_maximized: true,
                    },
                );
            }
        });
        MonitorManager::set_event_handler_priority(&sub_id, 1);

        PowerManager::subscribe(|event| {
            if let PowerEvent::ModeChanged { mode } = event
                && FULL_STATE.load().settings.suspend_on_game_mode
            {
                match mode {
                    PowerMode::GameMode => WIDGET_MANAGER.suspend_all(),
                    _ => WIDGET_MANAGER.resume_all().log_error(),
                }
            }
        });
        // events are only emitted once the manager exists
        PowerManager::instance();

        Self {
            deployments: SyncHashMap::new(),
        }
    }

    pub fn deployment(&self, id: &WidgetId) -> Option<Arc<WidgetDeployment>> {
        self.deployments.get(id, |deploy| Arc::clone(deploy))
    }

    pub fn all_deployments(&self) -> Vec<Arc<WidgetDeployment>> {
        self.deployments.values()
    }

    pub fn is_ready(&self, label: &WidgetWebviewLabel) -> bool {
        self.deployment(&label.widget_id)
            .is_some_and(|deploy| deploy.pods.any(|(key, pod)| key == label && pod.is_ready()))
    }

    pub fn docks_are_ready(&self, require_visible: bool) -> bool {
        if GAME_MODE_ACTIVE.load(Ordering::Acquire) {
            return false;
        }
        let state = FULL_STATE.load();
        if !state.is_weg_enabled() {
            return false;
        }
        let connected = MonitorManager::instance().get_cached_ids();
        if connected.is_empty() {
            return false;
        }
        let widget_id = WidgetId::known_weg();
        self.deployment(&widget_id).is_some_and(|deployment| {
            connected.iter().all(|monitor_id| {
                state.is_widget_enable_on_monitor(&widget_id, monitor_id)
                    && deployment.pods.any(|(label, pod)| {
                        label.monitor_id.as_ref() == Some(monitor_id)
                            && pod.dock_is_ready(require_visible)
                    })
            })
        })
    }

    pub fn set_status(&self, label: &WidgetWebviewLabel, status: WidgetStatus) {
        if let Some(deploy) = self.deployment(&label.widget_id) {
            deploy.pods.get(label, |instance| {
                instance.set_status(status);
            });
        }
    }

    pub fn suspend_all(&self) {
        GAME_MODE_ACTIVE.store(true, Ordering::Release);
        for deploy in self.all_deployments() {
            let pods = deploy.pods.take();
            drop(pods);
        }
    }

    pub fn resume_all(&self) -> Result<()> {
        GAME_MODE_ACTIVE.store(false, Ordering::Release);
        self.reconcile()
    }

    pub fn request_reconcile(&self) {
        self.reconcile().log_error();
    }

    pub fn reconcile(&self) -> Result<()> {
        // remove deleted resources (drop removed deployments outside the map lock)
        let mut removed = Vec::new();
        self.deployments.with_lock(|map| {
            let to_remove: Vec<WidgetId> = map
                .keys()
                .filter(|key| !RESOURCES.widgets.contains_sync(*key))
                .cloned()
                .collect();
            for key in to_remove {
                if let Some(deploy) = map.remove(&key) {
                    removed.push(deploy);
                }
            }
        });

        let mut filtered = Vec::new();
        RESOURCES.widgets.iter_sync(|k, w| {
            if w.loader != WidgetLoader::Legacy {
                filtered.push((k.clone(), w.clone()));
            }
            true
        });

        let state = FULL_STATE.load();
        for (id, widget) in filtered {
            if !state.is_widget_enabled(&id) {
                if let Some(deploy) = self.deployments.remove(&id) {
                    removed.push(deploy);
                }
                continue;
            }

            if !self.deployments.contains_key(&id) {
                self.deployments
                    .upsert(id.clone(), Arc::new(WidgetDeployment::new(widget)));
            }
        }
        drop(removed);

        Self::spawn_reconcile_worker();
        Ok(())
    }

    fn spawn_reconcile_worker() {
        RECONCILE_PENDING.store(true, Ordering::Release);
        if RECONCILE_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        std::thread::spawn(|| {
            fn reconcile_deployment(deployment: &WidgetDeployment) {
                deployment.reconcile();
                if !deployment.definition.lazy && !GAME_MODE_ACTIVE.load(Ordering::Acquire) {
                    deployment.start_all_webviews();
                }
            }

            loop {
                while RECONCILE_PENDING.swap(false, Ordering::AcqRel) {
                    let priority_ids = [
                        WidgetId::known_wall(),
                        WidgetId::known_toolbar(),
                        WidgetId::known_weg(),
                    ];

                    // More visual widgets load first
                    for priority in &priority_ids {
                        if let Some(deployment) = WIDGET_MANAGER.deployment(priority) {
                            reconcile_deployment(&deployment);
                        }
                    }

                    // All other widgets, with zero lock held on WIDGET_MANAGER.deployments
                    for deployment in WIDGET_MANAGER.all_deployments() {
                        if !priority_ids.contains(&deployment.definition.id) {
                            reconcile_deployment(&deployment);
                        }
                    }
                }

                RECONCILE_RUNNING.store(false, Ordering::Release);
                if !RECONCILE_PENDING.load(Ordering::Acquire) {
                    break;
                }
                if RECONCILE_RUNNING
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    break;
                }
            }
        });
    }
}
