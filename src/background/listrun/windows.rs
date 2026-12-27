use std::{io::ErrorKind, path::Path};

use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE},
};

use crate::error::Result;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_ENTRY: &str = "Listrun";

pub fn remove_redundant_startup(executable: &Path) -> Result<bool> {
    let run = match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey_with_flags(RUN_KEY, KEY_QUERY_VALUE | KEY_SET_VALUE)
    {
        Ok(key) => key,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let value: String = match run.get_value(STARTUP_ENTRY) {
        Ok(value) => value,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !same_path(Path::new(value.trim().trim_matches('"')), executable) {
        return Ok(false);
    }
    run.delete_value(STARTUP_ENTRY)?;
    Ok(true)
}

pub fn same_path(first: &Path, second: &Path) -> bool {
    let first = first.to_string_lossy();
    let second = second.to_string_lossy();
    first
        .trim_start_matches(r"\\?\")
        .eq_ignore_ascii_case(second.trim_start_matches(r"\\?\"))
}

pub fn signal_open_settings() -> bool {
    use windows::{
        Win32::{
            Foundation::CloseHandle,
            System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent},
        },
        core::w,
    };

    let Ok(event) = (unsafe {
        OpenEventW(
            EVENT_MODIFY_STATE,
            false,
            w!("Local\\com.listrun.app.open_settings"),
        )
    }) else {
        return false;
    };
    let signaled = unsafe { SetEvent(event) }.is_ok();
    let _ = unsafe { CloseHandle(event) };
    signaled
}
