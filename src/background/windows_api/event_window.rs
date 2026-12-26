use seelen_core::state::shortcuts::ResolvedShortcut;
use slu_utils::windows::WindowsString;
use std::{
    cell::Cell,
    sync::atomic::{AtomicIsize, AtomicU32, Ordering},
};
use win_hotkeys::VKey;
use windows::Win32::{
    Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        DataExchange::AddClipboardFormatListener,
        Power::RegisterSuspendResumeNotification,
        RemoteDesktop::{NOTIFY_FOR_ALL_SESSIONS, WTSRegisterSessionNotification},
    },
    UI::{
        Input::KeyboardAndMouse::{
            HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
            RegisterHotKey, UnregisterHotKey,
        },
        Shell::{
            Common::ITEMIDLIST, SHCNRF_SOURCE, SHChangeNotifyEntry, SHChangeNotifyRegister,
            SHGetSpecialFolderLocation,
        },
        WindowsAndMessaging::{
            ChangeWindowMessageFilterEx, CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE,
            DefWindowProcW, DispatchMessageW, GetMessageW, MSG, MSGFLT_ALLOW, PostQuitMessage,
            RegisterClassW, RegisterShellHookWindow, RegisterWindowMessageW, TranslateMessage,
            WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_HOTKEY,
            WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
        },
    },
};

use crate::{
    error::{AppError, Result, ResultLogExt, WindowsResultExt},
    event_manager,
    platform::{session, shell},
    utils::spawn_named_thread,
    widgets::manager::WIDGET_MANAGER,
};

use super::WindowsApi;

pub static WM_SHELLHOOKMESSAGE: AtomicU32 = AtomicU32::new(u32::MAX);
// pub const HSHELL_FULLSCREEN_ENTER: u32 = 53;
// pub const HSHELL_FULLSCREEN_EXIT: u32 = 54;

pub static BACKGROUND_HWND: AtomicIsize = AtomicIsize::new(0);

/// Window message sent to the background window when the recycle bin state changes.
pub const WM_TRASH_BIN_NOTIFY: u32 = WM_APP + 100;
const WM_SET_SCREENSHOT_SHORTCUT: u32 = WM_APP + 101;
const SCREENSHOT_HOTKEY_ID: i32 = 1;
const SCREENSHOT_ALLOW_FALLBACK: usize = 1 << 16;
const DEFAULT_SCREENSHOT: (HOT_KEY_MODIFIERS, u32) =
    (HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), b'A' as u32);
const FALLBACK_SCREENSHOT: (HOT_KEY_MODIFIERS, u32) = (
    HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0),
    b'A' as u32,
);

thread_local! {
    static SCREENSHOT_HOTKEY: Cell<Option<(HOT_KEY_MODIFIERS, u32)>> = const { Cell::new(None) };
}

/// CSIDL for the Recycle Bin virtual folder.
const CSIDL_BITBUCKET: i32 = 0x000a;
/// SHCNRF_ShellLevel
const SHCNRF_SHELL_LEVEL: SHCNRF_SOURCE = SHCNRF_SOURCE(0x0002);
/// SHCNE_ALLEVENTS
const SHCNE_ALL_EVENTS: i32 = 0x7FFFFFFF_u32 as i32;

pub struct BgWindowProc {}

event_manager!(BgWindowProc, (u32, usize, isize));

impl BgWindowProc {
    /// will lock until the window is closed
    unsafe fn _create_background_window(done: &crossbeam_channel::Sender<()>) -> Result<()> {
        unsafe {
            let title = WindowsString::from("Seelen UI Background Window");
            let class = WindowsString::from("SeelenBackgroundWindow");

            let h_module = WindowsApi::module_handle_w()?;

            let wnd_class = WNDCLASSW {
                lpfnWndProc: Some(Self::window_proc),
                hInstance: h_module.into(),
                lpszClassName: class.as_pcwstr(),
                ..Default::default()
            };

            RegisterClassW(&wnd_class);

            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class.as_pcwstr(),
                title.as_pcwstr(),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(wnd_class.hInstance),
                None,
            )?;

            let handle: isize = hwnd.0 as isize;
            BACKGROUND_HWND.store(handle, Ordering::Relaxed);

            // register window to recieve shell events
            {
                RegisterShellHookWindow(hwnd).ok().filter_fake_error()?;
                let msg = WindowsString::from("SHELLHOOK");
                WM_SHELLHOOKMESSAGE
                    .store(RegisterWindowMessageW(msg.as_pcwstr()), Ordering::Relaxed);
            }

            // https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registersuspendresumenotification
            let _resume_suspend_handle =
                RegisterSuspendResumeNotification(hwnd.into(), DEVICE_NOTIFY_WINDOW_HANDLE)?;

            // Register for session change notifications (lock/unlock, user switch, etc.)
            // This is critical for pausing background threads when session is not interactive
            WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_ALL_SESSIONS)?;
            slu_ipc::app::current_session_id()
                .map_err(AppError::from)
                .and_then(Self::refresh_interactive_state)
                .log_error();

            // Register to receive WM_CLIPBOARDUPDATE whenever the clipboard content
            // changes. This is the reliable, package-identity-independent way to detect
            // clipboard changes; the WinRT `Clipboard.ContentChanged` event does not
            // fire for unpackaged Win32 apps like this one.
            //
            // If this process ever runs elevated, UIPI blocks WM_CLIPBOARDUPDATE from
            // lower-integrity processes (e.g. a normal copy in Notepad) unless we
            // explicitly allow it through the message filter.
            match AddClipboardFormatListener(hwnd) {
                Ok(()) => log::debug!("[event_window] registered clipboard format listener"),
                Err(e) => log::error!("[event_window] AddClipboardFormatListener failed: {e}"),
            }
            ChangeWindowMessageFilterEx(hwnd, WM_CLIPBOARDUPDATE, MSGFLT_ALLOW, None).log_error();

            // Register for shell change notifications so that WM_TRASH_BIN_NOTIFY is sent
            // to the background window whenever the recycle bin contents change.
            register_shell_notifications(hwnd);

            done.send(())?;
            let mut msg = MSG::default();

            loop {
                match GetMessageW(&mut msg, Some(hwnd), 0, 0).0 {
                    -1 => return Err(windows::core::Error::from_thread().into()),
                    0 => return Ok(()),
                    _ => {}
                }
                // A zero result means no character message was generated.
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn refresh_interactive_state(session_id: u32) -> Result<()> {
        // A desktop can be active through RDP while the physical console is in another session.
        let is_interactive = !session::is_locked() && session::is_connected(session_id)?;
        log::info!("Session {session_id} is interactive: {is_interactive}");

        let previous = session::set_interactive(is_interactive);
        if !previous && is_interactive {
            crate::system_modules::monitors::MonitorManager::request_refresh_after_resume();
            // reload all pods webviews on session resume
            std::thread::spawn(move || {
                WIDGET_MANAGER.deployments.for_each(|(_, deployment)| {
                    deployment.pods.for_each(|(_, pod)| {
                        pod.soft_restart();
                    });
                });
            });
        }
        Ok(())
    }

    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        unsafe {
            if msg == WM_DESTROY {
                update_screenshot_hotkey(hwnd, None, false).log_error();
                PostQuitMessage(0);
                return LRESULT(0);
            }

            if msg == WM_SET_SCREENSHOT_SHORTCUT {
                let key = l_param.0 as u32;
                let modifiers = HOT_KEY_MODIFIERS((w_param.0 & !SCREENSHOT_ALLOW_FALLBACK) as u32);
                let binding = (key != 0).then_some((modifiers, key));
                let allow_fallback = w_param.0 & SCREENSHOT_ALLOW_FALLBACK != 0;
                if let Err(err) = update_screenshot_hotkey(hwnd, binding, allow_fallback) {
                    log::warn!("Could not register the region screenshot shortcut: {err}");
                }
                return LRESULT(0);
            }

            if msg == WM_HOTKEY && w_param.0 == SCREENSHOT_HOTKEY_ID as usize {
                let matches_current = SCREENSHOT_HOTKEY.get().is_some_and(|(modifiers, key)| {
                    let event = l_param.0 as u32;
                    let event_modifiers = event & 0xFFFF & !MOD_NOREPEAT.0;
                    event >> 16 == key && event_modifiers == modifiers.0
                });
                if matches_current && session::is_interactive() {
                    spawn_named_thread("Region Screenshot", || {
                        shell::open_screenshot().log_error()
                    });
                }
                return LRESULT(0);
            }

            // Handle session change notifications to pause background processing
            // when the session is locked or user switches
            if msg == WM_WTSSESSION_CHANGE
                && slu_ipc::app::current_session_id().is_ok_and(|id| id == l_param.0 as u32)
            {
                log::trace!(
                    "Session change event received: w_param={}, l_param={}",
                    w_param.0,
                    l_param.0
                );

                match w_param.0 as u32 {
                    WTS_SESSION_LOCK => {
                        session::set_locked(true);
                        log::info!("Session locked");
                    }
                    WTS_SESSION_UNLOCK => {
                        session::set_locked(false);
                        log::info!("Session unlocked");
                    }
                    _ => {}
                }

                Self::refresh_interactive_state(l_param.0 as u32).log_error();
            }

            Self::send((msg, w_param.0, l_param.0));
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
    }
}

/// Registers shell change notifications for the Recycle Bin on the background window.
/// When the recycle bin contents change, Windows sends `WM_TRASH_BIN_NOTIFY` to `hwnd`,
/// which is then broadcast to all `subscribe_to_background_window` subscribers.
unsafe fn register_shell_notifications(hwnd: HWND) {
    unsafe {
        let pidl: *mut ITEMIDLIST =
            SHGetSpecialFolderLocation(None, CSIDL_BITBUCKET).unwrap_or(std::ptr::null_mut());

        let entry = SHChangeNotifyEntry {
            pidl,
            fRecursive: true.into(),
        };

        SHChangeNotifyRegister(
            hwnd,
            SHCNRF_SHELL_LEVEL,
            SHCNE_ALL_EVENTS,
            WM_TRASH_BIN_NOTIFY,
            1,
            &entry,
        );
    }
}

/// the objective with this window is having a thread that will receive window events
/// and propagate them across the application (common events are keyboard, power, display, etc)
pub fn create_background_window() -> Result<()> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    spawn_named_thread("Background Window", move || {
        log::trace!("Creating background window...");
        unsafe { BgWindowProc::_create_background_window(&tx) }.log_error();
    });
    rx.recv()?;
    log::trace!("Background window created");
    Ok(())
}

pub fn subscribe_to_background_window<F>(callback: F)
where
    F: Fn(u32, usize, isize) -> Result<()> + Send + Sync + 'static,
{
    BgWindowProc::subscribe(move |arg| {
        callback(arg.0, arg.1, arg.2).log_error();
    });
}

/// Updates the global screenshot registration on the thread that owns the window.
pub fn set_screenshot_shortcut(keys: &[String], shortcuts: &[ResolvedShortcut]) -> Result<()> {
    let handle = BACKGROUND_HWND.load(Ordering::Relaxed);
    if handle == 0 {
        return Ok(());
    }
    let binding = if keys.is_empty() {
        None
    } else {
        match parse_screenshot_hotkey(keys) {
            Ok(binding) => Some(binding),
            Err(err) => {
                log::warn!("Invalid region screenshot shortcut: {err}");
                None
            }
        }
    };
    let allow_fallback = binding == Some(DEFAULT_SCREENSHOT)
        && !shortcuts.iter().any(|shortcut| {
            parse_screenshot_hotkey(&shortcut.keys).ok() == Some(FALLBACK_SCREENSHOT)
        });
    let (modifiers, key) = binding.unwrap_or((HOT_KEY_MODIFIERS(0), 0));
    let options = if allow_fallback {
        modifiers.0 as usize | SCREENSHOT_ALLOW_FALLBACK
    } else {
        modifiers.0 as usize
    };
    WindowsApi::post_message(
        HWND(handle as _),
        WM_SET_SCREENSHOT_SHORTCUT,
        options,
        key as isize,
    )
}

fn parse_screenshot_hotkey(keys: &[String]) -> Result<(HOT_KEY_MODIFIERS, u32)> {
    let mut modifiers = HOT_KEY_MODIFIERS(0);
    let mut trigger = None;
    for name in keys {
        let key = VKey::from_keyname(name)?;
        if key.is_control_key() {
            modifiers |= MOD_CONTROL;
        } else if key.is_menu_key() {
            modifiers |= MOD_ALT;
        } else if key.is_shift_key() {
            modifiers |= MOD_SHIFT;
        } else if key.is_windows_key() {
            modifiers |= MOD_WIN;
        } else if trigger.replace(u32::from(key.to_vk_code())).is_some() {
            return Err("The region screenshot shortcut supports one non-modifier key".into());
        }
    }
    match trigger {
        Some(key) if key != 0 && modifiers.0 != 0 => Ok((modifiers, key)),
        _ => Err("The region screenshot shortcut requires a modifier and a trigger key".into()),
    }
}

fn update_screenshot_hotkey(
    hwnd: HWND,
    binding: Option<(HOT_KEY_MODIFIERS, u32)>,
    allow_fallback: bool,
) -> Result<()> {
    let current = SCREENSHOT_HOTKEY.get();
    if current == binding {
        return Ok(());
    }
    if current.is_some() {
        unsafe { UnregisterHotKey(Some(hwnd), SCREENSHOT_HOTKEY_ID)? };
        SCREENSHOT_HOTKEY.set(None);
    }
    let Some((modifiers, key)) = binding else {
        return Ok(());
    };
    let register = |modifiers, key| unsafe {
        RegisterHotKey(
            Some(hwnd),
            SCREENSHOT_HOTKEY_ID,
            modifiers | MOD_NOREPEAT,
            key,
        )
    };
    let active = match register(modifiers, key) {
        Ok(()) => (modifiers, key),
        Err(err)
            if allow_fallback && err.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() =>
        {
            register(FALLBACK_SCREENSHOT.0, FALLBACK_SCREENSHOT.1)?;
            log::info!("Ctrl+Alt+A is in use; region screenshot is available on Ctrl+Alt+Shift+A");
            FALLBACK_SCREENSHOT
        }
        Err(err) => return Err(err.into()),
    };
    SCREENSHOT_HOTKEY.set(Some(active));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_hotkey_normalizes_modifier_aliases() {
        let keys = ["RAlt", "LCtrl", "A"].map(String::from);
        assert_eq!(
            parse_screenshot_hotkey(&keys).unwrap(),
            (MOD_CONTROL | MOD_ALT, u32::from(b'A'))
        );
    }

    #[test]
    fn screenshot_hotkey_requires_one_trigger_and_at_least_one_modifier() {
        assert!(parse_screenshot_hotkey(&["Ctrl", "Alt"].map(String::from)).is_err());
        assert!(parse_screenshot_hotkey(&["A"].map(String::from)).is_err());
        assert!(parse_screenshot_hotkey(&["Ctrl", "A", "B"].map(String::from)).is_err());
    }
}
