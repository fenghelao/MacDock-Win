//! Tauri IPC commands kept thin around application services.

use crate::actions::{builtin::LaunchAction, Action, ActionDispatcher};
use crate::config::{self, AppConfig};
use crate::error::AppResult;
use crate::explorer_filter::{ActivateMode, SessionInfo};
use crate::filter_engine::Filtered;
use crate::indexer;
use crate::integration::{Integration, IntegrationStatus};
use crate::search::{SearchProvider, SearchResult, SqliteSearchProvider};
use crate::trigger::{HotkeyRegistry, PluginRegistrar};
use crate::AppState;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

/// Config subscription channel: every window receives the saved settings and
/// re-applies them live (language, theme, scale) without a restart.
pub const EVENT_SETTINGS_CHANGED: &str = "settings:changed";

/// Applies settings to the running services without a restart: hotkeys are
/// re-registered (rolled back on conflict), the M4 integration is switched
/// and every window is told about the new settings.
fn apply_live_settings(app: &AppHandle, settings: &AppConfig) -> AppResult<()> {
    app.state::<Arc<HotkeyRegistry>>()
        .apply(&PluginRegistrar(app), settings)?;
    let integration = app.state::<Arc<Integration>>();
    integration.set_hotkey_errors(Vec::new());
    integration.apply_settings(&settings.integration);
    Ok(())
}

fn broadcast_settings(app: &AppHandle, settings: &AppConfig) {
    if let Err(error) = app.emit(EVENT_SETTINGS_CHANGED, settings) {
        tracing::warn!(message = %error, "settings broadcast failed");
    }
}

#[tauri::command]
pub fn get_settings(state: State<'_, crate::AppState>) -> AppResult<AppConfig> {
    state
        .settings
        .lock()
        .map(|settings| settings.clone())
        .map_err(|_| crate::error::AppError::State("settings lock poisoned".into()))
}

#[tauri::command]
pub fn validate_settings(settings: AppConfig) -> AppResult<()> {
    settings.validate()
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, crate::AppState>,
    settings: AppConfig,
) -> AppResult<AppConfig> {
    settings.validate()?;
    apply_live_settings(&app, &settings)?;
    let paths = config::AppPaths::discover()?;
    config::save(&paths, &settings)?;
    config::set_launch_at_startup(settings.launch_at_startup)?;
    *state
        .settings
        .lock()
        .map_err(|_| crate::error::AppError::State("settings lock poisoned".into()))? =
        settings.clone();
    broadcast_settings(&app, &settings);
    Ok(settings)
}

#[tauri::command]
pub fn backup_data(state: State<'_, crate::AppState>) -> AppResult<String> {
    let paths = config::AppPaths::discover()?;
    let connection = state
        .database
        .lock()
        .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
    Ok(crate::backup::create(&paths, &connection)?
        .to_string_lossy()
        .into_owned())
}

#[tauri::command]
pub fn restore_data(
    app: AppHandle,
    state: State<'_, crate::AppState>,
    backup_path: String,
) -> AppResult<AppConfig> {
    let paths = config::AppPaths::discover()?;
    let restored = {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::backup::restore(std::path::Path::new(&backup_path), &paths, &connection)?
    };
    apply_live_settings(&app, &restored)?;
    *state
        .settings
        .lock()
        .map_err(|_| crate::error::AppError::State("settings lock poisoned".into()))? =
        restored.clone();
    broadcast_settings(&app, &restored);
    Ok(restored)
}

#[tauri::command]
pub fn write_crash_report(
    kind: String,
    message: String,
    context: Option<String>,
) -> AppResult<String> {
    let paths = config::AppPaths::discover()?;
    Ok(
        config::write_crash_report(&paths, &kind, &message, context.as_deref())?
            .to_string_lossy()
            .into_owned(),
    )
}

#[tauri::command]
pub async fn search_apps(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> AppResult<Vec<SearchResult>> {
    let database = Arc::clone(&state.database);
    blocking(move || SqliteSearchProvider::new(database).search(&query, limit.unwrap_or(8))).await
}

#[tauri::command]
pub fn launch_app(app: AppHandle, state: State<'_, AppState>, item_id: i64) -> AppResult<()> {
    let path = {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::db::application_path(&connection, item_id)?.ok_or_else(|| {
            crate::error::AppError::InvalidSetting("application no longer exists".into())
        })?
    };
    LaunchAction.execute(&path)?;
    {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::db::record_launch(&connection, item_id)?;
    }
    if let Some(window) = app.get_webview_window("search") {
        let _ = window.hide();
    }
    Ok(())
}

#[tauri::command]
pub fn refresh_app_index(state: State<'_, AppState>) -> AppResult<usize> {
    indexer::refresh_applications(&state.database, &indexer::scanner::default_roots())
}

#[tauri::command]
pub async fn search_files(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
    directories_only: Option<bool>,
) -> AppResult<Vec<SearchResult>> {
    let database = Arc::clone(&state.database);
    blocking(move || {
        SqliteSearchProvider::new(database).search_files_by_kind(
            &query,
            limit.unwrap_or(8),
            directories_only.unwrap_or(false),
        )
    })
    .await
}

#[tauri::command]
pub fn get_index_status(state: State<'_, AppState>) -> crate::indexer::IndexStatus {
    state.file_index.status()
}

#[tauri::command]
pub fn resize_search_window(
    app: AppHandle,
    state: State<'_, AppState>,
    rows: usize,
    settings: bool,
) -> AppResult<()> {
    let Some(window) = app.get_webview_window("search") else {
        return Ok(());
    };
    let ui_scale = state
        .settings
        .lock()
        .map_err(|_| crate::error::AppError::State("settings lock poisoned".into()))?
        .dpi_percent as f64
        / 100.0;
    let monitor = window
        .current_monitor()
        .map_err(|error| crate::error::AppError::State(error.to_string()))?;
    if let Some(monitor) = monitor {
        let area = monitor.work_area();
        let position = window
            .outer_position()
            .map_err(|error| crate::error::AppError::State(error.to_string()))?;
        let rect = crate::search_window::placement(
            rows,
            settings,
            monitor.scale_factor() * ui_scale,
            crate::popup::Rect::new(
                area.position.x,
                area.position.y,
                area.position.x + area.size.width as i32,
                area.position.y + area.size.height as i32,
            ),
            position.x,
            position.y,
        );
        window
            .set_size(tauri::PhysicalSize::new(
                rect.width() as u32,
                rect.height() as u32,
            ))
            .map_err(|error| crate::error::AppError::State(error.to_string()))?;
        window
            .set_position(tauri::PhysicalPosition::new(rect.left, rect.top))
            .map_err(|error| crate::error::AppError::State(error.to_string()))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn list_index_locations(
    state: State<'_, AppState>,
) -> AppResult<Vec<crate::db::LocationRecord>> {
    let database = Arc::clone(&state.database);
    blocking(move || {
        let connection = database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::db::list_locations(&connection)
    })
    .await
}

#[tauri::command]
pub fn add_index_location(
    state: State<'_, AppState>,
    path: String,
    exclude_patterns: Option<Vec<String>>,
) -> AppResult<usize> {
    let patterns = exclude_patterns.unwrap_or_default();
    state.file_index.add_location(&path, &patterns)?;
    let runtime = Arc::clone(&state.file_index);
    std::thread::spawn(move || {
        if let Err(error) = runtime.rescan_saved_locations() {
            tracing::warn!(kind = error.kind(), message = %error, "file index refresh failed");
        }
    });
    Ok(0)
}

#[tauri::command]
pub fn rescan_file_index(state: State<'_, AppState>) -> AppResult<usize> {
    let runtime = Arc::clone(&state.file_index);
    std::thread::spawn(move || {
        if let Err(error) = runtime.rescan_saved_locations() {
            tracing::warn!(kind = error.kind(), message = %error, "file index refresh failed");
        }
    });
    Ok(state.file_index.status().indexed_count)
}

#[tauri::command]
pub fn set_index_location_enabled(
    state: State<'_, AppState>,
    id: i64,
    enabled: bool,
) -> AppResult<()> {
    let connection = state
        .database
        .lock()
        .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
    crate::db::set_location_enabled(&connection, id, enabled)?;
    let runtime = Arc::clone(&state.file_index);
    std::thread::spawn(move || {
        if let Err(error) = runtime.rescan_saved_locations() {
            tracing::warn!(kind = error.kind(), message = %error, "file watcher refresh failed");
        }
    });
    Ok(())
}

#[tauri::command]
pub fn update_index_location_exclusions(
    state: State<'_, AppState>,
    id: i64,
    exclude_patterns: Vec<String>,
) -> AppResult<()> {
    {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::db::update_location_exclusions(&connection, id, &exclude_patterns)?;
    }
    let runtime = Arc::clone(&state.file_index);
    std::thread::spawn(move || {
        if let Err(error) = runtime.rescan_saved_locations() {
            tracing::warn!(kind = error.kind(), message = %error, "file watcher exclusion refresh failed");
        }
    });
    Ok(())
}

#[tauri::command]
pub fn remove_index_location(state: State<'_, AppState>, id: i64) -> AppResult<()> {
    let connection = state
        .database
        .lock()
        .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
    crate::db::remove_location(&connection, id)
}

#[tauri::command]
pub fn apply_recommended_index_locations(state: State<'_, AppState>) -> AppResult<usize> {
    let system_drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_owned())
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    let system_root = format!(r"{system_drive}\");
    let recommended = indexer::scanner::recommended_locations();
    let count = {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        for location in crate::db::list_locations(&connection)? {
            let normalized = format!(
                r"{}\",
                location.path.trim_end_matches(['\\', '/']).to_lowercase()
            );
            if normalized == system_root {
                crate::db::remove_location(&connection, location.id)?;
            }
        }
        for (path, patterns) in &recommended {
            crate::db::upsert_location(&connection, &path.to_string_lossy(), patterns)?;
        }
        recommended.len()
    };
    let runtime = Arc::clone(&state.file_index);
    std::thread::spawn(move || {
        if let Err(error) = runtime.rescan_saved_locations() {
            tracing::warn!(kind = error.kind(), message = %error, "recommended index refresh failed");
        }
    });
    Ok(count)
}

#[tauri::command]
pub fn execute_item_action(
    state: State<'_, AppState>,
    item_id: i64,
    action: String,
) -> AppResult<crate::actions::ActionResult> {
    let path = {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::db::item_path(&connection, item_id)?
            .ok_or_else(|| crate::error::AppError::InvalidSetting("item no longer exists".into()))?
    };
    let result = ActionDispatcher::default().execute(&action, &path)?;
    if result.success {
        let connection = state
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        crate::db::record_launch(&connection, item_id)?;
    }
    Ok(result)
}

#[tauri::command]
pub async fn execute_path_action(
    path: String,
    action: String,
) -> AppResult<crate::actions::ActionResult> {
    blocking(move || {
        if action == "copy_parent_path" {
            let parent = std::path::Path::new(&path).parent().ok_or_else(|| {
                crate::error::AppError::InvalidSetting("path has no parent folder".into())
            })?;
            return ActionDispatcher::default().execute("copy_path", &parent.to_string_lossy());
        }
        ActionDispatcher::default().execute(&action, &path)
    })
    .await
}

#[tauri::command]
pub async fn show_shell_context_menu(app: AppHandle, path: String) -> AppResult<()> {
    #[cfg(windows)]
    {
        let window = app
            .get_webview_window("search")
            .ok_or_else(|| crate::error::AppError::State("search window unavailable".into()))?;
        let owner = window
            .hwnd()
            .map_err(|error| crate::error::AppError::State(error.to_string()))?
            .0 as isize;
        let (sender, receiver) = std::sync::mpsc::channel();
        app.run_on_main_thread(move || {
            let _ = sender.send(crate::shell_context_menu::show(&path, owner));
        })
        .map_err(|error| crate::error::AppError::State(error.to_string()))?;
        blocking(move || {
            receiver
                .recv()
                .map_err(|error| crate::error::AppError::State(error.to_string()))?
        })
        .await
    }
    #[cfg(not(windows))]
    {
        let _ = (app, path);
        Err(crate::error::AppError::NotImplemented("Windows shell menu"))
    }
}

#[tauri::command]
pub fn get_integration_status(
    integration: State<'_, Arc<Integration>>,
    hotkeys: State<'_, Arc<HotkeyRegistry>>,
) -> IntegrationStatus {
    integration.status(
        hotkeys
            .bindings()
            .into_iter()
            .map(|(action, _)| action)
            .collect(),
    )
}

#[tauri::command]
pub async fn get_recent_folders(
    integration: State<'_, Arc<Integration>>,
) -> AppResult<Vec<crate::db::RecentFolder>> {
    let integration = Arc::clone(&integration);
    blocking(move || Ok(integration.recent_folders())).await
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(|error| crate::error::AppError::State(error.to_string()))?
}

/// A folder was picked in the recent list: hide the popup first so focus can
/// return to the target, then navigate off the UI thread.
#[tauri::command]
pub fn quick_switch_open_recent(
    app: AppHandle,
    integration: State<'_, Arc<Integration>>,
    path: String,
) -> AppResult<()> {
    if path.trim().is_empty() {
        return Err(crate::error::AppError::InvalidSetting(
            "folder path cannot be empty".into(),
        ));
    }
    if let Some(window) = app.get_webview_window("search") {
        let _ = window.hide();
    }
    integration.open_recent(&app, std::path::PathBuf::from(path));
    Ok(())
}

#[tauri::command]
pub fn quick_switch_cancel_recent(app: AppHandle, integration: State<'_, Arc<Integration>>) {
    if let Some(window) = app.get_webview_window("search") {
        let _ = window.hide();
    }
    integration.cancel_recent();
}

/// The filter popup's current session (asked on mount).
#[tauri::command]
pub fn explorer_filter_state(integration: State<'_, Arc<Integration>>) -> Option<SessionInfo> {
    integration.filter_state()
}

/// One debounced popup query. Runs off the UI thread; `None` means the
/// generation was superseded or the session ended.
#[tauri::command]
pub async fn explorer_filter_query(
    app: AppHandle,
    integration: State<'_, Arc<Integration>>,
    session: u64,
    generation: u32,
    query: String,
) -> AppResult<Option<Filtered>> {
    let integration = Arc::clone(&integration);
    tauri::async_runtime::spawn_blocking(move || {
        integration.filter_query_with_progress(session, generation, &query, |result| {
            let _ = app.emit_to(
                "popup",
                crate::integration::EVENT_FILTER_RESULTS,
                serde_json::json!({ "session": session, "query": query, "result": result }),
            );
        })
    })
    .await
    .map_err(|error| crate::error::AppError::State(error.to_string()))
}

/// Enter / Ctrl+Enter / Shift+Enter on a popup row.
#[tauri::command]
pub async fn explorer_filter_activate(
    app: AppHandle,
    integration: State<'_, Arc<Integration>>,
    session: u64,
    key: String,
    mode: ActivateMode,
) -> AppResult<()> {
    let integration = Arc::clone(&integration);
    tauri::async_runtime::spawn_blocking(move || {
        integration.filter_activate(&app, session, &key, mode)
    })
    .await
    .map_err(|error| crate::error::AppError::State(error.to_string()))
}

/// Esc in the popup: close it and give the focus back to Explorer.
#[tauri::command]
pub fn explorer_filter_close(
    app: AppHandle,
    integration: State<'_, Arc<Integration>>,
    session: u64,
) {
    integration.filter_close(&app, session);
}
