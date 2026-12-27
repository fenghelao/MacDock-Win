mod windows;

use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::LazyLock,
    time::Duration,
};

use seelen_core::system_state::{ListRunStatus, SysTrayIcon, SystrayIconAction};

use crate::{
    error::{Result, ResultLogExt},
    platform::{
        shell,
        window::{Window, WindowState},
    },
    system_modules::system_tray::SystemTrayManager,
    utils::{constants::SEELEN_COMMON, lock_free::TracedMutex},
    widgets::permissions::{WidgetPerm, request_widget_permission},
};

const EXECUTABLE_NAME: &str = "listrun.exe";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const STARTUP_RETRY: Duration = Duration::from_millis(100);
static PROCESS: LazyLock<TracedMutex<Option<Child>>> = LazyLock::new(|| TracedMutex::new(None));

pub fn start_bundled() {
    let path = bundled_executable();
    if path.is_file() {
        std::thread::spawn(move || {
            launch_if_needed(&path).log_error();
            let deadline = std::time::Instant::now() + STARTUP_TIMEOUT;
            while std::time::Instant::now() < deadline {
                match windows::remove_redundant_startup(&path) {
                    Ok(true) => break,
                    Ok(false) => std::thread::sleep(STARTUP_RETRY),
                    Err(error) => {
                        log::warn!("Could not remove ListRun's own startup entry: {error}");
                        break;
                    }
                }
            }
        });
    }
}

pub fn stop_bundled() -> Result<()> {
    let Some(mut child) = PROCESS.lock().take() else {
        return Ok(());
    };
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
    }
    windows::remove_redundant_startup(&bundled_executable()).log_error();
    Ok(())
}

impl crate::tauri_handlers::Handlers {
    pub async fn open_list_run(webview: tauri::WebviewWindow) -> Result<()> {
        request_widget_permission(&webview, WidgetPerm::Run)?;
        let path = bundled_executable();
        if let Some(icon) = list_run_icon(&path) {
            return send_open_action(icon);
        }
        if !path.is_file() {
            return shell::open("shell:AppsFolder\\com.listrun.app");
        }

        launch_if_needed(&path)?;
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if let Some(window) = bundled_search_window(&path)? {
                windows::remove_redundant_startup(&path).log_error();
                if window.is_visible() && window.is_focused() {
                    return window.set_state_async(WindowState::Hidden);
                }
                window.set_state(WindowState::Shown)?;
                window.focus()?;
                log::debug!("Opened bundled ListRun search");
                return Ok(());
            }
            tokio::time::sleep(STARTUP_RETRY).await;
        }
        Err("ListRun did not create its search window within the startup timeout".into())
    }

    pub async fn open_list_run_settings(webview: tauri::WebviewWindow) -> Result<()> {
        request_widget_permission(&webview, WidgetPerm::Run)?;
        let path = bundled_executable();
        if !path.is_file() {
            return shell::open("shell:AppsFolder\\com.listrun.app");
        }

        launch_if_needed(&path)?;
        let deadline = tokio::time::Instant::now() + STARTUP_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if let Some(window) = bundled_search_window(&path)?
                && windows::signal_open_settings()
            {
                windows::remove_redundant_startup(&path).log_error();
                window.set_state(WindowState::Shown)?;
                window.focus()?;
                log::debug!("Opened bundled ListRun settings");
                return Ok(());
            }
            tokio::time::sleep(STARTUP_RETRY).await;
        }
        Err("ListRun did not expose its settings event within the startup timeout".into())
    }

    pub async fn get_list_run_status(webview: tauri::WebviewWindow) -> Result<ListRunStatus> {
        let widget =
            crate::widgets::webview::WidgetWebviewLabel::try_from_raw(webview.label())?.widget_id;
        if widget != seelen_core::resource::WidgetId::known_settings()
            && widget != seelen_core::resource::WidgetId::known_toolbar()
        {
            return Err("Only Settings and the toolbar can read ListRun status".into());
        }
        let path = bundled_executable();
        let available = path.is_file();
        let running = available
            && (bundled_search_window(&path).ok().flatten().is_some()
                || list_run_icon(&path).is_some());
        let settings_text = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("Listrun").join("settings.json"))
            .and_then(|file| std::fs::read_to_string(file).ok());
        let (search_hotkey, quick_switch_hotkey, explorer_filter_hotkey, double_ctrl, indexed) =
            parse_listrun_settings(settings_text.as_deref());
        Ok(ListRunStatus {
            available,
            running,
            search_hotkey,
            quick_switch_hotkey,
            explorer_filter_hotkey,
            double_ctrl,
            indexed_directories: indexed,
        })
    }
}

fn parse_listrun_settings(json_text: Option<&str>) -> (String, String, String, bool, usize) {
    let default_search = "Alt+Space".to_string();
    let default_quick = "Ctrl+G".to_string();
    let default_filter = "Ctrl+F".to_string();
    let Some(value) =
        json_text.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
    else {
        return (default_search, default_quick, default_filter, true, 0);
    };
    let search_hotkey = value
        .get("hotkey")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or(default_search);
    let integration = value.get("integration");
    let quick_switch_hotkey = integration
        .and_then(|i| i.get("quick_switch_hotkey"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or(default_quick);
    let explorer_filter_hotkey = integration
        .and_then(|i| i.get("explorer_filter_hotkey"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or(default_filter);
    let double_ctrl = integration
        .and_then(|i| i.get("double_ctrl"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let indexed = value
        .get("index_directories")
        .and_then(|v| v.as_array())
        .map(Vec::len)
        .unwrap_or(0);
    (
        search_hotkey,
        quick_switch_hotkey,
        explorer_filter_hotkey,
        double_ctrl,
        indexed,
    )
}

fn bundled_executable() -> PathBuf {
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        let sibling = dir.join(EXECUTABLE_NAME);
        if sibling.is_file() {
            return sibling;
        }
    }
    SEELEN_COMMON.app_resource_dir().join(EXECUTABLE_NAME)
}

fn launch_if_needed(path: &Path) -> Result<()> {
    // An existing standalone instance uses the same ListRun database.
    if bundled_search_window(path)?.is_some() || list_run_icon(path).is_some() {
        return Ok(());
    }

    let mut process = PROCESS.lock();
    if let Some(child) = process.as_mut()
        && child.try_wait()?.is_none()
    {
        return Ok(());
    }

    let child = Command::new(path).spawn()?;
    log::info!("Started bundled ListRun (PID {})", child.id());
    *process = Some(child);
    Ok(())
}

fn bundled_search_window(path: &Path) -> Result<Option<Window>> {
    Ok(Window::enumerate()?.into_iter().find(|window| {
        window.title().eq_ignore_ascii_case("ListRun")
            && window
                .process()
                .exe_path()
                .is_ok_and(|exe| windows::same_path(&exe, path))
    }))
}

fn list_run_icon(bundled_path: &Path) -> Option<SysTrayIcon> {
    let mut icons = SystemTrayManager::instance()
        .icons()
        .into_iter()
        .filter(|icon| {
            icon.is_visible
                && icon.window_handle.is_some()
                && icon.uid.is_some()
                && icon.callback_message.is_some_and(|message| message != 0)
                && icon
                    .executable_path
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(EXECUTABLE_NAME))
        });
    // Prefer the copy that ships with MacDock-Win if more than one icon is present.
    let first = icons.next()?;
    if first.executable_path.eq(bundled_path) {
        return Some(first);
    }
    icons
        .find(|icon| icon.executable_path.eq(bundled_path))
        .or(Some(first))
}

fn send_open_action(icon: SysTrayIcon) -> Result<()> {
    SystemTrayManager::instance().send_action(&icon.session_id, &SystrayIconAction::LeftClick)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_listrun_settings_with_fallbacks() {
        assert_eq!(
            parse_listrun_settings(None),
            (
                "Alt+Space".to_string(),
                "Ctrl+G".to_string(),
                "Ctrl+F".to_string(),
                true,
                0
            )
        );
        let sample = r#"{
            "hotkey": "Ctrl+Alt+Space",
            "index_directories": ["C:\\Work", "D:\\Docs"],
            "integration": {
                "quick_switch_hotkey": "Ctrl+Shift+G",
                "explorer_filter_hotkey": "Ctrl+Shift+F",
                "double_ctrl": false
            }
        }"#;
        assert_eq!(
            parse_listrun_settings(Some(sample)),
            (
                "Ctrl+Alt+Space".to_string(),
                "Ctrl+Shift+G".to_string(),
                "Ctrl+Shift+F".to_string(),
                false,
                2
            )
        );
    }
}
