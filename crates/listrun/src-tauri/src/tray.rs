//! 系统托盘：常驻图标与菜单。

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime};

const MENU_SHOW: &str = "show";
const MENU_SETTINGS: &str = "settings";
const MENU_QUIT: &str = "quit";

pub const OPEN_SETTINGS_EVENT: &str = "search:open-settings";

/// 创建托盘图标并挂载菜单事件。
pub fn init<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, MENU_SHOW, "显示搜索窗口", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, MENU_SETTINGS, "打开设置", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, MENU_QUIT, "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &settings, &separator, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main")
        .tooltip("Listrun")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_SHOW => show_search_window(app),
            MENU_SETTINGS => show_settings_window(app),
            MENU_QUIT => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_search_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    spawn_settings_ipc_listener(app.clone());
    Ok(())
}

pub fn toggle_search_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("search") {
        if window.is_visible().unwrap_or(false) {
            let _ = window.hide();
        } else {
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

pub fn show_settings_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("search") {
        let _ = window.emit(OPEN_SETTINGS_EVENT, ());
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn show_search_window<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("search") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

#[cfg(windows)]
fn spawn_settings_ipc_listener<R: Runtime>(app: AppHandle<R>) {
    use windows::core::w;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject, INFINITE};

    let Ok(event) = (unsafe {
        CreateEventW(
            None,
            false,
            false,
            w!("Local\\com.listrun.app.open_settings"),
        )
    }) else {
        tracing::warn!("could not create open-settings IPC event");
        return;
    };
    let raw = event.0 as usize;
    let _ = std::thread::Builder::new()
        .name("listrun-settings-ipc".into())
        .spawn(move || {
            let handle = HANDLE(raw as *mut core::ffi::c_void);
            while unsafe { WaitForSingleObject(handle, INFINITE) }.0 == 0 {
                show_settings_window(&app);
            }
        });
}

#[cfg(not(windows))]
fn spawn_settings_ipc_listener<R: Runtime>(_app: AppHandle<R>) {}
