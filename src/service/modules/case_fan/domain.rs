use crate::{case_fan_control::Status, error::Result};

pub trait CaseFanSystem: Sized + Send + Sync + 'static {
    fn create() -> Self;
    fn init(&mut self) -> Result<bool>;
    fn load_enabled(&self) -> Result<bool>;
    fn store_enabled(&self, enabled: bool) -> Result<()>;
    fn run(
        &self,
        should_stop: impl FnMut() -> bool,
        on_status: impl FnMut(Status),
    ) -> std::result::Result<(), String>;
}
