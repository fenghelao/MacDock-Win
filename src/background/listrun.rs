mod windows;

use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::LazyLock,
    time::Duration,
};

use seelen_core::system_state::{SysTrayIcon, SystrayIconAction};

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
