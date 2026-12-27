use seelen_core::system_state::BackupStatus;

/// Cloud backup sync is disabled in MacDock-Win.
pub fn start_backup_sync() {}

impl crate::tauri_handlers::Handlers {
    pub fn get_backup_status() -> BackupStatus {
        super::application::get_backup_status()
    }
}
