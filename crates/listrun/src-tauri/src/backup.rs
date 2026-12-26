//! Self-contained configuration and SQLite index backups.

use crate::{
    config, db,
    error::{AppError, AppResult},
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
struct Manifest {
    format_version: u32,
    settings_file: String,
    database_file: String,
}

pub fn create(paths: &config::AppPaths, connection: &Connection) -> AppResult<PathBuf> {
    paths.ensure_dirs()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| AppError::State(error.to_string()))?
        .as_secs();
    let directory = paths
        .data_dir
        .join("backups")
        .join(format!("listrun-{stamp}"));
    fs::create_dir_all(&directory)?;
    let settings = if paths.settings.exists() {
        fs::read(&paths.settings)?
    } else {
        serde_json::to_vec_pretty(&config::AppConfig::default())?
    };
    let settings_path = directory.join("settings.json");
    fs::write(&settings_path, settings)?;

    let database_path = directory.join("listrun.sqlite3");
    // SQLite creates a consistent snapshot even while the index writer is
    // active; copying only the main file could omit uncheckpointed WAL data.
    connection.execute("VACUUM INTO ?1", [database_path.to_string_lossy().as_ref()])?;
    let manifest = Manifest {
        format_version: FORMAT_VERSION,
        settings_file: "settings.json".into(),
        database_file: "listrun.sqlite3".into(),
    };
    fs::write(
        directory.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(directory)
}

pub fn validate(directory: &Path) -> AppResult<config::AppConfig> {
    let manifest: Manifest = serde_json::from_slice(&fs::read(directory.join("manifest.json"))?)?;
    if manifest.format_version != FORMAT_VERSION
        || manifest.settings_file != "settings.json"
        || manifest.database_file != "listrun.sqlite3"
    {
        return Err(AppError::InvalidSetting("unsupported backup format".into()));
    }
    let settings: config::AppConfig =
        serde_json::from_slice(&fs::read(directory.join(&manifest.settings_file))?)?;
    settings.validate()?;
    let database = directory.join(&manifest.database_file);
    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let integrity: String = connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(AppError::Db(rusqlite::Error::InvalidQuery));
    }
    Ok(settings)
}

pub fn restore(
    directory: &Path,
    paths: &config::AppPaths,
    connection: &Connection,
) -> AppResult<config::AppConfig> {
    let settings = validate(directory)?;
    db::restore_from(connection, &directory.join("listrun.sqlite3"))?;
    config::save(paths, &settings)?;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_round_trip_restores_settings_and_index() {
        let root = tempfile::tempdir().unwrap();
        let paths = config::AppPaths::from_data_dir(root.path().join("data"));
        let connection = db::open(&paths).unwrap();
        let mut settings = config::AppConfig {
            theme: "dark".into(),
            ..Default::default()
        };
        config::save(&paths, &settings).unwrap();
        connection.execute("INSERT INTO items(kind, name, path, normalized_name, source) VALUES ('file', 'Notes', 'C:/Notes.txt', 'notes', 'test')", []).unwrap();
        let backup = create(&paths, &connection).unwrap();
        settings.theme = "light".into();
        config::save(&paths, &settings).unwrap();
        connection.execute("DELETE FROM items", []).unwrap();
        let restored = restore(&backup, &paths, &connection).unwrap();
        assert_eq!(restored.theme, "dark");
        assert_eq!(
            connection
                .query_row::<i64, _, _>(
                    "SELECT count(*) FROM items WHERE path='C:/Notes.txt'",
                    [],
                    |row| row.get(0)
                )
                .unwrap(),
            1
        );
    }
}
