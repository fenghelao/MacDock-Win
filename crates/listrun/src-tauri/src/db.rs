//! SQLite connection setup and schema migrations.

use crate::config::AppPaths;
use crate::error::{AppError, AppResult};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::path::Path;

/// A discovered application entry ready to be persisted in `items`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationRecord {
    pub name: String,
    pub path: String,
    pub aliases: String,
    pub parent_path: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub kind: String,
    pub name: String,
    pub path: String,
    pub parent_path: Option<String>,
    pub mtime: Option<i64>,
    pub size: Option<i64>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LocationRecord {
    pub id: i64,
    pub path: String,
    pub enabled: bool,
    pub exclude_patterns: Vec<String>,
    pub status: String,
    pub indexed_count: i64,
    pub last_error: Option<String>,
}

const MIGRATIONS: &[(i64, &str)] = &[
    (1, include_str!("../migrations/0001_init.sql")),
    (2, include_str!("../migrations/0002_m2.sql")),
    (3, include_str!("../migrations/0003_performance.sql")),
];

pub fn open(paths: &AppPaths) -> AppResult<Connection> {
    paths.ensure_dirs()?;
    let connection = Connection::open_with_flags(
        &paths.database,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_FULL_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    // Separate interactive readers keep seeing the last committed index
    // while a background writer reconciles files.
    connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    migrate(&connection)?;
    Ok(connection)
}

/// An independent snapshot reader; memory databases share the test handle.
pub fn reader(
    database: &std::sync::Arc<std::sync::Mutex<Connection>>,
) -> AppResult<std::sync::Arc<std::sync::Mutex<Connection>>> {
    let path = database
        .lock()
        .map_err(|_| AppError::State("database lock poisoned".into()))?
        .path()
        .filter(|path| !path.is_empty())
        .map(str::to_owned);
    let Some(path) = path else {
        return Ok(std::sync::Arc::clone(database));
    };
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_FULL_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_millis(100))?;
    Ok(std::sync::Arc::new(std::sync::Mutex::new(connection)))
}

pub fn open_in_memory() -> AppResult<Connection> {
    let connection = Connection::open_in_memory()?;
    migrate(&connection)?;
    Ok(connection)
}

pub fn migrate(connection: &Connection) -> AppResult<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)",
        )
        .map_err(|error| AppError::Migration(error.to_string()))?;
    let current: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|error| AppError::Migration(error.to_string()))?;
    for (version, sql) in MIGRATIONS
        .iter()
        .copied()
        .filter(|(version, _)| *version > current)
    {
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| AppError::Migration(error.to_string()))?;
        transaction
            .execute_batch(sql)
            .map_err(|error| AppError::Migration(error.to_string()))?;
        transaction
            .execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                [version],
            )
            .map_err(|error| AppError::Migration(error.to_string()))?;
        transaction
            .commit()
            .map_err(|error| AppError::Migration(error.to_string()))?;
    }
    Ok(())
}

pub fn is_database_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "sqlite3")
}

pub fn upsert_application(
    connection: &Connection,
    application: &ApplicationRecord,
) -> AppResult<i64> {
    connection.execute(
        "INSERT INTO items(kind, name, path, normalized_name, aliases, parent_path, source)\
         VALUES ('app', ?1, ?2, ?3, ?4, ?5, ?6)\
         ON CONFLICT(path) DO UPDATE SET name=excluded.name, normalized_name=excluded.normalized_name,\
         aliases=excluded.aliases, parent_path=excluded.parent_path, source=excluded.source, hidden=0",
        rusqlite::params![
            application.name,
            application.path,
            normalize(&application.name),
            application.aliases,
            application.parent_path,
            application.source,
        ],
    )?;
    Ok(connection.query_row(
        "SELECT id FROM items WHERE path=?1",
        [&application.path],
        |row| row.get(0),
    )?)
}

pub fn record_launch(connection: &Connection, item_id: i64) -> AppResult<()> {
    connection.execute(
        "INSERT INTO usage_stats(item_id, open_count, last_opened_at) VALUES (?1, 1, CURRENT_TIMESTAMP)\
         ON CONFLICT(item_id) DO UPDATE SET open_count=open_count + 1, last_opened_at=CURRENT_TIMESTAMP",
        [item_id],
    )?;
    Ok(())
}

pub fn application_path(connection: &Connection, item_id: i64) -> AppResult<Option<String>> {
    connection
        .query_row(
            "SELECT path FROM items WHERE id=?1 AND kind='app' AND hidden=0",
            [item_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
}

pub fn upsert_file(connection: &Connection, file: &FileRecord) -> AppResult<i64> {
    connection.execute(
        "INSERT INTO items(kind, name, path, normalized_name, parent_path, mtime, size, source, hidden)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0)
         ON CONFLICT(path) DO UPDATE SET kind=excluded.kind, name=excluded.name,
         normalized_name=excluded.normalized_name, parent_path=excluded.parent_path,
         mtime=excluded.mtime, size=excluded.size, source=excluded.source, hidden=0
         WHERE items.kind IS NOT excluded.kind OR items.name IS NOT excluded.name
            OR items.parent_path IS NOT excluded.parent_path OR items.mtime IS NOT excluded.mtime
            OR items.size IS NOT excluded.size OR items.source IS NOT excluded.source OR items.hidden != 0",
        rusqlite::params![
            file.kind,
            file.name,
            file.path,
            normalize(&file.name),
            file.parent_path,
            file.mtime,
            file.size,
            file.source,
        ],
    )?;
    Ok(
        connection.query_row("SELECT id FROM items WHERE path=?1", [&file.path], |row| {
            row.get(0)
        })?,
    )
}

pub fn reconcile_files(
    connection: &Connection,
    root: &str,
    files: &[FileRecord],
) -> AppResult<usize> {
    update_files_with_progress(connection, root, files, true, |_, _| {})
}

pub fn update_files_with_progress(
    connection: &Connection,
    root: &str,
    files: &[FileRecord],
    remove_missing: bool,
    mut progress: impl FnMut(usize, usize),
) -> AppResult<usize> {
    progress(0, files.len());
    let existing = {
        let mut statement = connection.prepare("SELECT id, path FROM items WHERE source=?1")?;
        let rows = statement.query_map([file_source(root)], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let present = files
        .iter()
        .map(|file| file.path.as_str())
        .collect::<std::collections::HashSet<_>>();
    let transaction = connection.unchecked_transaction()?;
    for (id, path) in existing {
        if remove_missing && !present.contains(path.as_str()) {
            transaction.execute("DELETE FROM items WHERE id=?1", [id])?;
        }
    }
    let mut last_progress = std::time::Instant::now();
    for (index, file) in files.iter().enumerate() {
        upsert_file(&transaction, file)?;
        if last_progress.elapsed() >= std::time::Duration::from_millis(250) {
            progress(index + 1, files.len());
            last_progress = std::time::Instant::now();
        }
    }
    transaction.commit()?;
    progress(files.len(), files.len());
    Ok(files.len())
}

pub fn file_source(root: &str) -> String {
    format!("file_index:{root}")
}

/// Removes only this root's missing path/subtree. Literal prefix comparison
/// keeps '%' and '_' in filenames from acting as SQL wildcards.
pub fn remove_index_subtree(connection: &Connection, root: &str, path: &str) -> AppResult<()> {
    let prefix = format!(
        "{}{}",
        path.trim_end_matches(['\\', '/']),
        std::path::MAIN_SEPARATOR
    );
    connection.execute(
        "DELETE FROM items WHERE source=?1 AND (path=?2 OR substr(path, 1, length(?3))=?3)",
        rusqlite::params![file_source(root), path, prefix],
    )?;
    Ok(())
}

pub fn indexed_count(connection: &Connection, root: &str) -> AppResult<usize> {
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM items WHERE source=?1",
        [file_source(root)],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count).unwrap_or(0))
}

/// Removes already-indexed rows for `root` that now match `patterns`, returning
/// `(deleted_count, remaining_count)`.
pub fn prune_excluded_items(
    connection: &Connection,
    root: &str,
    patterns: &[String],
) -> AppResult<(usize, usize)> {
    let root_path = Path::new(root);
    let (to_delete, remaining) = {
        let mut statement = connection.prepare("SELECT id, path FROM items WHERE source=?1")?;
        let rows = statement.query_map([file_source(root)], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut to_delete = Vec::new();
        let mut remaining = 0usize;
        for row in rows {
            let (id, path) = row?;
            if crate::indexer::scanner::is_excluded(root_path, Path::new(&path), patterns) {
                to_delete.push(id);
            } else {
                remaining += 1;
            }
        }
        (to_delete, remaining)
    };
    if !to_delete.is_empty() {
        let transaction = connection.unchecked_transaction()?;
        let mut delete = transaction.prepare("DELETE FROM items WHERE id=?1")?;
        for id in &to_delete {
            delete.execute([id])?;
        }
        drop(delete);
        transaction.commit()?;
        set_location_status(connection, root, "watching", remaining as i64, None)?;
    }
    Ok((to_delete.len(), remaining))
}

/// Best-effort FTS optimization, WAL checkpoint, and database compaction.
pub fn try_compact(connection: &Connection) {
    let _ = connection.execute_batch("INSERT INTO items_fts(items_fts) VALUES('optimize');");
    let _ = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
}

pub fn upsert_location(connection: &Connection, path: &str, patterns: &[String]) -> AppResult<i64> {
    let patterns =
        serde_json::to_string(patterns).map_err(|error| AppError::State(error.to_string()))?;
    connection.execute(
        "INSERT INTO locations(path, exclude_patterns, enabled, status) VALUES (?1, ?2, 1, 'idle')
         ON CONFLICT(path) DO UPDATE SET exclude_patterns=excluded.exclude_patterns, enabled=1",
        rusqlite::params![path, patterns],
    )?;
    Ok(
        connection.query_row("SELECT id FROM locations WHERE path=?1", [path], |row| {
            row.get(0)
        })?,
    )
}

pub fn list_locations(connection: &Connection) -> AppResult<Vec<LocationRecord>> {
    let mut statement = connection.prepare(
        "SELECT id, path, enabled, exclude_patterns, status, indexed_count, last_scan_error
         FROM locations ORDER BY path COLLATE NOCASE",
    )?;
    let rows = statement.query_map([], |row| {
        let patterns: String = row.get(3)?;
        Ok(LocationRecord {
            id: row.get(0)?,
            path: row.get(1)?,
            enabled: row.get::<_, i64>(2)? != 0,
            exclude_patterns: serde_json::from_str(&patterns).unwrap_or_default(),
            status: row.get(4)?,
            indexed_count: row.get(5)?,
            last_error: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn set_location_status(
    connection: &Connection,
    path: &str,
    status: &str,
    indexed_count: i64,
    error: Option<&str>,
) -> AppResult<()> {
    connection.execute(
        "UPDATE locations SET status=?2, indexed_count=?3, last_scan_at=CURRENT_TIMESTAMP, last_scan_error=?4, last_error=?4 WHERE path=?1",
        rusqlite::params![path, status, indexed_count, error],
    )?;
    Ok(())
}

pub fn set_location_enabled(connection: &Connection, id: i64, enabled: bool) -> AppResult<()> {
    connection.execute(
        "UPDATE locations SET enabled=?2 WHERE id=?1",
        rusqlite::params![id, enabled as i64],
    )?;
    Ok(())
}

pub fn update_location_exclusions(
    connection: &Connection,
    id: i64,
    patterns: &[String],
) -> AppResult<()> {
    let encoded = serde_json::to_string(patterns)?;
    connection.execute(
        "UPDATE locations SET exclude_patterns=?2 WHERE id=?1",
        rusqlite::params![id, encoded],
    )?;
    Ok(())
}

pub fn remove_location(connection: &Connection, id: i64) -> AppResult<()> {
    let path: Option<String> = connection
        .query_row("SELECT path FROM locations WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .optional()?;
    if let Some(path) = path {
        connection.execute("DELETE FROM items WHERE source=?1", [file_source(&path)])?;
        connection.execute("DELETE FROM locations WHERE id=?1", [id])?;
    }
    Ok(())
}

pub fn item_path(connection: &Connection, item_id: i64) -> AppResult<Option<String>> {
    connection
        .query_row(
            "SELECT path FROM items WHERE id=?1 AND hidden=0",
            [item_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
}

/// Path of a visible indexed file or directory and whether it is a directory.
pub fn file_item(connection: &Connection, item_id: i64) -> AppResult<Option<(String, bool)>> {
    connection
        .query_row(
            "SELECT path, kind FROM items WHERE id=?1 AND hidden=0 AND kind IN ('file', 'directory')",
            [item_id],
            |row| Ok((row.get(0)?, row.get::<_, String>(1)? == "directory")),
        )
        .optional()
        .map_err(Into::into)
}

/// A folder ranked by the M2 usage statistics.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RecentFolder {
    pub path: String,
    pub open_count: i64,
    pub last_opened_at: String,
}

/// Records that `folder` was used by quick switch. An indexed directory keeps
/// its item; otherwise a hidden `directory` item is created so the folder
/// never shows up in file search, and survives index rescans (own source).
pub fn record_folder_use(connection: &Connection, folder: &str) -> AppResult<()> {
    record_path_use(connection, folder, "directory", "quick_switch")
}

/// Records one use of `path` (M2 `usage_stats`). An indexed item keeps its
/// row; an unknown path gets a hidden item with its own `source`, so it stays
/// out of file search and survives index rescans.
pub fn record_path_use(
    connection: &Connection,
    path: &str,
    kind: &str,
    source: &str,
) -> AppResult<()> {
    let name = Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned());
    let parent = Path::new(path)
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned());
    connection.execute(
        "INSERT INTO items(kind, name, path, normalized_name, parent_path, source, hidden)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)
         ON CONFLICT(path) DO NOTHING",
        rusqlite::params![kind, name, path, normalize(&name), parent, source],
    )?;
    let id: i64 = connection.query_row("SELECT id FROM items WHERE path=?1", [path], |row| {
        row.get(0)
    })?;
    record_launch(connection, id)
}

/// Usage of the items directly inside `folder`: `(path, open_count,
/// hours since last open)`. Separators and case are ignored.
pub fn usage_in_folder(
    connection: &Connection,
    folder: &str,
) -> AppResult<Vec<(String, i64, i64)>> {
    let mut folder = folder.replace('/', "\\");
    while folder.ends_with('\\') && !folder.ends_with(":\\") {
        folder.pop();
    }
    let mut statement = connection.prepare(
        "SELECT i.path, u.open_count,
                COALESCE(CAST((strftime('%s', 'now') - strftime('%s', u.last_opened_at)) / 3600 AS INTEGER), 999999)
         FROM usage_stats u JOIN items i ON i.id=u.item_id
         WHERE REPLACE(i.parent_path, '/', '\\') = ?1 COLLATE NOCASE",
    )?;
    let rows = statement.query_map([folder], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Most recently used folders: opened directories themselves and the parent
/// folders of opened files, newest first, then by use count.
pub fn recent_folders(connection: &Connection, limit: usize) -> AppResult<Vec<RecentFolder>> {
    let mut statement = connection.prepare(
        "SELECT folder, SUM(open_count), MAX(last_opened_at) FROM (
             SELECT CASE WHEN i.kind='directory' THEN i.path ELSE i.parent_path END AS folder,
                    u.open_count AS open_count, u.last_opened_at AS last_opened_at
             FROM usage_stats u JOIN items i ON i.id=u.item_id
             WHERE i.kind IN ('file', 'directory') AND u.last_opened_at IS NOT NULL
         )
         WHERE folder IS NOT NULL AND folder != ''
         GROUP BY folder COLLATE NOCASE
         ORDER BY MAX(last_opened_at) DESC, SUM(open_count) DESC
         LIMIT ?1",
    )?;
    let rows = statement.query_map([limit as i64], |row| {
        Ok(RecentFolder {
            path: row.get(0)?,
            open_count: row.get(1)?,
            last_opened_at: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

pub fn restore_from(connection: &Connection, backup_path: &Path) -> AppResult<()> {
    if !backup_path.is_file() || !is_database_path(backup_path) {
        return Err(AppError::InvalidSetting(
            "backup database is missing or invalid".into(),
        ));
    }
    let backup_path = backup_path.to_string_lossy().into_owned();
    connection.execute("ATTACH DATABASE ?1 AS restore_db", [&backup_path])?;
    let result = (|| -> AppResult<()> {
        let transaction = connection.unchecked_transaction()?;
        transaction.execute_batch(
            "DELETE FROM usage_stats;
             DELETE FROM items;
             DELETE FROM locations;
             DELETE FROM actions;
             DELETE FROM settings;
             INSERT INTO items SELECT * FROM restore_db.items;
             INSERT INTO locations SELECT * FROM restore_db.locations;
             INSERT INTO actions SELECT * FROM restore_db.actions;
             INSERT INTO usage_stats SELECT * FROM restore_db.usage_stats;
             INSERT INTO settings SELECT * FROM restore_db.settings;",
        )?;
        transaction.commit()?;
        Ok(())
    })();
    let detach = connection.execute_batch("DETACH DATABASE restore_db");
    result.and(detach.map_err(AppError::from))
}

fn normalize(value: &str) -> String {
    value.trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_creates_schema_and_fts() {
        let connection = open_in_memory().unwrap();
        let tables: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('items', 'items_fts', 'settings')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 3);
        let version: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 3);
        connection
            .execute(
                "INSERT INTO items(kind, name, path, normalized_name, source) VALUES ('file', 'Notes', 'C:/Notes.txt', 'notes', 'test')",
                [],
            )
            .unwrap();
        let result: String = connection
            .query_row(
                "SELECT name FROM items_fts WHERE items_fts MATCH 'Notes'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(result, "Notes");
    }

    #[test]
    fn applications_upsert_and_usage_are_persistent() {
        let connection = open_in_memory().unwrap();
        let app = ApplicationRecord {
            name: "Notepad".into(),
            path: r"C:\Users\Public\Desktop\Notepad.lnk".into(),
            aliases: r"C:\Windows\System32\notepad.exe".into(),
            parent_path: Some(r"C:\Users\Public\Desktop".into()),
            source: "desktop".into(),
        };
        let id = upsert_application(&connection, &app).unwrap();
        assert_eq!(application_path(&connection, id).unwrap(), Some(app.path));
        record_launch(&connection, id).unwrap();
        record_launch(&connection, id).unwrap();
        let count: i64 = connection
            .query_row(
                "SELECT open_count FROM usage_stats WHERE item_id=?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn prune_excluded_items_removes_matching_rows_and_updates_count() {
        let connection = open_in_memory().unwrap();
        let root = r"C:\work";
        upsert_location(&connection, root, &[]).unwrap();
        let files = vec![
            FileRecord {
                kind: "file".into(),
                name: "keep.rs".into(),
                path: r"C:\work\src\keep.rs".into(),
                parent_path: Some(r"C:\work\src".into()),
                mtime: Some(1),
                size: Some(10),
                source: file_source(root),
            },
            FileRecord {
                kind: "file".into(),
                name: "dep.js".into(),
                path: r"C:\work\app\node_modules\dep.js".into(),
                parent_path: Some(r"C:\work\app\node_modules".into()),
                mtime: Some(1),
                size: Some(20),
                source: file_source(root),
            },
        ];
        reconcile_files(&connection, root, &files).unwrap();
        let (deleted, remaining) =
            prune_excluded_items(&connection, root, &["node_modules".into()]).unwrap();
        assert_eq!(deleted, 1);
        assert_eq!(remaining, 1);
        assert_eq!(indexed_count(&connection, root).unwrap(), 1);
        let locations = list_locations(&connection).unwrap();
        assert_eq!(locations[0].indexed_count, 1);
    }

    #[test]
    fn unchanged_reconciliation_does_not_rewrite_items_or_fts() {
        let connection = open_in_memory().unwrap();
        let file = FileRecord {
            kind: "file".into(),
            name: "notes.txt".into(),
            path: "C:/Work/notes.txt".into(),
            parent_path: Some("C:/Work".into()),
            mtime: Some(10),
            size: Some(3),
            source: file_source("C:/Work"),
        };
        reconcile_files(&connection, "C:/Work", std::slice::from_ref(&file)).unwrap();
        let before = connection.total_changes();
        reconcile_files(&connection, "C:/Work", std::slice::from_ref(&file)).unwrap();
        assert_eq!(
            connection.total_changes(),
            before,
            "unchanged scan must not fire FTS triggers"
        );
        let mut changed = file;
        changed.size = Some(7);
        reconcile_files(&connection, "C:/Work", &[changed]).unwrap();
        assert!(connection.total_changes() > before);
        assert_eq!(indexed_count(&connection, "C:/Work").unwrap(), 1);
        reconcile_files(&connection, "C:/Work", &[]).unwrap();
        assert_eq!(indexed_count(&connection, "C:/Work").unwrap(), 0);
    }

    #[test]
    fn interactive_reader_returns_committed_results_while_writer_is_locked() {
        use std::sync::{Arc, Mutex};
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_data_dir(directory.path());
        let writer = Arc::new(Mutex::new(open(&paths).unwrap()));
        record_folder_use(&writer.lock().unwrap(), "C:/Work").unwrap();
        let reader = reader(&writer).unwrap();
        let guard = writer.lock().unwrap();
        let transaction = guard.unchecked_transaction().unwrap();
        record_folder_use(&transaction, "C:/NotCommitted").unwrap();
        let start = std::time::Instant::now();
        let folders = recent_folders(&reader.lock().unwrap(), 10).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, "C:/Work");
        assert!(start.elapsed() < std::time::Duration::from_millis(100));
        transaction.commit().unwrap();
        assert_eq!(
            recent_folders(&reader.lock().unwrap(), 10).unwrap().len(),
            2
        );
    }

    fn set_last_opened(connection: &Connection, path: &str, at: &str) {
        connection
            .execute(
                "UPDATE usage_stats SET last_opened_at=?2
                 WHERE item_id=(SELECT id FROM items WHERE path=?1)",
                rusqlite::params![path, at],
            )
            .unwrap();
    }

    #[test]
    fn recent_folders_merge_quick_switch_and_file_usage() {
        let connection = open_in_memory().unwrap();
        let file = FileRecord {
            kind: "file".into(),
            name: "Plan.docx".into(),
            path: r"C:\Work\Plan.docx".into(),
            parent_path: Some(r"C:\Work".into()),
            mtime: None,
            size: None,
            source: file_source(r"C:\Work"),
        };
        let file_id = upsert_file(&connection, &file).unwrap();
        record_launch(&connection, file_id).unwrap();
        set_last_opened(&connection, &file.path, "2026-09-01 10:00:00");

        record_folder_use(&connection, r"D:\Photos").unwrap();
        record_folder_use(&connection, r"D:\Photos").unwrap();
        set_last_opened(&connection, r"D:\Photos", "2026-09-02 10:00:00");
        record_folder_use(&connection, r"C:\Work").unwrap();
        set_last_opened(&connection, r"C:\Work", "2026-08-01 10:00:00");

        let recent = recent_folders(&connection, 10).unwrap();
        let paths: Vec<&str> = recent.iter().map(|folder| folder.path.as_str()).collect();
        assert_eq!(paths, vec![r"D:\Photos", r"C:\Work"]);
        assert_eq!(recent[0].open_count, 2);
        // The file's parent and the directly used folder are one entry.
        assert_eq!(recent[1].open_count, 2);
        assert_eq!(recent_folders(&connection, 1).unwrap().len(), 1);

        // Quick-switch folders stay out of file search and survive rescans.
        let hidden: i64 = connection
            .query_row(
                "SELECT hidden FROM items WHERE path=?1",
                [r"D:\Photos"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hidden, 1);
        reconcile_files(&connection, r"D:\", &[]).unwrap();
        assert_eq!(recent_folders(&connection, 10).unwrap().len(), 2);
    }

    #[test]
    fn folder_usage_covers_indexed_and_popup_recorded_items() {
        let connection = open_in_memory().unwrap();
        let indexed = FileRecord {
            kind: "file".into(),
            name: "Plan.docx".into(),
            path: "C:/Work/Plan.docx".into(),
            parent_path: Some("C:/Work".into()),
            mtime: None,
            size: None,
            source: file_source("C:/Work"),
        };
        let id = upsert_file(&connection, &indexed).unwrap();
        record_launch(&connection, id).unwrap();
        assert_eq!(
            file_item(&connection, id).unwrap(),
            Some(("C:/Work/Plan.docx".to_string(), false))
        );
        record_path_use(&connection, r"C:\Work\中文.txt", "file", "explorer_filter").unwrap();
        record_path_use(&connection, r"C:\Work\中文.txt", "file", "explorer_filter").unwrap();
        record_path_use(&connection, r"C:\Other\x.txt", "file", "explorer_filter").unwrap();

        let mut usage = usage_in_folder(&connection, r"c:\work\").unwrap();
        usage.sort();
        let summary: Vec<(&str, i64)> = usage
            .iter()
            .map(|(path, count, _)| (path.as_str(), *count))
            .collect();
        assert_eq!(
            summary,
            vec![("C:/Work/Plan.docx", 1), (r"C:\Work\中文.txt", 2)]
        );
        assert!(usage.iter().all(|(_, _, hours)| *hours <= 1));
        // Popup-recorded items stay out of file search.
        let hidden: i64 = connection
            .query_row(
                "SELECT hidden FROM items WHERE path=?1",
                [r"C:\Work\中文.txt"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(hidden, 1);
        let hidden_id: i64 = connection
            .query_row(
                "SELECT id FROM items WHERE path=?1",
                [r"C:\Work\中文.txt"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(file_item(&connection, hidden_id).unwrap(), None);
        // Drive roots keep their separator.
        record_path_use(&connection, r"D:\top.txt", "file", "explorer_filter").unwrap();
        assert_eq!(usage_in_folder(&connection, "D:/").unwrap().len(), 1);
    }
}
