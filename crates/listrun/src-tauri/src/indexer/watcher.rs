//! Native change notifications: cached startup fast path or one startup
//! reconciliation while draining filtered events, then changed paths only.
//! Idle directories never trigger a recursive scan or FTS rewrite.

use crate::{
    db,
    error::AppResult,
    indexer::{scanner, IndexProgress},
};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use rusqlite::Connection;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const DEBOUNCE: Duration = Duration::from_millis(150);
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
const EVENT_CHANNEL_CAPACITY: usize = 65_536;
const OVERFLOW_RESCAN_COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct WatchRoot {
    pub path: PathBuf,
    pub patterns: Vec<String>,
    /// When present, startup trusts this cached count and listens incrementally
    /// instead of re-walking the entire tree.
    pub cached_count: Option<usize>,
}

pub struct WatcherHandle {
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

pub type StatusCallback = Arc<dyn Fn(&str, &str, usize, Option<&str>) + Send + Sync>;
pub type ProgressCallback = Arc<dyn Fn(&str, IndexProgress) + Send + Sync>;

pub fn retry_delay(attempt: u32) -> Duration {
    Duration::from_secs(1_u64.checked_shl(attempt.min(5)).unwrap_or(32).min(30))
}

impl WatcherHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.lock().ok().and_then(|mut worker| worker.take()) {
            let _ = worker.join();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Subscribe before scanning so changes during startup are not lost.
pub fn start_watching(
    database: Arc<Mutex<Connection>>,
    roots: Vec<(PathBuf, Vec<String>)>,
    on_status: StatusCallback,
    on_progress: ProgressCallback,
) -> WatcherHandle {
    let watch_roots = roots
        .into_iter()
        .map(|(path, patterns)| WatchRoot {
            path,
            patterns,
            cached_count: None,
        })
        .collect();
    start_watching_roots(database, watch_roots, on_status, on_progress)
}

/// Subscribe before scanning (or trust cached counts when available), draining
/// filtered events during any full scan so channel overflows never cascade.
pub fn start_watching_roots(
    database: Arc<Mutex<Connection>>,
    roots: Vec<WatchRoot>,
    on_status: StatusCallback,
    on_progress: ProgressCallback,
) -> WatcherHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let worker = thread::spawn(move || {
        let roots = Arc::new(roots);
        let (sender, receiver) = mpsc::sync_channel(EVENT_CHANNEL_CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        // Keep the sender alive when native initialization fails, otherwise
        // recv_timeout would spin on a disconnected channel while retrying.
        let mut native = native_watcher(sender.clone(), Arc::clone(&overflow), Arc::clone(&roots));
        let mut failed = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            if native
                .as_mut()
                .is_none_or(|watcher| watcher.watch(&root.path, RecursiveMode::Recursive).is_err())
            {
                failed.push(index);
            }
        }
        let mut pending_changed = HashMap::<PathBuf, bool>::new();
        let mut scanned_any = false;
        for (index, root) in roots.iter().enumerate() {
            if thread_stop.load(Ordering::Acquire) {
                return;
            }
            if !failed.contains(&index) {
                if let Some(count) = root.cached_count {
                    on_status(&root.path.to_string_lossy(), "watching", count, None);
                    continue;
                }
            }
            scanned_any = true;
            rescan(
                &database,
                &root.path,
                &root.patterns,
                &thread_stop,
                &on_status,
                &on_progress,
                Some((&receiver, &mut pending_changed, &overflow)),
            );
            if failed.contains(&index) {
                on_status(
                    &root.path.to_string_lossy(),
                    "retrying",
                    0,
                    Some("file notifications unavailable; periodic retry active"),
                );
            }
        }
        // Any overflow raised during the initial scan must not trigger an
        // immediate back-to-back full rescan; reconcile drained paths instead.
        if scanned_any {
            overflow.store(false, Ordering::Release);
            drain_pending(&receiver, &mut pending_changed, &overflow);
            apply_pending_changes(&database, &roots, &pending_changed, &on_status);
        }
        let mut last_overflow_rescan: Option<Instant> = scanned_any.then(Instant::now);
        let mut retry_at = Instant::now() + RETRY_INTERVAL;
        while !thread_stop.load(Ordering::Acquire) {
            let mut changed = HashMap::<PathBuf, bool>::new();
            let idle_wait = if failed.is_empty() {
                Duration::from_millis(400)
            } else {
                retry_at
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(400))
                    .max(Duration::from_millis(50))
            };
            if let Ok(event) = receiver.recv_timeout(idle_wait) {
                collect(event, &mut changed, &overflow);
                let deadline = Instant::now() + DEBOUNCE;
                while Instant::now() < deadline && !thread_stop.load(Ordering::Acquire) {
                    match receiver.recv_timeout(Duration::from_millis(10)) {
                        Ok(event) => collect(event, &mut changed, &overflow),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    if changed.len() > 8192 {
                        overflow.store(true, Ordering::Release);
                        break;
                    }
                }
            }
            if thread_stop.load(Ordering::Acquire) {
                break;
            }
            if overflow.swap(false, Ordering::AcqRel) {
                let can_rescan = last_overflow_rescan
                    .is_none_or(|last| last.elapsed() >= OVERFLOW_RESCAN_COOLDOWN);
                if can_rescan {
                    last_overflow_rescan = Some(Instant::now());
                    let mut drained = HashMap::<PathBuf, bool>::new();
                    for root in roots.iter() {
                        rescan(
                            &database,
                            &root.path,
                            &root.patterns,
                            &thread_stop,
                            &on_status,
                            &on_progress,
                            Some((&receiver, &mut drained, &overflow)),
                        );
                    }
                    overflow.store(false, Ordering::Release);
                    apply_pending_changes(&database, &roots, &drained, &on_status);
                } else {
                    apply_pending_changes(&database, &roots, &changed, &on_status);
                }
            } else if !changed.is_empty() {
                apply_pending_changes(&database, &roots, &changed, &on_status);
            }
            if Instant::now() >= retry_at {
                if native.is_none() {
                    native =
                        native_watcher(sender.clone(), Arc::clone(&overflow), Arc::clone(&roots));
                }
                failed.retain(|index| {
                    let root = &roots[*index];
                    let mut drained = HashMap::<PathBuf, bool>::new();
                    rescan(
                        &database,
                        &root.path,
                        &root.patterns,
                        &thread_stop,
                        &on_status,
                        &on_progress,
                        Some((&receiver, &mut drained, &overflow)),
                    );
                    let unavailable = native.as_mut().is_none_or(|watcher| {
                        watcher.watch(&root.path, RecursiveMode::Recursive).is_err()
                    });
                    if unavailable {
                        on_status(
                            &root.path.to_string_lossy(),
                            "retrying",
                            0,
                            Some("file notifications unavailable; periodic retry active"),
                        );
                    }
                    unavailable
                });
                retry_at = Instant::now() + RETRY_INTERVAL;
            }
        }
    });
    WatcherHandle {
        stop,
        worker: Mutex::new(Some(worker)),
    }
}

fn drain_pending(
    receiver: &mpsc::Receiver<notify::Result<Event>>,
    pending: &mut HashMap<PathBuf, bool>,
    overflow: &AtomicBool,
) {
    while let Ok(event) = receiver.try_recv() {
        if pending.len() > 16_384 {
            overflow.store(true, Ordering::Release);
            continue;
        }
        collect(event, pending, overflow);
    }
}

fn apply_pending_changes(
    database: &Mutex<Connection>,
    roots: &[WatchRoot],
    changed: &HashMap<PathBuf, bool>,
    on_status: &StatusCallback,
) {
    if changed.is_empty() {
        return;
    }
    for root in roots {
        let paths = changed
            .iter()
            .filter(|(path, _)| path.starts_with(&root.path))
            .map(|(path, recursive)| (path.clone(), *recursive))
            .collect::<Vec<_>>();
        if paths.is_empty() {
            continue;
        }
        match apply_changes(database, &root.path, &root.patterns, &paths) {
            Ok(Some(count)) => report(on_status, &root.path, Ok(count)),
            Ok(None) => {}
            Err(error) => report(on_status, &root.path, Err(error)),
        }
    }
}

fn collect(
    event: notify::Result<Event>,
    changed: &mut HashMap<PathBuf, bool>,
    overflow: &AtomicBool,
) {
    match event {
        Ok(event) => {
            if event.need_rescan() {
                overflow.store(true, Ordering::Release);
            }
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let recursive = matches!(
                event.kind,
                EventKind::Create(_)
                    | EventKind::Modify(notify::event::ModifyKind::Name(_))
                    | EventKind::Any
            );
            for path in event.paths {
                changed
                    .entry(path)
                    .and_modify(|value| *value |= recursive)
                    .or_insert(recursive);
            }
        }
        Err(_) => {
            overflow.store(true, Ordering::Release);
        }
    }
}

fn native_watcher(
    sender: mpsc::SyncSender<notify::Result<Event>>,
    overflow: Arc<AtomicBool>,
    roots: Arc<Vec<WatchRoot>>,
) -> Option<notify::RecommendedWatcher> {
    notify::recommended_watcher(move |event: notify::Result<Event>| match event {
        Ok(mut event) => {
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            event.paths.retain(|path| {
                roots.iter().any(|root| {
                    path.starts_with(&root.path)
                        && !scanner::is_excluded(&root.path, path, &root.patterns)
                })
            });
            if event.paths.is_empty() && !event.need_rescan() {
                return;
            }
            if sender.try_send(Ok(event)).is_err() {
                overflow.store(true, Ordering::Release);
            }
        }
        Err(error) => {
            if sender.try_send(Err(error)).is_err() {
                overflow.store(true, Ordering::Release);
            }
        }
    })
    .ok()
}

type DrainContext<'a> = (
    &'a mpsc::Receiver<notify::Result<Event>>,
    &'a mut HashMap<PathBuf, bool>,
    &'a AtomicBool,
);

fn rescan(
    database: &Mutex<Connection>,
    root: &Path,
    patterns: &[String],
    stop: &AtomicBool,
    callback: &StatusCallback,
    progress: &ProgressCallback,
    mut drain: Option<DrainContext<'_>>,
) {
    if stop.load(Ordering::Acquire) {
        return;
    }
    let root_string = root.to_string_lossy();
    callback(&root_string, "scanning", 0, None);
    let scan =
        scanner::scan_files_with_progress(root, patterns, Some(stop), &mut |count, directory| {
            if let Some((receiver, pending, overflow)) = drain.as_mut() {
                drain_pending(receiver, pending, overflow);
            }
            progress(
                &root_string,
                IndexProgress {
                    phase: "scanning".into(),
                    scanned_count: count,
                    current_directory: Some(directory.to_string_lossy().into_owned()),
                    ..IndexProgress::default()
                },
            );
        });
    if stop.load(Ordering::Acquire) {
        return;
    }
    let result = database
        .lock()
        .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))
        .and_then(|connection| {
            db::update_files_with_progress(
                &connection,
                &root_string,
                &scan.files,
                scan.errors.is_empty(),
                |processed, total| {
                    if let Some((receiver, pending, overflow)) = drain.as_mut() {
                        drain_pending(receiver, pending, overflow);
                    }
                    progress(
                        &root_string,
                        IndexProgress {
                            phase: "indexing".into(),
                            scanned_count: scan.files.len(),
                            processed_count: processed,
                            total_count: Some(total),
                            current_directory: Some(root_string.to_string()),
                        },
                    );
                },
            )?;
            db::indexed_count(&connection, &root_string)
        });
    match result {
        Ok(count) if !scan.errors.is_empty() => callback(
            &root_string,
            "watching_with_errors",
            count,
            scan.errors.first().map(String::as_str),
        ),
        other => report(callback, root, other),
    }
}

fn report(callback: &StatusCallback, root: &Path, result: AppResult<usize>) {
    match result {
        Ok(count) => callback(&root.to_string_lossy(), "watching", count, None),
        Err(error) => callback(
            &root.to_string_lossy(),
            "retrying",
            0,
            Some(&error.to_string()),
        ),
    }
}

fn apply_changes(
    database: &Mutex<Connection>,
    root: &Path,
    patterns: &[String],
    paths: &[(PathBuf, bool)],
) -> AppResult<Option<usize>> {
    let mut files = Vec::new();
    let mut removed = Vec::new();
    for (path, recursive) in paths {
        if path
            .ancestors()
            .take_while(|path| path.starts_with(root))
            .any(|path| scanner::is_excluded(root, path, patterns))
        {
            continue;
        }
        if !path.try_exists()? {
            removed.push(path.to_string_lossy().into_owned());
            continue;
        }
        let scan = scanner::scan_changed_path(root, path, patterns, *recursive);
        if let Some(error) = scan.errors.first() {
            return Err(crate::error::AppError::State(error.clone()));
        }
        files.extend(scan.files);
    }
    if files.is_empty() && removed.is_empty() {
        return Ok(None);
    }
    let root = root.to_string_lossy();
    let connection = database
        .lock()
        .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
    let transaction = connection.unchecked_transaction()?;
    for path in removed {
        db::remove_index_subtree(&transaction, &root, &path)?;
    }
    for file in files {
        db::upsert_file(&transaction, &file)?;
    }
    transaction.commit()?;
    db::indexed_count(&connection, &root).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "native file change was not indexed"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn native_notifications_update_create_modify_rename_delete_without_idle_writes() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        std::fs::write(root.join("keep.txt"), "a").unwrap();
        let database = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
        let (sender, receiver) = mpsc::channel();
        let handle = start_watching(
            Arc::clone(&database),
            vec![(root.clone(), vec!["excluded".into()])],
            Arc::new(move |_, state, _, _| {
                let _ = sender.send(state.to_owned());
            }),
            Arc::new(|_, _| {}),
        );
        loop {
            if receiver.recv_timeout(Duration::from_secs(5)).unwrap() == "watching" {
                break;
            }
        }
        let before = database.lock().unwrap().total_changes();
        thread::sleep(Duration::from_millis(2300));
        assert_eq!(
            database.lock().unwrap().total_changes(),
            before,
            "idle must not rewrite every 2s"
        );
        let count =
            || db::indexed_count(&database.lock().unwrap(), &root.to_string_lossy()).unwrap();
        std::fs::create_dir(root.join("new")).unwrap();
        std::fs::write(root.join("new/child.txt"), "abc").unwrap();
        wait_until(|| count() == 3);
        std::fs::write(root.join("keep.txt"), "changed size").unwrap();
        wait_until(|| {
            database
                .lock()
                .unwrap()
                .query_row("SELECT size FROM items WHERE name='keep.txt'", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
                == 12
        });
        std::fs::rename(root.join("new"), root.join("renamed")).unwrap();
        wait_until(|| {
            let renamed = database
                .lock()
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM items WHERE path=?1",
                    [root
                        .join("renamed")
                        .join("child.txt")
                        .to_string_lossy()
                        .as_ref()],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap();
            renamed == 1 && count() == 3
        });
        std::fs::remove_dir_all(root.join("renamed")).unwrap();
        wait_until(|| count() == 1);
        std::fs::create_dir(root.join("excluded")).unwrap();
        std::fs::write(root.join("excluded/skip.txt"), "x").unwrap();
        thread::sleep(Duration::from_millis(500));
        assert_eq!(count(), 1);
        handle.stop();
        let before = database.lock().unwrap().total_changes();
        std::fs::write(root.join("after-stop.txt"), "x").unwrap();
        thread::sleep(Duration::from_millis(250));
        assert_eq!(database.lock().unwrap().total_changes(), before);
    }

    #[test]
    fn cached_root_skips_initial_full_scan_and_watches_incrementally() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_path_buf();
        std::fs::write(root.join("existing.txt"), "cached").unwrap();
        let database = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
        let (sender, receiver) = mpsc::channel();
        let handle = start_watching_roots(
            Arc::clone(&database),
            vec![WatchRoot {
                path: root.clone(),
                patterns: vec!["node_modules".into()],
                cached_count: Some(1),
            }],
            Arc::new(move |_, state, count, _| {
                let _ = sender.send((state.to_owned(), count));
            }),
            Arc::new(|_, _| {}),
        );
        let (state, count) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(state, "watching");
        assert_eq!(count, 1);
        assert_eq!(
            db::indexed_count(&database.lock().unwrap(), &root.to_string_lossy()).unwrap(),
            0,
            "cached startup must not perform a blocking full scan"
        );
        std::fs::write(root.join("added.txt"), "new").unwrap();
        wait_until(|| {
            db::indexed_count(&database.lock().unwrap(), &root.to_string_lossy()).unwrap() == 1
        });
        handle.stop();
    }

    #[test]
    fn retry_delay_is_bounded_and_exponential() {
        assert_eq!(retry_delay(0), Duration::from_secs(1));
        assert_eq!(retry_delay(3), Duration::from_secs(8));
        assert_eq!(retry_delay(99), Duration::from_secs(30));
    }
}
