use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM},
        System::LibraryLoader::{GetProcAddress, LoadLibraryW},
        UI::WindowsAndMessaging::{GetPropW, HHOOK, SetWindowsHookExW, WH_CALLWNDPROC},
    },
    core::{PCWSTR, w},
};
use windows_core::Owned;

use crate::{
    error::{Result, ResultLogExt},
    system_modules::system_tray::application::windows::util::Util,
    utils::constants::SEELEN_COMMON,
    windows_api::WindowsApi,
};

// ============================================================================
// DLL Function Types
// ============================================================================

/// Type for the GetMsgProc hook procedure exported by the DLL
type GetMsgProcFn = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

// ============================================================================
// Hook Loader Implementation
// ============================================================================

pub struct TrayHookLoader {
    // Dropping the loader disconnects the channel and lets the owner remove the hook.
    _shutdown: mpsc::Sender<()>,
}

impl TrayHookLoader {
    /// Creates a new loader, loads the DLL and installs the hook
    /// Events will be sent automatically through AppIpc
    pub fn new() -> Result<Self> {
        let (ready, initialized) = mpsc::channel();
        let (shutdown, stop) = mpsc::channel();

        // Windows removes the hook when its installing thread exits. Keep the hook
        // on its own thread even when initialization comes from a short-lived task.
        thread::Builder::new()
            .name("System Tray Hook".into())
            .spawn(move || match Self::install() {
                Ok((dll, hook)) => {
                    if ready.send(Ok(())).is_ok() {
                        Util::refresh_tray_icons().log_error();
                        Util::refresh_taskbar_buttons().log_error();
                        let _ = stop.recv();
                    }
                    drop(hook);
                    drop(dll);
                    log::info!("Tray hook unloaded");
                }
                Err(err) => {
                    let _ = ready.send(Err(err));
                }
            })?;

        initialized
            .recv_timeout(Duration::from_secs(5))
            .map_err(|err| format!("Tray hook thread failed to initialize: {err}"))??;
        Ok(Self {
            _shutdown: shutdown,
        })
    }

    fn install() -> Result<(Owned<HMODULE>, Owned<HHOOK>)> {
        let dll_path = Self::get_dll_path()?;
        let dll_handle = Self::load_dll(&dll_path)?;
        let call_msg_proc = Self::get_proc_address::<GetMsgProcFn>(*dll_handle, "CallWndProc")?;

        let shell_tray = WindowsApi::find_window(None, None, None, Some("Shell_TrayWnd"))?;
        let (_pid, thread_id) = WindowsApi::window_thread_process_id(shell_tray);
        if thread_id == 0 {
            return Err("Shell tray thread is no longer available".into());
        }
        Self::log_taskband_info(shell_tray, thread_id);

        let hook_handle = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROC,
                Some(call_msg_proc),
                Some((*dll_handle).into()),
                thread_id,
            )
            .map_err(|e| format!("Failed to install hook: {:?}", e))?
        };

        log::info!("Tray hook DLL loaded and installed successfully");

        Ok((dll_handle, unsafe { Owned::new(hook_handle) }))
    }

    /// Diagnostic: the hook is only installed on the `Shell_TrayWnd` thread, so `ITaskbarList3`
    /// messages sent to the taskband are only captured if both windows share the same thread.
    fn log_taskband_info(shell_tray: HWND, tray_thread_id: u32) {
        let taskband = HWND(unsafe { GetPropW(shell_tray, w!("TaskbandHWND")) }.0);
        if taskband.is_invalid() {
            log::warn!("TaskbandHWND prop not found on Shell_TrayWnd");
            return;
        }
        let (_pid, taskband_thread_id) = WindowsApi::window_thread_process_id(taskband);
        log::info!(
            "TaskbandHWND: {:?}, class: {:?}, same thread as Shell_TrayWnd: {}",
            taskband,
            WindowsApi::get_class(taskband),
            taskband_thread_id == tray_thread_id
        );
    }

    /// Gets the DLL path, copying it to SEELEN_COMMON temp directory to avoid
    /// permission issues with MSIX installations (WindowsApps folder is restricted)
    fn get_dll_path() -> Result<PathBuf> {
        let exe_path = std::env::current_exe()?;
        let exe_dir = exe_path
            .parent()
            .ok_or("Failed to get executable directory")?;

        // The DLL should be in the same directory as the executable
        let source_dll_path = exe_dir.join("sluhk.dll");
        if !source_dll_path.exists() {
            return Err(format!("DLL not found at: {}", source_dll_path.display()).into());
        }

        // Copy to temp directory to ensure accessibility for hooks
        // (MSIX installations in WindowsApps have restricted permissions)
        let temp_dir = SEELEN_COMMON.app_temp_dir();
        std::fs::create_dir_all(temp_dir)?;
        let target_dll_path = temp_dir.join("sluhk.dll");

        // Use read & write instead of copy to avoid encryption issues on MSIX/APPX
        // when copying across different volumes (e.g., S: to C:)
        let content = std::fs::read(&source_dll_path)?;
        // Explorer may still have the previous copy loaded when the app restarts.
        if std::fs::read(&target_dll_path).is_ok_and(|existing| existing == content) {
            return Ok(target_dll_path);
        }
        std::fs::write(&target_dll_path, content)?;
        log::info!(
            "Tray hook DLL copied from {} to {}",
            source_dll_path.display(),
            target_dll_path.display()
        );

        Ok(target_dll_path)
    }

    /// Loads the DLL into memory
    fn load_dll(path: &Path) -> Result<Owned<HMODULE>> {
        let path_wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let handle = LoadLibraryW(PCWSTR(path_wide.as_ptr()))?;
            Ok(Owned::new(handle))
        }
    }

    /// Gets the address of an exported function
    fn get_proc_address<F>(dll_handle: HMODULE, name: &str) -> Result<F> {
        let name_cstr = std::ffi::CString::new(name)
            .map_err(|e| format!("Invalid function name '{}': {}", name, e))?;

        unsafe {
            let proc_addr =
                GetProcAddress(dll_handle, windows::core::PCSTR(name_cstr.as_ptr() as _));

            match proc_addr {
                Some(addr) => Ok(std::mem::transmute_copy(&addr)),
                None => Err(format!("Failed to get proc address for: {}", name).into()),
            }
        }
    }
}
