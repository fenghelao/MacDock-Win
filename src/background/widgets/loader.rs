use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
    },
    time::Duration,
};

use seelen_core::{
    state::{Widget, WidgetInstanceMode, WidgetStatus},
    system_state::WindowHandle,
};
use tauri::Listener;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use uuid::Uuid;

use crate::{
    app::get_app_handle,
    get_tokio_handle,
    resources::RESOURCES,
    state::FULL_STATE,
    system_modules::monitors::MonitorManager,
    utils::lock_free::SyncHashMap,
    widgets::{
        WidgetWebviewLabel,
        manager::{GAME_MODE_ACTIVE, WIDGET_MANAGER},
        notify_widget_statuses_change,
        webview::{self, WidgetWebview},
    },
};

pub enum PodSource {
    Static,
    Runtime,
}

const LIVENESS_PROVE_INTERVAL: Duration = Duration::from_secs(10);
const LIVENESS_PROVE_WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const LIVENESS_PROVE_MAX_RETRIES: u8 = 5;
// Grace period after pod creation or session resume to let the webview finish initializing.
const LIVENESS_RELOAD_GRACE_PERIOD: Duration = Duration::from_secs(12);
// Widgets sit occluded/background almost all the time, so the OS never signals real
// memory pressure to their renderer and the JS heap balloons unchecked. Simulating it
// periodically forces WebView2 to actually release freed pages back to the OS.
const MEMORY_PRESSURE_INTERVAL: Duration = Duration::from_secs(180);

static NEXT_POD_ID: AtomicU64 = AtomicU64::new(1);

pub struct WidgetDeployment {
    pub definition: Arc<Widget>,
    pub pods: SyncHashMap<WidgetWebviewLabel, WidgetPod>,
    liveness_failures: Arc<SyncHashMap<WidgetWebviewLabel, u8>>,
}

impl WidgetDeployment {
    pub fn new(definition: Arc<Widget>) -> Self {
        log::trace!("Registering widget: {}", definition.id);
        Self {
            definition,
            pods: SyncHashMap::new(),
            liveness_failures: Arc::new(SyncHashMap::new()),
        }
    }

    /// Will revaluate all widget instances and remove or add them based on current user settings
    pub fn reconcile(&self) {
        let mut evicted = Vec::new();
        match self.definition.instances {
            WidgetInstanceMode::Single => {
                if self.pods.is_empty() {
                    let label = WidgetWebviewLabel::new(&self.definition.id, None, None);
                    let instance = WidgetPod::create(label, None, PodSource::Static);
                    self.pods.upsert(instance.label.clone(), instance);
                }
            }
            WidgetInstanceMode::Multiple => {
                let nil_id = Uuid::nil();
                if !self.definition.lazy && self.pods.is_empty() {
                    let label = WidgetWebviewLabel::new(&self.definition.id, None, Some(&nil_id));
                    let instance = WidgetPod::create(label, None, PodSource::Static);
                    self.pods.upsert(instance.label.clone(), instance);
                }

                let replicas_ids = FULL_STATE
                    .load()
                    .get_widget_instances_ids(&self.definition.id);

                // Remove deleted static instances outside the lock; runtime pods are never evicted.
                self.pods.with_lock(|pods| {
                    let to_remove: Vec<WidgetWebviewLabel> = pods
                        .iter()
                        .filter(|(label, pod)| {
                            if matches!(pod.source, PodSource::Runtime) {
                                return false;
                            }
                            let instance_id = label.instance_id.expect("Missing instance id");
                            instance_id != nil_id && !replicas_ids.contains(&instance_id)
                        })
                        .map(|(label, _)| label.clone())
                        .collect();
                    for label in to_remove {
                        if let Some(pod) = pods.remove(&label) {
                            evicted.push(pod);
                        }
                    }
                });

                // Add new instances
                for replica_id in replicas_ids {
                    if !self
                        .pods
                        .any(|(label, _)| label.instance_id == Some(replica_id))
                    {
                        let label =
                            WidgetWebviewLabel::new(&self.definition.id, None, Some(&replica_id));
                        let instance = WidgetPod::create(label, None, PodSource::Static);
                        self.pods.upsert(instance.label.clone(), instance);
                    }
                }
            }
            WidgetInstanceMode::ReplicaByMonitor => {
                let configs = FULL_STATE.load();
                let connected_ids = MonitorManager::instance().get_cached_ids();

                // Remove disabled or disconnected instances outside the lock.
                self.pods.with_lock(|pods| {
                    let to_remove: Vec<WidgetWebviewLabel> = pods
                        .keys()
                        .filter(|label| {
                            let monitor_id = label.monitor_id.as_ref().expect("Missing monitor id");
                            !connected_ids.contains(monitor_id)
                                || !configs
                                    .is_widget_enable_on_monitor(&self.definition.id, monitor_id)
                        })
                        .cloned()
                        .collect();
                    for label in to_remove {
                        if let Some(pod) = pods.remove(&label) {
                            evicted.push(pod);
                        }
                    }
                });

                // Add new/enabled instances
                for monitor_id in connected_ids {
                    if self
                        .pods
                        .any(|(label, _)| label.monitor_id.as_ref() == Some(&monitor_id))
                    {
                        continue;
                    }

                    if !configs.is_widget_enable_on_monitor(&self.definition.id, &monitor_id) {
                        continue;
                    }

                    let label =
                        WidgetWebviewLabel::new(&self.definition.id, Some(&monitor_id), None);
                    let instance = WidgetPod::create(label, None, PodSource::Static);
                    self.pods.upsert(instance.label.clone(), instance);
                }
            }
        }
        drop(evicted);
    }

    pub fn start_all_webviews(&self) {
        self.start_pending_pods(None);
    }

    pub fn start_webview(&self, label: &WidgetWebviewLabel) {
        self.start_pending_pods(Some(label));
    }

    fn start_pending_pods(&self, target: Option<&WidgetWebviewLabel>) {
        let mut pending = Vec::new();
        self.pods.with_lock(|pods| {
            for pod in pods.values_mut() {
                if let Some(wanted) = target
                    && &pod.label != wanted
                {
                    continue;
                }
                if pod.status() == &WidgetStatus::Pending {
                    pod.set_status(WidgetStatus::Creating);
                    pending.push((pod.pod_id, pod.label.clone(), pod.owner_hwnd));
                }
            }
        });

        for (pod_id, label, owner_hwnd) in pending {
            let result = WidgetWebview::create(&self.definition, &label, owner_hwnd);
            let stale_window = self.pods.with_lock(|pods| match pods.get_mut(&label) {
                Some(pod) if pod.pod_id == pod_id && pod.status() == &WidgetStatus::Creating => {
                    match result {
                        Ok(window) => {
                            pod.attach_created_window(
                                window,
                                &self.definition,
                                &self.liveness_failures,
                            );
                            None
                        }
                        Err(err) => {
                            log::error!("Failed to create webview: {err}");
                            pod.set_status(WidgetStatus::CrashedOnCreation);
                            None
                        }
                    }
                }
                _ => result.ok(),
            });
            drop(stale_window);
        }
    }

    pub fn create_runtime_instance(&self, instance_id: &Uuid, owner_hwnd: Option<WindowHandle>) {
        let label = WidgetWebviewLabel::new(&self.definition.id, None, Some(instance_id));
        let instance = WidgetPod::create(label, owner_hwnd, PodSource::Runtime);
        self.pods.upsert(instance.label.clone(), instance);
    }

    pub fn kill_pod_if_id(&self, label: &WidgetWebviewLabel, pod_id: u64) {
        let removed = self.pods.with_lock(|pods| {
            if pods.get(label).is_some_and(|pod| pod.pod_id == pod_id) {
                pods.remove(label)
            } else {
                None
            }
        });
        drop(removed);
    }
}

pub struct WidgetPod {
    pod_id: u64,
    pub label: WidgetWebviewLabel,
    pub source: PodSource,

    window: Option<WidgetWebview>,
    _status: WidgetStatus,
    owner_hwnd: Option<WindowHandle>,

    live: Arc<tokio::sync::Notify>,
    liveness_prove_handle: Option<tokio::task::JoinHandle<()>>,
    memory_pressure_handle: Option<tokio::task::JoinHandle<()>>,
    retries: Arc<AtomicU8>,
}

impl WidgetPod {
    fn create(
        label: WidgetWebviewLabel,
        owner_hwnd: Option<WindowHandle>,
        source: PodSource,
    ) -> Self {
        Self {
            pod_id: NEXT_POD_ID.fetch_add(1, Ordering::Relaxed),
            label,
            source,
            window: None,
            _status: WidgetStatus::Pending,
            owner_hwnd,
            live: Arc::new(tokio::sync::Notify::new()),
            liveness_prove_handle: None,
            memory_pressure_handle: None,
            retries: Arc::new(AtomicU8::new(0)),
        }
    }

    pub fn status(&self) -> &WidgetStatus {
        &self._status
    }

    pub fn hwnd(&self) -> Option<WindowHandle> {
        webview::native_window(&self.window.as_ref()?.0)
            .ok()
            .map(|window| window.handle())
    }

    pub fn set_status(&mut self, status: WidgetStatus) {
        log::trace!(target: &self.label.decoded, "status changed to: {status:?}");
        self._status = status;
        notify_widget_statuses_change();
    }

    pub fn is_ready(&self) -> bool {
        self.window.is_some() && self.status() == &WidgetStatus::Ready
    }

    pub fn dock_is_ready(&self, require_visible: bool) -> bool {
        self.is_ready()
            && self.retries.load(Ordering::Acquire) <= LIVENESS_PROVE_MAX_RETRIES
            && self
                .window
                .as_ref()
                .and_then(|window| webview::native_window(&window.0).ok())
                .is_some_and(|window| {
                    window.is_window() && (!require_visible || window.is_visible())
                })
    }

    fn attach_created_window(
        &mut self,
        window: WidgetWebview,
        definition: &Widget,
        liveness_failures: &Arc<SyncHashMap<WidgetWebviewLabel, u8>>,
    ) {
        self.set_status(WidgetStatus::Mounting);

        let label = self.label.clone();
        let pod_id = self.pod_id;
        window.0.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::ScaleFactorChanged { .. })
                && label.monitor_id.is_some()
            {
                MonitorManager::request_refresh();
            }
            if let tauri::WindowEvent::Destroyed = event {
                // Defer window creation off the UI message-loop thread.
                // Calling start_all_webviews() (→ WidgetWebview::create → builder.build)
                // synchronously here triggers a re-entrant ZwUserDestroyWindow while the
                // message pump is still inside the destruction handler, which causes the
                // APPLICATION_HANG_ENDTASK_HungThreadIsIdle crash.
                let label = label.clone();
                std::thread::spawn(move || {
                    if let Some(deploy) = WIDGET_MANAGER.deployment(&label.widget_id) {
                        deploy.kill_pod_if_id(&label, pod_id);
                        deploy.reconcile();
                        // suspend_all() destroys every widget when game mode starts; respawning
                        // here would bring them back on top of the game. resume_all() starts
                        // them again once game mode ends.
                        if !deploy.definition.lazy && !GAME_MODE_ACTIVE.load(Ordering::Acquire) {
                            deploy.start_all_webviews();
                        }
                    }
                });
            }
        });

        if definition.debug {
            window.0.open_devtools();
        }

        self.window = Some(window);
        notify_widget_statuses_change();
        self.start_liveness_prove(Arc::clone(liveness_failures));
        self.start_memory_pressure_simulation();
    }

    fn start_memory_pressure_simulation(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let webview = window.handle();

        let handle = get_tokio_handle().spawn(async move {
            loop {
                tokio::time::sleep(MEMORY_PRESSURE_INTERVAL).await;
                if crate::platform::session::is_interactive() {
                    webview::simulate_memory_pressure(&webview);
                }
            }
        });

        self.memory_pressure_handle = Some(handle);
    }

    fn start_liveness_prove(&mut self, failures_map: Arc<SyncHashMap<WidgetWebviewLabel, u8>>) {
        let Some(window) = &self.window else {
            return;
        };
        let live_listener = self.live.clone();
        window.0.listen("internal::liveness-pong", move |_event| {
            live_listener.notify_waiters();
        });

        let live = self.live.clone();
        let webview = window.handle();
        let label = self.label.clone();
        let retries = self.retries.clone();

        let handle = get_tokio_handle().spawn(async move {
            let app = get_app_handle();
            let mut was_suspended = false;

            // Allow newly created webviews to finish loading before probing.
            tokio::time::sleep(LIVENESS_RELOAD_GRACE_PERIOD).await;

            loop {
                tokio::time::sleep(LIVENESS_PROVE_INTERVAL).await;
                if !crate::platform::session::is_interactive() {
                    was_suspended = true;
                    continue;
                }

                // After session resume, reset state and wait for webview to settle.
                if was_suspended {
                    was_suspended = false;
                    failures_map.remove(&label);
                    retries.store(0, Ordering::Release);
                    tokio::time::sleep(LIVENESS_RELOAD_GRACE_PERIOD).await;
                    continue;
                }

                let _ = webview.eval("window.__SEELEN_LIVENESS_PING__?.()");

                tokio::select! {
                    _ = live.notified() => {
                        // Widget is healthy: reset consecutive failure counter.
                        failures_map.remove(&label);
                        retries.store(0, Ordering::Release);
                    }
                    _ = tokio::time::sleep(LIVENESS_PROVE_WAIT_TIMEOUT) => {
                        if !crate::platform::session::is_interactive() {
                            was_suspended = true;
                            continue;
                        }

                        let attempt = failures_map.get_or_default(label.clone(), |count| {
                            let prev = *count;
                            *count = count.saturating_add(1);
                            prev
                        });
                        retries.store(attempt + 1, Ordering::Release);

                        if attempt < LIVENESS_PROVE_MAX_RETRIES {
                            log::warn!(
                                "Liveness prove failed for {label} (attempt {}/{LIVENESS_PROVE_MAX_RETRIES}), recreating webview.",
                                attempt + 1
                            );
                            // Destroying triggers WindowEvent::Destroyed which cleanly clears
                            // Tauri EventManager listeners and respawns non-lazy pods.
                            let _ = webview.destroy();
                            break;
                        } else {
                            log::error!(
                                "Liveness prove failed for {label} too many times, giving up."
                            );
                            let lang = rust_i18n::locale();
                            let widget_name = RESOURCES
                                .widgets
                                .read_async(&label.widget_id, |_, w| {
                                    w.metadata.display_name.get(&lang).to_string()
                                })
                                .await
                                .unwrap_or_else(|| label.widget_id.to_string());
                            app.dialog()
                                .message(t!("widget_liveness.failed_description", widget_name = widget_name))
                                .title(t!("widget_liveness.failed_title"))
                                .kind(MessageDialogKind::Error)
                                .buttons(MessageDialogButtons::Ok)
                                .show(|_| {});
                            break;
                        }
                    }
                }
            }
        });

        self.liveness_prove_handle = Some(handle);
    }
}

impl Drop for WidgetPod {
    fn drop(&mut self) {
        log::trace!(target: &self.label.decoded, "dropped");
        if let Some(handle) = self.liveness_prove_handle.take() {
            handle.abort();
        }
        if let Some(handle) = self.memory_pressure_handle.take() {
            handle.abort();
        }
    }
}
