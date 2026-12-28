//! Wires the M4 services into the Tauri app: the real [`Backend`], hotkey
//! actions on a background thread (the UI thread never waits on COM or
//! another process), and presentation of outcomes — the recent-folder list in
//! the existing search window, the M4.1/M4.2 filter popup, and notices in a small
//! non-activating toast. The optional M4.3 type-to-filter trigger opens the
//! same popup with the typed key as its seed; the optional M4.4 double Ctrl
//! runs the quick switch. Both ride on the one keyboard hook.

use crate::actions::{builtin::LaunchAction, Action};
use crate::compat::{CompatStatus, CompatStore, Rule};
use crate::config::{AppPaths, IntegrationSettings};
use crate::db::RecentFolder;
use crate::explorer_filter::{
    usage_map, ActivateMode, Begin, ExplorerFilter, Failure, FilterBackend, Notice, SessionInfo,
    Trigger,
};
use crate::filter_engine::{Filtered, Ticket, UsageMap};
use crate::popup::{self, Rect};
use crate::quick_switch::{Backend, Outcome, QuickSwitch};
use crate::search::{SearchResult, SqliteSearchProvider};
use crate::shell_explorer::{ExplorerError, ExplorerService, FolderView};
use crate::trigger::typed::{self, HookEvent, HookStatus, KeyboardHook, TypedKey, BACKSPACE};
use crate::trigger::HotkeyAction;
use crate::uia_dialog::{
    DialogError, DialogItems, DialogLocation, DialogReader, DialogService, DialogTarget, DiskEntry,
    FocusProbe, ProbeReport, SubmitMode, Submitted,
};
use crate::win_context::{ContextStatus, ForegroundContext, WinContextService, WindowKind};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub const EVENT_RECENT: &str = "quick-switch:recent";
pub const EVENT_NOTICE: &str = "quick-switch:notice";
/// A filter session starts (payload: [`SessionInfo`], still loading).
pub const EVENT_FILTER_OPEN: &str = "explorer-filter:open";
/// The session's folder was read (payload: [`SessionInfo`]).
pub const EVENT_FILTER_SESSION: &str = "explorer-filter:session";
pub const EVENT_FILTER_RESULTS: &str = "explorer-filter:results";
/// M4.3: keys typed into the target before the popup had the focus
/// (payload: [`SeedPayload`]).
pub const EVENT_FILTER_SEED: &str = "explorer-filter:seed";
pub const TOAST_LABEL: &str = "toast";
pub const POPUP_LABEL: &str = "popup";
const TOAST_SIZE: (f64, f64) = (380.0, 64.0);
const TOAST_DURATION: Duration = Duration::from_millis(3500);
/// Focus changes right after showing the popup belong to the show itself;
/// a hotkey auto-repeat inside this window must not close it again.
const POPUP_SETTLE: Duration = Duration::from_millis(250);

/// Real OS services behind the quick-switch engine.
pub struct SystemBackend {
    context: Arc<WinContextService>,
    compat: Arc<CompatStore>,
    explorer: ExplorerService,
    dialogs: DialogService,
    database: Arc<Mutex<rusqlite::Connection>>,
    reader: Arc<Mutex<rusqlite::Connection>>,
}

impl Backend for SystemBackend {
    fn foreground(&self) -> Option<ForegroundContext> {
        self.context.foreground()
    }

    fn describe(&self, hwnd: isize) -> Option<ForegroundContext> {
        self.context.describe(hwnd)
    }

    fn explorer_windows(&self) -> Vec<isize> {
        self.context.explorer_windows()
    }

    fn explorer_folder(&self, frames: &[isize]) -> Result<PathBuf, ExplorerError> {
        self.explorer.first_usable_folder(frames)
    }

    fn rule(&self, exe: &str, class: &str) -> Option<Rule> {
        self.compat.resolve(exe, class)
    }

    fn navigate_dialog(&self, target: DialogTarget, folder: &Path) -> Result<(), DialogError> {
        self.dialogs.navigate(target, folder).map(|_| ())
    }

    fn dialog_folder(&self, hwnd: isize) -> Result<PathBuf, DialogError> {
        self.dialogs.current_folder(hwnd)
    }

    fn open_in_explorer(&self, folder: &Path) -> bool {
        #[cfg(windows)]
        let spawned = std::process::Command::new("explorer.exe")
            .arg(folder)
            .spawn();
        #[cfg(not(windows))]
        let spawned = std::process::Command::new("xdg-open").arg(folder).spawn();
        spawned.is_ok()
    }

    fn copy_text(&self, text: &str) -> bool {
        platform::copy_text(text)
    }

    fn restore_foreground(&self, hwnd: isize) {
        platform::restore_foreground(hwnd);
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn record_folder(&self, folder: &Path) {
        let Ok(connection) = self.database.lock() else {
            return;
        };
        if let Err(error) = crate::db::record_folder_use(&connection, &folder.to_string_lossy()) {
            tracing::warn!(kind = error.kind(), "recording folder use failed");
        }
    }

    fn recent_folders(&self, limit: usize) -> Vec<RecentFolder> {
        self.reader
            .lock()
            .ok()
            .and_then(|connection| crate::db::recent_folders(&connection, limit).ok())
            .unwrap_or_default()
    }
}

/// Real OS services behind the M4.1 / M4.2 filter popup. It has its own
/// Explorer and dialog workers, so a slow quick switch never delays the popup
/// and vice versa.
pub struct FilterSystemBackend {
    context: Arc<WinContextService>,
    compat: Arc<CompatStore>,
    explorer: ExplorerService,
    reader: DialogReader,
    dialogs: DialogService,
    database: Arc<Mutex<rusqlite::Connection>>,
    search_database: Arc<Mutex<rusqlite::Connection>>,
    usage_database: Arc<Mutex<rusqlite::Connection>>,
}

impl FilterBackend for FilterSystemBackend {
    fn foreground(&self) -> Option<ForegroundContext> {
        self.context.foreground()
    }

    fn snapshot(&self, frame: isize) -> Result<FolderView, ExplorerError> {
        self.explorer.snapshot(frame)
    }

    fn folder_usage(&self, folder: &Path) -> UsageMap {
        self.usage_database
            .lock()
            .ok()
            .and_then(|connection| {
                crate::db::usage_in_folder(&connection, &folder.to_string_lossy()).ok()
            })
            .map(usage_map)
            .unwrap_or_default()
    }

    fn search(
        &self,
        query: &str,
        limit: usize,
        ticket: Ticket,
    ) -> crate::error::AppResult<Option<Vec<SearchResult>>> {
        let provider = SqliteSearchProvider::new(Arc::clone(&self.search_database));
        match provider.search_files_cancellable(query, limit, move || !ticket.is_current()) {
            Ok(results) => Ok(results),
            Err(error) => {
                // The folder section still works without the index.
                tracing::warn!(kind = error.kind(), "filter whole-disk search failed");
                Err(error)
            }
        }
    }

    fn indexed_item(&self, id: i64) -> Option<(PathBuf, bool)> {
        let connection = self.usage_database.lock().ok()?;
        crate::db::file_item(&connection, id)
            .ok()
            .flatten()
            .map(|(path, is_folder)| (PathBuf::from(path), is_folder))
    }

    fn select(
        &self,
        frame: isize,
        folder_pidl: Vec<u8>,
        children: Vec<Vec<u8>>,
        open: bool,
    ) -> Result<(), ExplorerError> {
        self.explorer.select(frame, folder_pidl, children, open)
    }

    fn reveal(&self, frame: isize, path: &Path) -> Result<(), ExplorerError> {
        self.explorer.reveal(frame, path)
    }

    fn open_path(&self, path: &Path) -> bool {
        LaunchAction.execute(&path.to_string_lossy()).is_ok()
    }

    fn record_use(&self, path: &str, is_folder: bool) {
        let Ok(connection) = self.database.lock() else {
            return;
        };
        let kind = if is_folder { "directory" } else { "file" };
        if let Err(error) = crate::db::record_path_use(&connection, path, kind, "explorer_filter") {
            tracing::warn!(kind = error.kind(), "recording filter use failed");
        }
    }

    fn rule(&self, exe: &str, class: &str) -> Option<Rule> {
        self.compat.resolve(exe, class)
    }

    fn dialog_probe(&self, target: DialogTarget) -> Result<ProbeReport, DialogError> {
        self.reader.probe(target)
    }

    fn dialog_location(&self, hwnd: isize) -> Result<DialogLocation, DialogError> {
        self.reader.location(hwnd)
    }

    fn dialog_items(&self, hwnd: isize) -> Result<DialogItems, DialogError> {
        self.reader.items(hwnd)
    }

    fn read_folder(&self, folder: &Path) -> Option<(Vec<DiskEntry>, bool)> {
        self.reader.read_folder(folder)
    }

    fn submit_dialog(
        &self,
        target: DialogTarget,
        text: String,
        mode: SubmitMode,
    ) -> Result<Submitted, DialogError> {
        self.dialogs.submit_path(target, text, mode)
    }

    fn copy_text(&self, text: &str) -> bool {
        platform::copy_text(text)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct IntegrationStatus {
    pub enabled: bool,
    pub explorer_filter: bool,
    pub dialog_filter: bool,
    pub context: ContextStatus,
    pub compat: CompatStatus,
    pub hotkeys: Vec<HotkeyAction>,
    pub hotkey_errors: Vec<String>,
    /// Keyboard hooks installed right now: 0, or 1 while M4.3 and/or M4.4
    /// is on (they share it).
    pub keyboard_hooks: u32,
    pub keyboard_hook: HookStatus,
}

/// Seed text for an open popup session.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SeedPayload {
    pub session: u64,
    pub text: String,
}

/// Applies typed text to a seed; [`BACKSPACE`] removes the last character.
pub fn append_seed(seed: &mut String, text: &str) {
    for character in text.chars() {
        if character == BACKSPACE {
            seed.pop();
        } else {
            seed.push(character);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum SeedState {
    #[default]
    Idle,
    /// The popup is opening; keys typed meanwhile are collected for it.
    Opening {
        burst: u64,
        window: isize,
        text: String,
    },
    /// The popup shows `session`: later keys are sent to it.
    Open { burst: u64, session: u64 },
    /// The popup could not open: later keys go back to the window.
    Failed { window: isize },
}

/// What to do with a typed key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedAction {
    /// A first key: open the popup for burst `burst` (off the dispatcher).
    Open { burst: u64 },
    /// Collected into the seed of the popup being opened.
    Held,
    /// The popup is open: append `text` to its search box.
    Forward { session: u64, text: String },
    /// No popup: type `text` back into `window` (fail-open).
    Replay { window: isize, text: String },
}

/// Routes the keys of one typing burst (the seed key and the keys that
/// followed it before the popup had the focus) so that each lands exactly
/// once: in the popup, or back in the window it was typed into. Holds the
/// seed only until the popup takes it.
#[derive(Debug, Default)]
pub struct SeedRelay {
    state: SeedState,
    bursts: u64,
}

impl SeedRelay {
    pub fn key(&mut self, key: &TypedKey) -> SeedAction {
        if key.first {
            self.bursts += 1;
            let mut text = String::new();
            append_seed(&mut text, &key.text);
            self.state = SeedState::Opening {
                burst: self.bursts,
                window: key.window,
                text,
            };
            return SeedAction::Open { burst: self.bursts };
        }
        match &mut self.state {
            SeedState::Opening { text, .. } => {
                append_seed(text, &key.text);
                SeedAction::Held
            }
            SeedState::Open { session, .. } => SeedAction::Forward {
                session: *session,
                text: key.text.clone(),
            },
            SeedState::Failed { window } => SeedAction::Replay {
                window: *window,
                text: key.text.clone(),
            },
            SeedState::Idle => SeedAction::Replay {
                window: key.window,
                text: key.text.clone(),
            },
        }
    }

    /// Window burst `burst` was typed into, while its popup is opening.
    pub fn opening_window(&self, burst: u64) -> Option<isize> {
        match &self.state {
            SeedState::Opening {
                burst: current,
                window,
                ..
            } if *current == burst => Some(*window),
            _ => None,
        }
    }

    /// The popup of `burst` shows `session`: takes the collected seed.
    /// `None` when a newer burst took over.
    pub fn opened(&mut self, burst: u64, session: u64) -> Option<String> {
        match std::mem::take(&mut self.state) {
            SeedState::Opening {
                burst: current,
                text,
                ..
            } if current == burst => {
                self.state = SeedState::Open { burst, session };
                Some(text)
            }
            other => {
                self.state = other;
                None
            }
        }
    }

    /// The popup of `burst` could not open: the window and the collected
    /// text to type back into it.
    pub fn failed(&mut self, burst: u64) -> Option<(isize, String)> {
        match std::mem::take(&mut self.state) {
            SeedState::Opening {
                burst: current,
                window,
                text,
            } if current == burst => {
                self.state = SeedState::Failed { window };
                Some((window, text))
            }
            other => {
                self.state = other;
                None
            }
        }
    }

    /// The popup of `burst` was opened but could not be shown: later keys
    /// go back to `window` (the caller replays the seed it emitted).
    pub fn abandoned(&mut self, burst: u64, window: isize) -> bool {
        match self.state {
            SeedState::Open { burst: current, .. } if current == burst => {
                self.state = SeedState::Failed { window };
                true
            }
            _ => false,
        }
    }
}

/// M4.4 scope: globally, or only with Explorer or a file dialog in front
/// (`kind` is only asked for then; unknown windows do not count).
pub fn double_ctrl_applies(
    file_windows_only: bool,
    kind: impl FnOnce() -> Option<WindowKind>,
) -> bool {
    !file_windows_only
        || kind().is_some_and(|kind| kind == WindowKind::Explorer || kind.is_file_dialog())
}

/// Toast payload: `code` lets the toast show the notice in the UI language;
/// `message` is the Chinese fallback.
#[derive(Debug, Clone, Serialize)]
struct NoticePayload {
    message: String,
    code: Option<String>,
    copied: bool,
}

/// App-wide M4 runtime.
pub struct Integration {
    engine: QuickSwitch<SystemBackend>,
    filter: ExplorerFilter<FilterSystemBackend>,
    focus: FocusProbe,
    context: Arc<WinContextService>,
    compat: Arc<CompatStore>,
    enabled: Mutex<bool>,
    hotkey_errors: Mutex<Vec<String>>,
    toast_generation: AtomicU64,
    popup_shown_at: Mutex<Option<Instant>>,
    /// The one keyboard hook of M4.3 type-to-filter and M4.4 double Ctrl
    /// (installed only while one of their switches is on).
    hook: KeyboardHook,
    seed: Mutex<SeedRelay>,
    /// M4.4 scope: the double tap only counts with Explorer or a file dialog
    /// in front.
    double_ctrl_file_windows: AtomicBool,
}

impl Integration {
    pub fn new(
        paths: &AppPaths,
        database: Arc<Mutex<rusqlite::Connection>>,
        settings: &IntegrationSettings,
    ) -> Self {
        let interactive_reader = || {
            crate::db::reader(&database).expect("interactive database reader initialization failed")
        };
        let compat = Arc::new(CompatStore::new(&paths.data_dir));
        let context = Arc::new(WinContextService::new(Arc::clone(&compat)));
        let filter = ExplorerFilter::new(
            FilterSystemBackend {
                context: Arc::clone(&context),
                compat: Arc::clone(&compat),
                explorer: ExplorerService::default(),
                reader: DialogReader::default(),
                dialogs: DialogService::default(),
                database: Arc::clone(&database),
                search_database: interactive_reader(),
                usage_database: interactive_reader(),
            },
            settings,
        );
        let backend = SystemBackend {
            context: Arc::clone(&context),
            compat: Arc::clone(&compat),
            explorer: ExplorerService::default(),
            dialogs: DialogService::default(),
            reader: interactive_reader(),
            database,
        };
        Self {
            engine: QuickSwitch::new(backend, settings.clone()),
            filter,
            focus: FocusProbe::default(),
            context,
            compat,
            enabled: Mutex::new(false),
            hotkey_errors: Mutex::new(Vec::new()),
            toast_generation: AtomicU64::new(0),
            popup_shown_at: Mutex::new(None),
            hook: KeyboardHook::system(),
            seed: Mutex::new(SeedRelay::default()),
            double_ctrl_file_windows: AtomicBool::new(false),
        }
    }

    /// Connects the M4.3 / M4.4 hook to this app (before the first
    /// [`Self::apply_settings`]); nothing is installed here.
    pub fn attach<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>) {
        let integration = Arc::downgrade(self);
        let app = app.clone();
        let target = Arc::downgrade(self);
        self.hook.attach(
            Arc::new(move |event| {
                let Some(integration) = integration.upgrade() else {
                    return;
                };
                match event {
                    HookEvent::Typed(key) => integration.on_typed(&app, key),
                    HookEvent::DoubleCtrl { window } => integration.on_double_ctrl(&app, window),
                }
            }),
            Arc::new(move |window| {
                target
                    .upgrade()
                    .is_some_and(|integration| integration.typed_target(window))
            }),
        );
    }

    /// Applies integration settings live (called at startup and on save).
    pub fn apply_settings(&self, settings: &IntegrationSettings) {
        self.engine.apply_settings(settings.clone());
        self.filter.apply_settings(settings);
        if let Ok(mut enabled) = self.enabled.lock() {
            *enabled = settings.enabled;
        }
        if settings.enabled {
            if let Err(error) = self.context.start() {
                tracing::warn!(kind = error.kind(), "context service failed to start");
            }
        } else {
            self.context.stop();
        }
        self.double_ctrl_file_windows
            .store(settings.double_ctrl_file_windows_only(), Ordering::SeqCst);
        // M4.3 / M4.4: the one keyboard hook follows both switches live —
        // installed while either is on, removed when both are off.
        if let Err(error) = self.hook.apply(settings.hook_features()) {
            tracing::warn!(kind = error.kind(), message = %error, "keyboard hook unavailable");
        }
    }

    pub fn set_hotkey_errors(&self, errors: Vec<String>) {
        if let Ok(mut current) = self.hotkey_errors.lock() {
            *current = errors;
        }
    }

    pub fn status(&self, hotkeys: Vec<HotkeyAction>) -> IntegrationStatus {
        IntegrationStatus {
            enabled: self.enabled.lock().map(|enabled| *enabled).unwrap_or(false),
            explorer_filter: self.filter.is_enabled(),
            dialog_filter: self.filter.is_dialog_enabled(),
            context: self.context.status(),
            compat: self.compat.status(),
            hotkeys,
            hotkey_errors: self
                .hotkey_errors
                .lock()
                .map(|errors| errors.clone())
                .unwrap_or_default(),
            // The app's only hook, confined by tests/hook_confinement.rs.
            keyboard_hooks: u32::from(self.hook.is_installed()),
            keyboard_hook: self.hook.status(),
        }
    }

    pub fn recent_folders(&self) -> Vec<RecentFolder> {
        self.engine.recent_folders()
    }

    /// Runs a hotkey action off the UI thread and presents its outcome.
    pub fn trigger<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, action: HotkeyAction) {
        let integration = Arc::clone(self);
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("listrun-quick-switch".into())
            .spawn(move || {
                let outcome = match action {
                    HotkeyAction::QuickSwitch => integration.engine.quick_switch(),
                    HotkeyAction::ReverseSwitch => integration.engine.reverse_switch(),
                    HotkeyAction::ExplorerFilter => {
                        return integration.toggle_filter(&app, Trigger::Popup)
                    }
                    HotkeyAction::DialogFilter => {
                        return integration.toggle_filter(&app, Trigger::Dialog)
                    }
                    HotkeyAction::ToggleSearch => return,
                };
                integration.present(&app, outcome);
            });
        if spawned.is_err() {
            tracing::warn!("quick switch worker could not start");
        }
    }

    /// A folder was chosen in the recent list (search window already hidden).
    pub fn open_recent<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, folder: PathBuf) {
        let integration = Arc::clone(self);
        let app = app.clone();
        let _ = std::thread::Builder::new()
            .name("listrun-quick-switch".into())
            .spawn(move || {
                let outcome = integration.engine.open_recent(&folder);
                integration.present(&app, outcome);
            });
    }

    pub fn cancel_recent(&self) {
        self.engine.cancel_recent();
    }

    fn present<R: Runtime>(&self, app: &AppHandle<R>, outcome: Outcome) {
        match &outcome {
            Outcome::ShowRecent { .. } => {
                let Some(window) = app.get_webview_window("search") else {
                    return;
                };
                let _ = window.emit_to("search", EVENT_RECENT, &outcome);
                let _ = window.show();
                let _ = window.set_focus();
            }
            Outcome::Degraded { reason, copied, .. } => {
                tracing::info!(reason = ?reason, "quick switch degraded");
                if let Some(message) = outcome.notice() {
                    let code = serde_json::to_value(reason)
                        .ok()
                        .and_then(|value| value.as_str().map(|code| format!("switch_{code}")));
                    self.toast(app, message, code, *copied);
                }
            }
            Outcome::Ignored { reason } => tracing::debug!(reason, "quick switch ignored"),
            Outcome::Navigated { .. } | Outcome::OpenedInExplorer { .. } => {
                tracing::debug!("quick switch done");
            }
        }
    }

    /// Hotkey: opens the filter popup for the Explorer window or file dialog
    /// in front (by window kind), or closes it when it is already open.
    fn toggle_filter<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, trigger: Trigger) {
        let Some(window) = app.get_webview_window(POPUP_LABEL) else {
            return;
        };
        if let Some(session) = self.filter.current_session() {
            if self.popup_settling() {
                return; // auto-repeat of the chord that just opened it
            }
            let frame = self.filter.close(session);
            let _ = window.hide();
            if let Some(frame) = frame {
                platform::restore_foreground(frame);
            }
            return;
        }
        let info = match self.filter.begin(trigger) {
            Begin::Disabled => return,
            // Self-drawn toolkit dialogs (Qt, GTK...) are not driven at all.
            Begin::Unsupported => return tracing::debug!("filter popup: unsupported window"),
            Begin::NotApplicable { explorer, dialog } => {
                let (message, code) = match (explorer, dialog) {
                    (true, true) => (
                        "请在资源管理器或文件打开/保存对话框中使用筛选热键",
                        "filter_not_target",
                    ),
                    (false, _) => ("请在文件打开/保存对话框中使用该热键", "filter_not_dialog"),
                    (true, false) => ("请在资源管理器窗口中使用筛选热键", "filter_not_explorer"),
                };
                self.toast(app, message.into(), Some(code.into()), false);
                return;
            }
            Begin::Started(info) => info,
        };
        let Some(frame) = self.filter.session_frame(info.session) else {
            return;
        };
        let size = self.position_popup(&window, frame);
        let _ = window.emit_to(POPUP_LABEL, EVENT_FILTER_OPEN, &info);
        self.reveal_popup(&window, size);
        if let Some(loaded) = self.filter.load(info.session) {
            let _ = window.emit_to(POPUP_LABEL, EVENT_FILTER_SESSION, &loaded);
        }
    }

    /// Places the popup at the target's anchors; returns its physical size.
    fn position_popup<R: Runtime>(
        &self,
        window: &tauri::WebviewWindow<R>,
        frame: isize,
    ) -> tauri::PhysicalSize<u32> {
        let focused = self
            .focus
            .focused_rect(popup::window_process(frame))
            .map(|(left, top, right, bottom)| Rect::new(left, top, right, bottom));
        let placement = popup::place(&popup::anchors_for(frame, focused));
        tracing::debug!(source = ?placement.source, flipped = placement.flipped, "filter popup placed");
        let size = tauri::PhysicalSize::new(
            placement.width.max(1) as u32,
            placement.height.max(1) as u32,
        );
        let _ = window.set_position(tauri::PhysicalPosition::new(placement.x, placement.y));
        let _ = window.set_size(size);
        size
    }

    /// Shows and focuses the placed popup; `false` if it could not be shown.
    fn reveal_popup<R: Runtime>(
        &self,
        window: &tauri::WebviewWindow<R>,
        size: tauri::PhysicalSize<u32>,
    ) -> bool {
        if let Ok(mut shown) = self.popup_shown_at.lock() {
            *shown = Some(Instant::now());
        }
        let shown = window.show().is_ok();
        let _ = window.set_focus();
        // Moving across monitors may have changed the DPI: size again.
        let _ = window.set_size(size);
        shown
    }

    /// M4.3: may typing into `window` open the popup? Asked by the IME guard
    /// thread, never by the hook callback.
    fn typed_target(&self, window: isize) -> bool {
        let enabled = self.enabled.lock().map(|enabled| *enabled).unwrap_or(false);
        enabled
            && self
                .context
                .describe(window)
                .is_some_and(|context| self.filter.accepts_typed(&context))
    }

    /// M4.3: a key from the type-to-filter hook (dispatcher thread, typing
    /// order). The first key of a burst opens the popup off this thread; the
    /// keys that follow join its seed, go to the open popup, or — when it
    /// could not open — are typed back into their window. Key text is never
    /// logged.
    fn on_typed<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, key: TypedKey) {
        let mut relay = lock(&self.seed);
        match relay.key(&key) {
            SeedAction::Open { burst } => {
                drop(relay);
                let integration = Arc::clone(self);
                let app = app.clone();
                let spawned = std::thread::Builder::new()
                    .name("listrun-type-filter".into())
                    .spawn(move || integration.open_typed(&app, burst));
                if spawned.is_err() {
                    self.typed_failed(burst);
                }
            }
            SeedAction::Held => {}
            SeedAction::Forward { session, text } => {
                if let Some(window) = app.get_webview_window(POPUP_LABEL) {
                    let _ = window.emit_to(
                        POPUP_LABEL,
                        EVENT_FILTER_SEED,
                        SeedPayload { session, text },
                    );
                }
            }
            SeedAction::Replay { window, text } => {
                // Under the relay lock, so replays keep the typing order.
                if !typed::replay(window, &text) {
                    tracing::debug!("typed key could not be replayed");
                }
            }
        }
    }

    /// Opens the popup for a typed burst, seeded with its keys (the same
    /// popup, `filter_engine` and sections as the hotkey). Any failure types
    /// the keys back into their window (fail-open).
    fn open_typed<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, burst: u64) {
        let Some(window) = lock(&self.seed).opening_window(burst) else {
            return;
        };
        let Some(popup) = app.get_webview_window(POPUP_LABEL) else {
            return self.typed_failed(burst);
        };
        if let Some(session) = self.filter.current_session() {
            // A popup left open for another window gives way.
            self.filter.close(session);
        }
        let mut info = match self.filter.begin(Trigger::Typed { window }) {
            Begin::Started(info) => info,
            other => {
                tracing::debug!(outcome = ?other, "typed trigger declined");
                return self.typed_failed(burst);
            }
        };
        let size = self.position_popup(&popup, window);
        {
            // Emitted under the relay lock: keys typed from now on are
            // forwarded after this event, so the seed stays in order.
            let mut relay = lock(&self.seed);
            let Some(seed) = relay.opened(burst, info.session) else {
                drop(relay);
                self.filter.close(info.session);
                return;
            };
            info.seed = seed;
            let _ = popup.emit_to(POPUP_LABEL, EVENT_FILTER_OPEN, &info);
        }
        if !self.reveal_popup(&popup, size) {
            self.filter.close(info.session);
            let _ = popup.hide();
            let mut relay = lock(&self.seed);
            if relay.abandoned(burst, window) && !typed::replay(window, &info.seed) {
                tracing::debug!("typed seed could not be replayed");
            }
            return;
        }
        if let Some(loaded) = self.filter.load(info.session) {
            let _ = popup.emit_to(POPUP_LABEL, EVENT_FILTER_SESSION, &loaded);
        }
    }

    fn typed_failed(&self, burst: u64) {
        let mut relay = lock(&self.seed);
        if let Some((window, text)) = relay.failed(burst) {
            if !typed::replay(window, &text) {
                tracing::debug!("typed seed could not be replayed");
            }
        }
    }

    /// M4.4: Ctrl was tapped twice (dispatcher thread). Within the configured
    /// scope this is the quick-switch hotkey: Explorer folder into the dialog
    /// in front, or the recent-folder list. Nothing was swallowed, so there is
    /// nothing to give back when it does not apply.
    fn on_double_ctrl<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, window: isize) {
        let file_windows_only = self.double_ctrl_file_windows.load(Ordering::SeqCst);
        let kind = || self.context.describe(window).map(|context| context.kind);
        if !double_ctrl_applies(file_windows_only, kind) {
            return tracing::debug!("double ctrl outside its scope");
        }
        self.trigger(app, HotkeyAction::QuickSwitch);
    }

    fn popup_settling(&self) -> bool {
        self.popup_shown_at
            .lock()
            .ok()
            .and_then(|shown| *shown)
            .is_some_and(|shown| shown.elapsed() < POPUP_SETTLE)
    }

    /// Current session info (the popup asks on mount in case it missed an event).
    pub fn filter_state(&self) -> Option<SessionInfo> {
        self.filter
            .current_session()
            .and_then(|session| self.filter.info(session))
    }

    pub fn filter_query(&self, session: u64, generation: u32, text: &str) -> Option<Filtered> {
        self.filter.query(session, generation, text)
    }

    pub fn filter_query_with_progress(
        &self,
        session: u64,
        generation: u32,
        text: &str,
        progress: impl FnOnce(&Filtered),
    ) -> Option<Filtered> {
        self.filter
            .query_with_progress(session, generation, text, progress)
    }

    /// Enter on a row: hide the popup, give the focus back to Explorer or the
    /// dialog, then select/open/write off the UI thread. Failures become a
    /// toast (a dialog pick that could not be written was copied instead).
    pub fn filter_activate<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        session: u64,
        key: &str,
        mode: ActivateMode,
    ) {
        let planned = self.filter.activate(session, key, mode);
        if let Some(window) = app.get_webview_window(POPUP_LABEL) {
            let _ = window.hide();
        }
        let plan = match planned {
            Ok(plan) => plan,
            Err(notice) => return self.filter_notice(app, notice.into()),
        };
        if let Some(frame) = plan.frame() {
            platform::restore_foreground(frame);
        }
        let integration = Arc::clone(self);
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("listrun-explorer-filter".into())
            .spawn(move || {
                if let Err(failure) = integration.filter.execute(plan) {
                    integration.filter_notice(&app, failure);
                }
            });
        if spawned.is_err() {
            tracing::warn!("explorer filter worker could not start");
        }
    }

    /// Esc: close and hand the focus back to the Explorer window.
    pub fn filter_close<R: Runtime>(&self, app: &AppHandle<R>, session: u64) {
        let frame = self.filter.close(session);
        if let Some(window) = app.get_webview_window(POPUP_LABEL) {
            let _ = window.hide();
        }
        if let Some(frame) = frame {
            platform::restore_foreground(frame);
        }
    }

    /// The popup lost focus (the user clicked elsewhere): close without
    /// taking the focus back (no focus ping-pong, pitfall #5).
    pub fn filter_blurred<R: Runtime>(&self, app: &AppHandle<R>) {
        if self.popup_settling() {
            return;
        }
        if self.filter.end_session().is_some() {
            if let Some(window) = app.get_webview_window(POPUP_LABEL) {
                let _ = window.hide();
            }
        }
    }

    fn filter_notice<R: Runtime>(&self, app: &AppHandle<R>, failure: Failure) {
        let Failure { notice, copied } = failure;
        tracing::info!(notice = ?notice, copied, "filter popup action degraded");
        let code = serde_json::to_value(notice)
            .ok()
            .and_then(|value| value.as_str().map(|code| format!("filter_{code}")));
        let message = match notice {
            Notice::Elevated => "资源管理器以管理员权限运行，无法选中",
            Notice::FolderChanged => "资源管理器已切换到其他位置，未执行选中",
            Notice::NotSelected => "无法在资源管理器中选中该项目",
            Notice::OpenFailed => "无法打开该项目",
            Notice::ItemGone => "该项目已不在索引中",
            Notice::Timeout => "资源管理器无响应，已放弃操作",
            Notice::DialogElevated => "文件对话框以管理员权限运行，无法写入",
            Notice::NoFileNameBox => "未找到文件对话框的文件名输入框",
            Notice::DialogClosed => "文件对话框已关闭",
            Notice::DialogTimeout => "文件对话框无响应，已放弃写入",
            Notice::DialogWriteFailed => "无法写入文件对话框",
            _ => "无法完成该操作",
        };
        let message = if copied {
            format!("{message}；路径已复制到剪贴板，可手动粘贴")
        } else {
            message.to_owned()
        };
        self.toast(app, message, code, copied);
    }

    /// Shows a notice without taking focus from the user's window.
    fn toast<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        message: String,
        code: Option<String>,
        copied: bool,
    ) {
        let Some(window) = app.get_webview_window(TOAST_LABEL) else {
            return;
        };
        let generation = self.toast_generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Ok(Some(monitor)) = app.primary_monitor() {
            let area = monitor.work_area();
            let scale = monitor.scale_factor();
            let width = (TOAST_SIZE.0 * scale) as i32;
            let height = (TOAST_SIZE.1 * scale) as i32;
            let margin = (16.0 * scale) as i32;
            let x = area.position.x + area.size.width as i32 - width - margin;
            let y = area.position.y + area.size.height as i32 - height - margin;
            let _ = window.set_position(tauri::PhysicalPosition::new(x, y));
        }
        let _ = window.emit_to(
            TOAST_LABEL,
            EVENT_NOTICE,
            NoticePayload {
                message,
                code,
                copied,
            },
        );
        platform::show_without_activation(&window);
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(TOAST_DURATION);
            // A newer notice restarts the timer; only the latest one hides.
            let still_latest = app
                .try_state::<Arc<Integration>>()
                .is_none_or(|integration| {
                    integration.toast_generation.load(Ordering::SeqCst) == generation
                });
            if still_latest {
                let _ = window.hide();
            }
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Creates the hidden toast window used for notices.
pub fn create_toast_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    tauri::WebviewWindowBuilder::new(app, TOAST_LABEL, tauri::WebviewUrl::default())
        .title("Listrun")
        .inner_size(TOAST_SIZE.0, TOAST_SIZE.1)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .focusable(false)
        .visible(false)
        .build()?;
    Ok(())
}

/// Creates the hidden M4.1 filter popup: frameless, always on top, not in
/// the taskbar. It closes when it loses focus and keeps its logical size when
/// it moves to a monitor with another DPI (`WM_DPICHANGED`).
pub fn create_popup_window<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let (width, height) = popup::POPUP_LOGICAL_SIZE;
    let window = tauri::WebviewWindowBuilder::new(app, POPUP_LABEL, tauri::WebviewUrl::default())
        .title("Listrun")
        .inner_size(f64::from(width), f64::from(height))
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        .build()?;
    let handle = app.clone();
    let resized = window.clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::Focused(false) => {
            if let Some(integration) = handle.try_state::<Arc<Integration>>() {
                integration.filter_blurred(&handle);
            }
        }
        tauri::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
            let _ = resized.set_size(tauri::PhysicalSize::new(
                (f64::from(width) * scale_factor).round() as u32,
                (f64::from(height) * scale_factor).round() as u32,
            ));
        }
        _ => {}
    });
    Ok(())
}

#[cfg(windows)]
mod platform {
    use crate::win_context::win32;
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetForegroundWindow, ShowWindow, SW_SHOWNOACTIVATE,
    };

    /// Deliberate, user-announced copy of a path (the degrade path). The
    /// clipboard is never used as a transport for switching itself.
    pub fn copy_text(text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: standard clipboard protocol; ownership of the global memory
        // passes to the system on successful SetClipboardData.
        unsafe {
            let mut opened = false;
            for _ in 0..5 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if !opened {
                return false;
            }
            let copied = (|| {
                EmptyClipboard().ok()?;
                let memory: HGLOBAL =
                    GlobalAlloc(GMEM_MOVEABLE, wide.len() * std::mem::size_of::<u16>()).ok()?;
                let target = GlobalLock(memory) as *mut u16;
                if target.is_null() {
                    return None;
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
                let _ = GlobalUnlock(memory);
                SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(memory.0))).ok()
            })()
            .is_some();
            let _ = CloseClipboard();
            copied
        }
    }

    pub fn restore_foreground(hwnd: isize) {
        if win32::is_window(hwnd) {
            // SAFETY: we are the foreground process when this runs (our popup
            // had focus), so handing foreground back is permitted.
            let _ = unsafe { SetForegroundWindow(win32::hwnd(hwnd)) };
        }
    }

    pub fn show_without_activation<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
        match window.hwnd() {
            Ok(handle) => {
                // SAFETY: shows our own window without stealing activation.
                let _ = unsafe { ShowWindow(win32::hwnd(handle.0 as isize), SW_SHOWNOACTIVATE) };
            }
            Err(_) => {
                let _ = window.show();
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn copy_text(_text: &str) -> bool {
        false
    }

    pub fn restore_foreground(_hwnd: isize) {}

    pub fn show_without_activation<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
        let _ = window.show();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str, first: bool) -> TypedKey {
        TypedKey {
            window: 42,
            text: text.into(),
            first,
        }
    }

    #[test]
    fn keys_typed_before_the_popup_has_focus_join_its_seed_in_order() {
        let mut relay = SeedRelay::default();
        assert_eq!(relay.key(&key("r", true)), SeedAction::Open { burst: 1 });
        assert_eq!(relay.opening_window(1), Some(42));
        assert_eq!(relay.key(&key("e", false)), SeedAction::Held);
        assert_eq!(relay.key(&key("x", false)), SeedAction::Held);
        assert_eq!(relay.key(&key("\u{8}", false)), SeedAction::Held);
        assert_eq!(relay.key(&key("p", false)), SeedAction::Held);
        assert_eq!(relay.opened(1, 7), Some("rep".into()));
        // The popup shows: later keys are appended to its search box.
        assert_eq!(
            relay.key(&key("o", false)),
            SeedAction::Forward {
                session: 7,
                text: "o".into()
            }
        );
        assert_eq!(relay.opening_window(1), None);
        assert_eq!(relay.failed(1), None, "an open popup does not fail");
    }

    #[test]
    fn a_popup_that_cannot_open_gives_every_key_back() {
        let mut relay = SeedRelay::default();
        relay.key(&key("a", true));
        relay.key(&key("b", false));
        assert_eq!(relay.failed(1), Some((42, "ab".into())));
        assert_eq!(
            relay.key(&key("c", false)),
            SeedAction::Replay {
                window: 42,
                text: "c".into()
            }
        );
        // Opened but not shown: the caller replays the seed, later keys follow.
        relay.key(&key("d", true));
        assert_eq!(relay.opened(2, 9), Some("d".into()));
        assert!(relay.abandoned(2, 42));
        assert!(!relay.abandoned(2, 42));
        assert_eq!(
            relay.key(&key("e", false)),
            SeedAction::Replay {
                window: 42,
                text: "e".into()
            }
        );
    }

    #[test]
    fn a_newer_burst_supersedes_an_opening_one() {
        let mut relay = SeedRelay::default();
        relay.key(&key("a", true));
        assert_eq!(relay.key(&key("b", true)), SeedAction::Open { burst: 2 });
        assert_eq!(relay.opened(1, 5), None);
        assert_eq!(relay.failed(1), None);
        assert_eq!(relay.opened(2, 6), Some("b".into()));
        // A stray follow-up with no burst goes back where it was typed.
        let mut idle = SeedRelay::default();
        assert_eq!(
            idle.key(&key("z", false)),
            SeedAction::Replay {
                window: 42,
                text: "z".into()
            }
        );
    }

    #[test]
    fn double_ctrl_scope_is_global_or_file_windows_only() {
        let never = || -> Option<WindowKind> { panic!("the global scope asks nothing") };
        assert!(double_ctrl_applies(false, never));
        for (kind, applies) in [
            (Some(WindowKind::Explorer), true),
            (Some(WindowKind::LegacyDialog), true),
            (Some(WindowKind::CommonItemDialog), true),
            (Some(WindowKind::Other), false),
            (Some(WindowKind::Incompatible), false),
            (Some(WindowKind::Own), false),
            (None, false),
        ] {
            assert_eq!(double_ctrl_applies(true, || kind), applies, "{kind:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn default_settings_install_one_hook_and_both_switches_share_it_live() {
        use crate::ime_guard::GATE;
        let _serial = crate::trigger::typed::TEST_SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_data_dir(directory.path());
        let database = Arc::new(Mutex::new(crate::db::open_in_memory().unwrap()));
        let defaults = IntegrationSettings::default();
        let integration = Arc::new(Integration::new(&paths, database, &defaults));
        // The wiring `attach` does, minus the app handle.
        let target = Arc::downgrade(&integration);
        integration.hook.attach(
            Arc::new(|_| {}),
            Arc::new(move |window| {
                target
                    .upgrade()
                    .is_some_and(|integration| integration.typed_target(window))
            }),
        );
        integration.apply_settings(&defaults);
        let status = integration.status(Vec::new());
        assert_eq!(status.keyboard_hooks, 1, "both features on by default");
        assert!(status.keyboard_hook.installed);
        assert!(status.keyboard_hook.type_to_filter && status.keyboard_hook.double_ctrl);

        let with = |typed: bool, double: bool| IntegrationSettings {
            type_to_filter: typed,
            double_ctrl: double,
            ..Default::default()
        };
        // Both switches off: zero hooks, the M4.2 behaviour.
        integration.apply_settings(&with(false, false));
        let status = integration.status(Vec::new());
        assert_eq!(status.keyboard_hooks, 0, "M4.2 behaviour: zero hooks");
        assert!(!status.keyboard_hook.installed);
        // The four combinations, in an order that crosses every transition.
        for (typed, double) in [
            (true, false),
            (true, true),
            (false, true),
            (false, false),
            (false, true),
            (true, true),
            (true, false),
            (false, false),
        ] {
            integration.apply_settings(&with(typed, double));
            let status = integration.status(Vec::new());
            let expected = u32::from(typed || double);
            assert_eq!(status.keyboard_hooks, expected, "{typed}/{double}");
            assert_eq!(status.keyboard_hook.type_to_filter, typed);
            assert_eq!(status.keyboard_hook.double_ctrl, double);
            // The IME guard only runs for M4.3.
            assert_eq!(GATE.guard_thread() != 0, typed, "{typed}/{double}");
        }
        // Nothing is in front here: no window is a target.
        integration.apply_settings(&with(true, false));
        assert!(!integration.typed_target(0));
        // The master switch removes the hook for both.
        integration.apply_settings(&IntegrationSettings {
            enabled: false,
            ..with(true, true)
        });
        assert_eq!(integration.status(Vec::new()).keyboard_hooks, 0);
        // So does switching off the quick switch M4.4 opens.
        integration.apply_settings(&IntegrationSettings {
            quick_switch: false,
            ..with(false, true)
        });
        assert_eq!(integration.status(Vec::new()).keyboard_hooks, 0);
        // The scope is taken live.
        integration.apply_settings(&IntegrationSettings {
            double_ctrl_scope: "file_windows".into(),
            ..with(false, true)
        });
        assert!(integration.double_ctrl_file_windows.load(Ordering::SeqCst));
        assert_eq!(integration.status(Vec::new()).keyboard_hooks, 1);
        integration.apply_settings(&with(true, true));
        assert!(!integration.double_ctrl_file_windows.load(Ordering::SeqCst));
        drop(integration);
    }

    #[test]
    fn backspace_edits_the_seed() {
        let mut seed = String::from("ab");
        append_seed(&mut seed, "\u{8}c");
        assert_eq!(seed, "ac");
        append_seed(&mut seed, "\u{8}\u{8}\u{8}中");
        assert_eq!(seed, "中");
    }
}
