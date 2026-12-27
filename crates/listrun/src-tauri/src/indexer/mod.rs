//! Application indexing for the M1 search shell.

use crate::{config::AppPaths, db, error::AppResult};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub mod scanner;
pub mod watcher;

pub trait Indexer: Send + Sync {
    fn rebuild(&self, root: &Path) -> AppResult<()>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexStatus {
    pub state: String,
    pub indexed_count: usize,
    pub last_error: Option<String>,
    pub is_complete: bool,
    pub scanned_count: usize,
    pub processed_count: usize,
    pub total_count: Option<usize>,
    pub current_directory: Option<String>,
    pub completed_locations: usize,
    pub total_locations: usize,
}

impl Default for IndexStatus {
    fn default() -> Self {
        Self {
            state: "starting".into(),
            indexed_count: 0,
            last_error: None,
            is_complete: false,
            scanned_count: 0,
            processed_count: 0,
            total_count: None,
            current_directory: None,
            completed_locations: 0,
            total_locations: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IndexProgress {
    pub phase: String,
    pub scanned_count: usize,
    pub processed_count: usize,
    pub total_count: Option<usize>,
    pub current_directory: Option<String>,
}

struct LocationStatus {
    enabled: bool,
    state: String,
    count: usize,
    error: Option<String>,
    partial: bool,
    progress: IndexProgress,
}

/// Completion belongs to all enabled roots, never just the last callback.
struct IndexTracker {
    locations: BTreeMap<String, LocationStatus>,
    active: Option<String>,
}

impl IndexTracker {
    fn new(locations: &[db::LocationRecord]) -> Self {
        Self {
            locations: locations
                .iter()
                .map(|location| {
                    (
                        location.path.clone(),
                        LocationStatus {
                            enabled: location.enabled,
                            state: if location.enabled { "starting" } else { "idle" }.into(),
                            count: location.indexed_count.max(0) as usize,
                            error: None,
                            partial: false,
                            progress: IndexProgress::default(),
                        },
                    )
                })
                .collect(),
            active: None,
        }
    }

    fn update(&mut self, path: &str, state: &str, count: usize, error: Option<&str>) {
        let Some(location) = self.locations.get_mut(path) else {
            return;
        };
        location.state = state.to_owned();
        match state {
            "scanning" => {
                location.partial = false;
                location.error = None;
                location.progress = IndexProgress::default();
                self.active = Some(path.to_owned());
            }
            "watching" | "watching_with_errors" => {
                location.count = count;
                if state == "watching_with_errors" {
                    location.partial = true;
                }
                if location.partial {
                    location.state = "watching_with_errors".into();
                    if let Some(error) = error {
                        location.error = Some(error.to_owned());
                    }
                } else {
                    location.error = None;
                }
            }
            _ => {
                location.error = error.map(str::to_owned);
            }
        }
    }

    fn progress(&mut self, path: &str, progress: IndexProgress) {
        if let Some(location) = self.locations.get_mut(path) {
            location.state = progress.phase.clone();
            location.progress = progress;
            self.active = Some(path.to_owned());
        }
    }

    fn snapshot(&self) -> IndexStatus {
        let enabled = self
            .locations
            .values()
            .filter(|location| location.enabled)
            .collect::<Vec<_>>();
        let active = self
            .active
            .as_ref()
            .and_then(|path| self.locations.get(path))
            .filter(|location| {
                matches!(
                    location.state.as_str(),
                    "starting" | "scanning" | "indexing"
                )
            })
            .or_else(|| {
                enabled.iter().copied().find(|location| {
                    matches!(
                        location.state.as_str(),
                        "starting" | "scanning" | "indexing"
                    )
                })
            });
        let state = if let Some(active) = active {
            active.state.as_str()
        } else if enabled.iter().any(|location| location.state == "retrying") {
            "retrying"
        } else if enabled.iter().any(|location| location.partial) {
            "watching_with_errors"
        } else if enabled.is_empty() {
            "idle"
        } else {
            "watching"
        };
        let progress = active
            .map(|location| location.progress.clone())
            .unwrap_or_default();
        IndexStatus {
            state: state.into(),
            indexed_count: self.locations.values().map(|location| location.count).sum(),
            last_error: enabled.iter().find_map(|location| location.error.clone()),
            is_complete: !enabled.is_empty()
                && enabled
                    .iter()
                    .all(|location| location.state == "watching" && !location.partial),
            scanned_count: progress.scanned_count,
            processed_count: progress.processed_count,
            total_count: progress.total_count,
            current_directory: progress.current_directory,
            completed_locations: enabled
                .iter()
                .filter(|location| {
                    matches!(location.state.as_str(), "watching" | "watching_with_errors")
                })
                .count(),
            total_locations: enabled.len(),
        }
    }
}

pub struct FileIndexRuntime {
    pub database: Arc<Mutex<rusqlite::Connection>>,
    pub status: Arc<Mutex<IndexStatus>>,
    watcher: Mutex<Option<watcher::WatcherHandle>>,
    refresh: Mutex<()>,
}

impl FileIndexRuntime {
    pub fn new(database: Arc<Mutex<rusqlite::Connection>>) -> Self {
        Self {
            database,
            status: Arc::new(Mutex::new(IndexStatus::default())),
            watcher: Mutex::new(None),
            refresh: Mutex::new(()),
        }
    }

    pub fn status(&self) -> IndexStatus {
        self.status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_default()
    }

    pub fn add_location(&self, path: &str, patterns: &[String]) -> AppResult<()> {
        let root = PathBuf::from(path);
        if !root.is_dir() {
            return Err(crate::error::AppError::InvalidSetting(
                "index location is not a directory".into(),
            ));
        }
        {
            let connection = self
                .database
                .lock()
                .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
            db::upsert_location(&connection, path, patterns)?;
        }
        Ok(())
    }

    pub fn rescan_location(&self, root: &Path, patterns: &[String]) -> AppResult<usize> {
        let root_string = root.to_string_lossy().into_owned();
        self.set_status("scanning", 0, None);
        let report = scanner::scan_files(root, patterns);
        let count = self
            .database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))
            .and_then(|connection| db::reconcile_files(&connection, &root_string, &report.files))?;
        let error = report.errors.first().cloned();
        self.database
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))
            .and_then(|connection| {
                db::set_location_status(
                    &connection,
                    &root_string,
                    "watching",
                    count as i64,
                    error.as_deref(),
                )
            })?;
        self.set_status(
            if error.is_some() {
                "watching_with_errors"
            } else {
                "watching"
            },
            count,
            error,
        );
        Ok(count)
    }

    pub fn start_saved_locations(self: &Arc<Self>) -> AppResult<()> {
        self.start_locations(false)
    }

    pub fn rescan_saved_locations(self: &Arc<Self>) -> AppResult<()> {
        self.start_locations(true)
    }

    fn effective_patterns(
        root: &Path,
        user_patterns: &[String],
        internal_directory: Option<&Path>,
    ) -> Vec<String> {
        let mut patterns = user_patterns.to_vec();
        patterns.extend(scanner::default_drive_root_exclusions(root));
        // Our own index/WAL/log writes must never feed the watcher.
        if let Some(directory) = internal_directory {
            let dir = directory.to_string_lossy();
            patterns.push(dir.clone().into_owned());
            patterns.push(format!("{dir}/**"));
        }
        patterns
    }

    fn start_locations(self: &Arc<Self>, force_rescan: bool) -> AppResult<()> {
        // Concurrent setting changes must not leave multiple scanners alive.
        let _refresh = self
            .refresh
            .lock()
            .map_err(|_| crate::error::AppError::State("refresh lock poisoned".into()))?;
        if let Some(previous) = self
            .watcher
            .lock()
            .map_err(|_| crate::error::AppError::State("watcher lock poisoned".into()))?
            .take()
        {
            previous.stop();
        }
        let mut locations = {
            let connection = self
                .database
                .lock()
                .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
            db::list_locations(&connection)?
        };
        let internal_directory = self
            .database
            .lock()
            .ok()
            .and_then(|connection| connection.path().map(PathBuf::from))
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let mut roots = Vec::new();
        let mut total_pruned = 0usize;
        for location in &mut locations {
            if !location.enabled {
                continue;
            }
            let root_path = PathBuf::from(&location.path);
            let patterns = Self::effective_patterns(
                &root_path,
                &location.exclude_patterns,
                internal_directory.as_deref(),
            );
            let cached_count = if force_rescan {
                None
            } else {
                let connection = self
                    .database
                    .lock()
                    .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
                let existing_count = db::indexed_count(&connection, &location.path)?;
                let remaining = if existing_count > 0 || location.indexed_count > 0 {
                    let (pruned, remaining) =
                        db::prune_excluded_items(&connection, &location.path, &patterns)?;
                    total_pruned += pruned;
                    location.indexed_count = remaining as i64;
                    remaining
                } else {
                    0
                };
                if remaining > 0
                    && matches!(
                        location.status.as_str(),
                        "watching" | "watching_with_errors"
                    )
                {
                    Some(remaining)
                } else {
                    None
                }
            };
            roots.push(watcher::WatchRoot {
                path: root_path,
                patterns,
                cached_count,
            });
        }
        if total_pruned >= 50_000 {
            if let Ok(connection) = self.database.lock() {
                db::try_compact(&connection);
            }
        }
        let status = Arc::clone(&self.status);
        let tracker = Arc::new(Mutex::new(IndexTracker::new(&locations)));
        if let Ok(mut status) = status.lock() {
            *status = tracker.lock().unwrap().snapshot();
        }
        if roots.is_empty() {
            return Ok(());
        }
        let tracker_for_status = Arc::clone(&tracker);
        let database = Arc::clone(&self.database);
        let callback = Arc::new(
            move |path: &str, state: &str, count: usize, error: Option<&str>| {
                let stored_count = if let Ok(mut tracker) = tracker_for_status.lock() {
                    tracker.update(path, state, count, error);
                    if let Ok(mut status) = status.lock() {
                        *status = tracker.snapshot();
                    }
                    tracker
                        .locations
                        .get(path)
                        .map(|location| location.count)
                        .unwrap_or(count)
                } else {
                    count
                };
                // Scan progress only touches memory; don't zero the cached
                // count or wait for SQLite on every scanner notification.
                if state != "scanning" {
                    if let Ok(connection) = database.lock() {
                        let _ = db::set_location_status(
                            &connection,
                            path,
                            state,
                            stored_count as i64,
                            error,
                        );
                    }
                }
            },
        );
        let status = Arc::clone(&self.status);
        let progress = Arc::new(move |path: &str, update: IndexProgress| {
            if let Ok(mut tracker) = tracker.lock() {
                tracker.progress(path, update);
                if let Ok(mut status) = status.lock() {
                    *status = tracker.snapshot();
                }
            }
        });
        let handle =
            watcher::start_watching_roots(Arc::clone(&self.database), roots, callback, progress);
        *self
            .watcher
            .lock()
            .map_err(|_| crate::error::AppError::State("watcher lock poisoned".into()))? =
            Some(handle);
        Ok(())
    }

    fn set_status(&self, state: &str, indexed_count: usize, error: Option<String>) {
        if let Ok(mut status) = self.status.lock() {
            status.state = state.to_owned();
            status.indexed_count = indexed_count;
            status.last_error = error;
            status.is_complete = state == "watching" && status.last_error.is_none();
        }
    }
}

pub fn refresh_applications(
    connection: &Mutex<rusqlite::Connection>,
    roots: &[PathBuf],
) -> AppResult<usize> {
    let report = scanner::scan(roots);
    let connection = connection
        .lock()
        .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
    for application in &report.applications {
        db::upsert_application(&connection, application)?;
    }
    Ok(report.applications.len())
}

pub fn refresh_default_applications(paths: &AppPaths) -> AppResult<usize> {
    let connection = db::open(paths)?;
    let report = scanner::scan(&scanner::default_roots());
    for application in &report.applications {
        db::upsert_application(&connection, application)?;
    }
    Ok(report.applications.len())
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    fn location(path: &str, enabled: bool, count: i64) -> db::LocationRecord {
        db::LocationRecord {
            id: 1,
            path: path.into(),
            enabled,
            exclude_patterns: vec![],
            status: "watching".into(),
            indexed_count: count,
            last_error: None,
        }
    }

    #[test]
    fn completion_requires_all_enabled_roots_and_preserves_cached_counts() {
        let mut tracker = IndexTracker::new(&[
            location("a", true, 10),
            location("b", true, 20),
            location("paused", false, 5),
        ]);
        assert!(!tracker.snapshot().is_complete);
        tracker.update("a", "scanning", 0, None);
        assert_eq!(tracker.snapshot().indexed_count, 35);
        tracker.progress(
            "a",
            IndexProgress {
                phase: "scanning".into(),
                scanned_count: 7,
                ..IndexProgress::default()
            },
        );
        assert_eq!(tracker.snapshot().scanned_count, 7);
        assert_eq!(tracker.snapshot().total_count, None);
        tracker.update("a", "watching", 12, None);
        assert!(!tracker.snapshot().is_complete);
        assert_eq!(tracker.snapshot().completed_locations, 1);
        tracker.update("b", "watching", 21, None);
        assert!(tracker.snapshot().is_complete);
        assert_eq!(tracker.snapshot().total_locations, 2);
        assert_eq!(tracker.snapshot().indexed_count, 38);
        tracker.update("b", "retrying", 0, Some("offline"));
        assert!(!tracker.snapshot().is_complete);
        assert_eq!(tracker.snapshot().indexed_count, 38);
    }

    #[test]
    fn partial_scan_stays_incomplete_until_a_successful_full_scan() {
        let mut tracker = IndexTracker::new(&[location("a", true, 10)]);
        tracker.update("a", "watching_with_errors", 12, Some("access denied"));
        tracker.update("a", "watching", 13, None);
        assert!(!tracker.snapshot().is_complete);
        assert_eq!(
            tracker.snapshot().last_error.as_deref(),
            Some("access denied")
        );
        tracker.update("a", "scanning", 0, None);
        tracker.update("a", "watching", 13, None);
        assert!(tracker.snapshot().is_complete);
        assert!(tracker.snapshot().last_error.is_none());
        assert!(!IndexTracker::new(&[]).snapshot().is_complete);
        assert_eq!(
            IndexTracker::new(&[location("a", false, 10)])
                .snapshot()
                .state,
            "idle"
        );
    }
}
