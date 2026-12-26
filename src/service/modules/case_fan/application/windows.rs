use std::{env, io, path::PathBuf};

use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

use crate::{
    case_fan_control::{CaseFanChannel, Status, control},
    error::Result,
};

use super::super::domain::CaseFanSystem;

const BIOS_KEY: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
const SUPPORTED_BOARD_MANUFACTURER: &str = "Micro-Star International Co., Ltd.";
const SUPPORTED_BOARD_PRODUCT: &str = "MPG Z690 EDGE TI WIFI (MS-7D31)";
const SETTINGS_KEY: &str = r"Software\MacDock-Win\CaseFan";
const ENABLED_VALUE: &str = "Enabled";
const HELPER: &str = "static/hardware-monitor/MacDock.HardwareMonitor.exe";
const CASE_FAN: CaseFanChannel<'static> = CaseFanChannel {
    control_id: "/lpc/nct6687d/0/control/1",
    fan_id: "/lpc/nct6687d/0/fan/1",
    temperature_id: "/intelcpu/0/temperature/18",
    required_temperature_name: Some("CPU Package"),
};

pub struct WindowsCaseFan {
    helper: Option<PathBuf>,
}

impl CaseFanSystem for WindowsCaseFan {
    fn create() -> Self {
        Self { helper: None }
    }

    fn init(&mut self) -> Result<bool> {
        let bios = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(BIOS_KEY)?;
        let manufacturer = bios.get_value::<String, _>("BaseBoardManufacturer")?;
        let product = bios.get_value::<String, _>("BaseBoardProduct")?;
        if !manufacturer
            .trim()
            .eq_ignore_ascii_case(SUPPORTED_BOARD_MANUFACTURER)
            || !product.trim().eq_ignore_ascii_case(SUPPORTED_BOARD_PRODUCT)
        {
            return Ok(false);
        }

        let exe = env::current_exe()?;
        let helper = exe
            .parent()
            .ok_or("Could not locate the service directory")?
            .join(HELPER);
        if !helper.is_file() {
            return Err("The bundled hardware monitor is missing".into());
        }
        self.helper = Some(helper);
        Ok(true)
    }

    fn load_enabled(&self) -> Result<bool> {
        let value = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(SETTINGS_KEY)
            .and_then(|key| key.get_value::<u32, _>(ENABLED_VALUE));
        match value {
            Ok(value) => Ok(value == 1),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    fn store_enabled(&self, enabled: bool) -> Result<()> {
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(SETTINGS_KEY)?;
        key.set_value(ENABLED_VALUE, &u32::from(enabled))?;
        Ok(())
    }

    fn run(
        &self,
        mut should_stop: impl FnMut() -> bool,
        mut on_status: impl FnMut(Status),
    ) -> std::result::Result<(), String> {
        let helper = self
            .helper
            .as_deref()
            .ok_or("The bundled hardware monitor is unavailable")?;
        control(
            helper,
            &CASE_FAN,
            || Ok(should_stop()),
            |status| {
                on_status(status);
                Ok(())
            },
        )
        .map_err(|error| error.to_string())
    }
}
