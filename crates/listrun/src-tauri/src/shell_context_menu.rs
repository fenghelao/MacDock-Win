//! Native file menus. All interfaces and menu messages stay on the UI STA.
#[cfg(windows)]
mod platform {
    use std::{ffi::c_void, mem::size_of, ptr::null_mut};
    use windows::{
        core::{w, Interface, PCSTR, PCWSTR},
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
            System::{
                Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED},
                LibraryLoader::GetModuleHandleW,
            },
            UI::{
                Shell::{
                    Common::ITEMIDLIST, IContextMenu, IContextMenu2, IContextMenu3, IShellFolder,
                    SHBindToParent, SHParseDisplayName, CMF_NORMAL, CMINVOKECOMMANDINFO,
                },
                WindowsAndMessaging::*,
            },
        },
    };

    struct Com;
    impl Com {
        fn init() -> windows::core::Result<Self> {
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            }
            Ok(Self)
        }
    }
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    struct Pidl(*mut ITEMIDLIST);
    impl Drop for Pidl {
        fn drop(&mut self) {
            unsafe {
                CoTaskMemFree(Some(self.0.cast()));
            }
        }
    }
    struct Menu(HMENU);
    impl Drop for Menu {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyMenu(self.0);
            }
        }
    }
    struct Host(HWND);
    impl Drop for Host {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    struct Messages {
        second: Option<IContextMenu2>,
        third: Option<IContextMenu3>,
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // The pointer is installed after creation and removed before destruction;
        // TrackPopupMenu dispatches synchronously while its stack owner is alive.
        let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Messages;
        if !pointer.is_null()
            && matches!(
                msg,
                WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
            )
        {
            let messages = &*pointer;
            if let Some(menu) = &messages.third {
                let mut result = LRESULT(0);
                if menu.HandleMenuMsg2(msg, wp, lp, Some(&mut result)).is_ok() {
                    return result;
                }
            } else if let Some(menu) = &messages.second {
                if menu.HandleMenuMsg(msg, wp, lp).is_ok() {
                    return LRESULT(0);
                }
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    fn populate(path: &str, owner: HWND) -> windows::core::Result<(IContextMenu, Menu)> {
        populate_with_flags(path, owner, CMF_NORMAL)
    }

    fn populate_with_flags(
        path: &str,
        owner: HWND,
        flags: u32,
    ) -> windows::core::Result<(IContextMenu, Menu)> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let mut absolute = Pidl(null_mut());
            SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut absolute.0, 0, None)?;
            let mut child = null_mut();
            let folder: IShellFolder = SHBindToParent(absolute.0, Some(&mut child))?;
            let context: IContextMenu = folder.GetUIObjectOf(owner, &[child.cast_const()], None)?;
            let menu = Menu(CreatePopupMenu()?);
            context.QueryContextMenu(menu.0, 0, 1, 0x7fff, flags).ok()?;
            Ok((context, menu))
        }
    }

    pub fn show(path: &str, owner: isize) -> windows::core::Result<()> {
        let _com = Com::init()?;
        let owner = HWND(owner as *mut c_void);
        let (context, menu) = populate(path, owner)?;
        let messages = Messages {
            second: context.cast().ok(),
            third: context.cast().ok(),
        };
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            // Re-registering the same class is harmless; the first registration
            // lasts for the process, and every invocation owns a separate window.
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                lpszClassName: w!("ListrunShellMenu"),
                ..Default::default()
            });
            let host = Host(CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("ListrunShellMenu"),
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                Some(instance),
                None,
            )?);
            SetWindowLongPtrW(host.0, GWLP_USERDATA, &messages as *const Messages as isize);
            let mut point = POINT::default();
            GetCursorPos(&mut point)?;
            // TrackPopupMenu requires its owner to be the foreground window.
            // This zero-size tool window receives shell messages without drawing
            // over the WebView or replacing Tauri's own window procedure.
            let _ = ShowWindow(host.0, SW_SHOWNOACTIVATE);
            let _ = SetForegroundWindow(host.0);
            let command = TrackPopupMenu(
                menu.0,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                point.x,
                point.y,
                None,
                host.0,
                None,
            )
            .0;
            SetWindowLongPtrW(host.0, GWLP_USERDATA, 0);
            // Ensure clicking outside dismisses the menu on subsequent uses too.
            let _ = PostMessageW(Some(host.0), WM_NULL, WPARAM(0), LPARAM(0));
            if GetForegroundWindow() == host.0 {
                let _ = SetForegroundWindow(owner);
            }
            if command > 0 {
                context.InvokeCommand(&CMINVOKECOMMANDINFO {
                    cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                    hwnd: owner,
                    lpVerb: PCSTR((command - 1) as usize as *const u8),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                })?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::UI::Shell::CMF_DEFAULTONLY;
        #[test]
        fn shell_populates_unicode_file_and_directory_menus_without_invoking_actions() {
            // Dedicated STA: Rust's test threads may have another apartment type.
            std::thread::spawn(|| {
                let _com = Com::init().unwrap();
                let directory = tempfile::tempdir().unwrap();
                let file = directory.path().join("测试 English.txt");
                std::fs::write(&file, "fixture").unwrap();
                for path in [directory.path(), file.as_path()] {
                    // Use CMF_DEFAULTONLY so headless tests do not load third-party
                    // Explorer shell extensions that can hang during QueryContextMenu.
                    let (_, menu) = populate_with_flags(
                        &path.to_string_lossy(),
                        HWND::default(),
                        CMF_DEFAULTONLY,
                    )
                    .unwrap();
                    assert!(unsafe { GetMenuItemCount(Some(menu.0)) } > 0);
                }
            })
            .join()
            .unwrap();
        }
    }
}

#[cfg(windows)]
pub fn show(path: &str, owner: isize) -> crate::error::AppResult<()> {
    platform::show(path, owner)
        .map_err(|error| crate::error::AppError::State(format!("Windows shell menu: {error}")))
}
