use seelen_core::system_state::BackupStatus;

/// Cloud backup endpoints (`product.seelen.io`) are disabled in MacDock-Win.
pub fn get_backup_status() -> BackupStatus {
    BackupStatus { last_sync: None }
}

/// No-op while upstream cloud sync is disabled.
pub fn on_settings_saved() {}
