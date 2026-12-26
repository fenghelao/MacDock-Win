use std::io;

use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

use crate::{
    case_fan_control::{Status, control},
    error::Result,
};

use super::{super::domain::CaseFanSystem, pawnio};

const BIOS_KEY: &str = r"HARDWARE\DESCRIPTION\System\BIOS";
const SUPPORTED_BOARD_MANUFACTURER: &str = "Micro-Star International Co., Ltd.";
const SUPPORTED_BOARD_PRODUCT: &str = "MPG Z690 EDGE TI WIFI (MS-7D31)";
const SETTINGS_KEY: &str = r"Software\MacDock-Win\CaseFan";
const ENABLED_VALUE: &str = "Enabled";

pub struct WindowsCaseFan;

impl CaseFanSystem for WindowsCaseFan {
    fn create() -> Self {
        Self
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

        if !pawnio::is_available() {
            return Err("PawnIO driver is not installed or accessible".into());
        }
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
        if should_stop() {
            return Ok(());
        }
        let controller = pawnio::Nct6687dController::open().map_err(|error| error.to_string())?;
        control(
            controller,
            || Ok(should_stop()),
            |status| {
                on_status(status);
                Ok(())
            },
        )
        .map_err(|error| error.to_string())
    }
}
