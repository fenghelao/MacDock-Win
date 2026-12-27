//! Listrun 核心库：Tauri 应用装配入口。

pub mod actions;
pub mod backup;
pub mod commands;
pub mod compat;
pub mod config;
pub mod db;
pub mod error;
pub mod explorer_filter;
pub mod filter_engine;
pub mod ime_guard;
pub mod indexer;
pub mod integration;
pub mod logging;
pub mod popup;
pub mod quick_switch;
pub mod search;
pub mod search_window;
pub mod shell_context_menu;
pub mod shell_explorer;
pub mod sta_worker;
pub(crate) mod tray;
pub mod trigger;
pub mod uia_dialog;
pub mod win_context;

use std::sync::{Arc, Mutex};
use tauri::Manager;

pub struct AppState {
    pub database: Arc<Mutex<rusqlite::Connection>>,
    pub file_index: Arc<indexer::FileIndexRuntime>,
    pub settings: Arc<Mutex<config::AppConfig>>,
}

/// 构建并运行 Tauri 应用（阻塞直到退出）。
pub fn run() {
    let paths = config::AppPaths::discover().expect("unable to resolve application data directory");
    let settings = config::load(&paths).unwrap_or_default();
    let _ = logging::init(&paths, &settings.log_level);
    let connection = db::open(&paths).expect("database initialization failed");
    let database = Arc::new(Mutex::new(connection));
    let index_database = db::open(&paths).expect("index database initialization failed");
    let file_index = Arc::new(indexer::FileIndexRuntime::new(Arc::new(Mutex::new(
        index_database,
    ))));
    let paths_for_index = paths.clone();
    let hotkeys = Arc::new(trigger::HotkeyRegistry::default());
    let integration = Arc::new(integration::Integration::new(
        &paths,
        Arc::clone(&database),
        &settings.integration,
    ));
    let handler_hotkeys = Arc::clone(&hotkeys);
    // One handler for every chord: the registry maps each to exactly one action.
    let shortcut_plugin = tauri_plugin_global_shortcut::Builder::new()
        .with_handler(move |app, shortcut, event| {
            if event.state != tauri_plugin_global_shortcut::ShortcutState::Pressed {
                return;
            }
            match handler_hotkeys.action_for(shortcut) {
                Some(trigger::HotkeyAction::ToggleSearch) => tray::toggle_search_window(app),
                Some(action) => {
                    if let Some(integration) = app.try_state::<Arc<integration::Integration>>() {
                        integration.trigger(app, action);
                    }
                }
                None => {}
            }
        })
        .build();
    let startup_settings = settings.clone();
    tauri::Builder::default()
        .manage(AppState { database, file_index: Arc::clone(&file_index), settings: Arc::new(Mutex::new(settings)) })
        .manage(Arc::clone(&hotkeys))
        .manage(Arc::clone(&integration))
        .plugin(shortcut_plugin)
        .invoke_handler(tauri::generate_handler![
            commands::get_settings,
            commands::validate_settings,
            commands::save_settings,
            commands::backup_data,
            commands::restore_data,
            commands::write_crash_report,
            commands::search_apps,
            commands::launch_app,
            commands::refresh_app_index,
            commands::search_files,
            commands::resize_search_window,
            commands::get_index_status,
            commands::list_index_locations,
            commands::add_index_location,
            commands::rescan_file_index,
            commands::set_index_location_enabled,
            commands::update_index_location_exclusions,
            commands::remove_index_location,
            commands::apply_recommended_index_locations,
            commands::execute_item_action,
            commands::execute_path_action,
            commands::show_shell_context_menu,
            commands::get_integration_status,
            commands::get_recent_folders,
            commands::quick_switch_open_recent,
            commands::quick_switch_cancel_recent,
            commands::explorer_filter_state,
            commands::explorer_filter_query,
            commands::explorer_filter_activate,
            commands::explorer_filter_close
        ])
        .setup(move |app| {
            tray::init(app.handle())?;
            if let Err(error) = integration::create_toast_window(app.handle()) {
                tracing::warn!(message = %error, "toast window unavailable");
            }
            if let Err(error) = integration::create_popup_window(app.handle()) {
                tracing::warn!(message = %error, "filter popup unavailable");
            }
            let failures = hotkeys.apply_best_effort(&trigger::PluginRegistrar(app.handle()), &startup_settings);
            for failure in &failures {
                tracing::warn!(message = %failure, "hotkey registration failed");
            }
            integration.set_hotkey_errors(failures);
            // M4.3 wiring only; the hook is installed by apply_settings when
            // a hook switch is on (both on by default).
            integration.attach(app.handle());
            integration.apply_settings(&startup_settings.integration);
            let file_index = Arc::clone(&file_index);
            std::thread::spawn(move || {
                if let Err(error) = indexer::refresh_default_applications(&paths_for_index) {
                    tracing::warn!(kind = error.kind(), message = %error, "application index refresh failed");
                }
                if let Err(first_error) = file_index.start_saved_locations() {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    if let Err(error) = file_index.start_saved_locations() {
                        tracing::warn!(
                            kind = error.kind(),
                            first = %first_error,
                            message = %error,
                            "file index startup failed"
                        );
                    }
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Tauri 应用运行失败");
}
