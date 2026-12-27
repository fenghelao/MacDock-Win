use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};

use notify_debouncer_full::{
    DebounceEventResult, Debouncer, NoCache, new_debouncer_opt,
    notify::{self, ReadDirectoryChangesWatcher, RecursiveMode},
};
use seelen_core::system_state::FolderType;
use tauri::Manager;

use crate::{
    app::get_app_handle,
    error::Result,
    system_modules::user_folders::domain::{
        UserFoldersEvent, UserFoldersSystem, is_relevant_watched_path, max_scan_depth,
    },
};

const WATCHER_DEBOUNCE: Duration = Duration::from_secs(1);
const WATCHER_TICK_RATE: Duration = Duration::from_millis(500);

pub struct WindowsUserFolders {
    /// Single debouncer shared across all watched user folders without `FileIdMap`
    /// crawling every subtree on startup.
    watcher: Option<Debouncer<ReadDirectoryChangesWatcher, NoCache>>,
}

impl UserFoldersSystem for WindowsUserFolders {
    fn create() -> Self {
        Self { watcher: None }
    }

    fn init<F>(&mut self, folders: &[(FolderType, PathBuf)], on_event: F) -> Result<()>
    where
        F: Fn(UserFoldersEvent) + Send + Sync + 'static,
    {
        let on_event = Arc::new(on_event);
        let watched = Arc::new(folders.to_vec());
        let watched_for_cb = Arc::clone(&watched);

        let mut debouncer = new_debouncer_opt(
            WATCHER_DEBOUNCE,
            Some(WATCHER_TICK_RATE),
            move |result: DebounceEventResult| match result {
                Ok(events) => {
                    let mut changed = HashSet::new();
                    for event in events {
                        for event_path in &event.paths {
                            for (folder, base_path) in watched_for_cb.iter() {
                                if event_path.starts_with(base_path)
                                    && is_relevant_watched_path(base_path, *folder, event_path)
                                {
                                    changed.insert(*folder);
                                }
                            }
                        }
                    }
                    for folder in changed {
                        on_event(UserFoldersEvent::FolderChanged { folder });
                    }
                }
                Err(errors) => log::error!("Folder Watcher Error: {errors:?}"),
            },
            NoCache,
            notify::Config::default(),
        )?;

        for (folder, path) in watched.iter() {
            let mode = if max_scan_depth(*folder) <= 1 {
                RecursiveMode::NonRecursive
            } else {
                RecursiveMode::Recursive
            };
            if let Err(err) = debouncer.watch(path, mode) {
                log::error!("Failed to watch user folder {folder:?} ({path:?}): {err:?}");
            }
        }
        self.watcher = Some(debouncer);
        Ok(())
    }

    fn folder_path(&self, folder: FolderType) -> Option<PathBuf> {
        let resolver = get_app_handle().path();
        match folder {
            FolderType::Recent => {
                Some(resolver.data_dir().ok()?.join("Microsoft\\Windows\\Recent"))
            }
            FolderType::Desktop => resolver.desktop_dir().ok(),
            FolderType::Downloads => resolver.download_dir().ok(),
            FolderType::Documents => resolver.document_dir().ok(),
            FolderType::Pictures => resolver.picture_dir().ok(),
            FolderType::Videos => resolver.video_dir().ok(),
            FolderType::Music => resolver.audio_dir().ok(),
        }
    }
}
