use crate::error::AppResult;
use rusqlite::Connection;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct SearchResult {
    pub id: i64,
    pub kind: String,
    pub name: String,
    pub path: String,
    pub score: i64,
}

pub trait SearchProvider: Send + Sync {
    fn search(&self, query: &str, limit: usize) -> AppResult<Vec<SearchResult>>;
}

/// SQLite-backed provider used by the M1 application search and by later
/// providers through the same trait.
#[derive(Clone)]
pub struct SqliteSearchProvider {
    connection: Arc<Mutex<Connection>>,
}

impl SqliteSearchProvider {
    pub fn new(connection: Arc<Mutex<Connection>>) -> Self {
        Self { connection }
    }
}

impl SearchProvider for SqliteSearchProvider {
    fn search(&self, query: &str, limit: usize) -> AppResult<Vec<SearchResult>> {
        let query = normalize(query);
        let connection = self
            .connection
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        let mut statement = connection.prepare(
            "SELECT i.id, i.kind, i.name, i.path, i.normalized_name, i.aliases, \
             COALESCE(u.open_count, 0), \
             COALESCE(CAST((strftime('%s', 'now') - strftime('%s', u.last_opened_at)) / 3600 AS INTEGER), 999999) \
             FROM items i LEFT JOIN usage_stats u ON u.item_id=i.id \
             WHERE i.kind='app' AND i.hidden=0",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(Candidate {
                id: row.get(0)?,
                kind: row.get(1)?,
                name: row.get(2)?,
                path: row.get(3)?,
                normalized_name: row.get(4)?,
                aliases: row.get(5)?,
                open_count: row.get(6)?,
                recency_hours: row.get(7)?,
            })
        })?;

        let mut results = rows
            .filter_map(Result::ok)
            .filter_map(|candidate| {
                fuzzy_score(&query, &candidate.normalized_name, &candidate.aliases).map(|score| {
                    SearchResult {
                        id: candidate.id,
                        kind: candidate.kind,
                        name: candidate.name,
                        path: candidate.path,
                        score: score
                            + candidate.open_count.min(100) * 2
                            + (100 - candidate.recency_hours.min(100)),
                    }
                })
            })
            .collect::<Vec<_>>();
        results.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
        results.truncate(limit.max(1));
        Ok(results)
    }
}

impl SqliteSearchProvider {
    pub fn search_files(&self, query: &str, limit: usize) -> AppResult<Vec<SearchResult>> {
        self.search_files_by_kind(query, limit, false)
    }

    pub fn search_files_by_kind(
        &self,
        query: &str,
        limit: usize,
        directories_only: bool,
    ) -> AppResult<Vec<SearchResult>> {
        let normalized_query = normalize(query);
        let match_query = fts_query(&normalized_query);
        if match_query.is_empty() {
            return Ok(Vec::new());
        }
        let connection = self
            .connection
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        Ok(query_files(
            &connection,
            &normalized_query,
            &match_query,
            limit,
            directories_only,
        )?)
    }

    /// [`Self::search_files`] that stops as soon as `cancelled` returns true.
    /// The check runs inside SQLite's progress handler, so a superseded query
    /// aborts mid-scan instead of running to completion (M4.1 pitfall #12).
    /// `Ok(None)` means the query was cancelled.
    pub fn search_files_cancellable<F>(
        &self,
        query: &str,
        limit: usize,
        mut cancelled: F,
    ) -> AppResult<Option<Vec<SearchResult>>>
    where
        F: FnMut() -> bool + Send + 'static,
    {
        let normalized_query = normalize(query);
        let match_query = fts_query(&normalized_query);
        if match_query.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let connection = self
            .connection
            .lock()
            .map_err(|_| crate::error::AppError::State("database lock poisoned".into()))?;
        // The lock may have been contended: skip work that is already stale.
        if cancelled() {
            return Ok(None);
        }
        // The handler lives only while we hold the connection lock, so it can
        // never interrupt another user of the shared connection.
        let _ = connection.progress_handler(CANCEL_CHECK_OPS, Some(cancelled));
        let result = query_files(&connection, &normalized_query, &match_query, limit, false);
        let _ = connection.progress_handler(0, None::<fn() -> bool>);
        match result {
            Ok(results) => Ok(Some(results)),
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// SQLite virtual-machine steps between two cancellation checks.
const CANCEL_CHECK_OPS: i32 = 1_000;

fn query_files(
    connection: &Connection,
    normalized_query: &str,
    match_query: &str,
    limit: usize,
    directories_only: bool,
) -> rusqlite::Result<Vec<SearchResult>> {
    let mut statement = connection.prepare(
        "SELECT i.id, i.kind, i.name, i.path, bm25(items_fts, 5.0, 2.0, 1.0),
                COALESCE(u.open_count, 0),
                COALESCE(CAST((strftime('%s', 'now') - strftime('%s', u.last_opened_at)) / 3600 AS INTEGER), 999999)
         FROM items_fts JOIN items i ON i.id=items_fts.rowid
         LEFT JOIN usage_stats u ON u.item_id=i.id
         WHERE items_fts MATCH ?1 AND i.kind IN ('file', 'directory') AND i.hidden=0
           AND (?3=0 OR i.kind='directory')
         ORDER BY CASE WHEN i.normalized_name=?2 THEN 0
                       WHEN substr(i.normalized_name, 1, length(?2))=?2 THEN 1 ELSE 2 END,
                  bm25(items_fts, 5.0, 2.0, 1.0) LIMIT ?4",
    )?;
    let rows = statement.query_map(
        rusqlite::params![
            match_query,
            normalized_query,
            directories_only,
            limit.max(1) as i64 * 4
        ],
        |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, f64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        },
    )?;
    let mut results = rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(id, kind, name, path, bm25, open_count, recency_hours)| {
            let score = file_score(
                normalized_query,
                &name,
                &path,
                bm25,
                open_count,
                recency_hours,
            );
            SearchResult {
                id,
                kind,
                name,
                path,
                score,
            }
        })
        .collect::<Vec<_>>();
    results.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.path.cmp(&right.path))
    });
    results.truncate(limit.max(1));
    Ok(results)
}

fn fts_query(query: &str) -> String {
    query
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| format!("{token}*"))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn file_score(
    query: &str,
    name: &str,
    path: &str,
    bm25: f64,
    open_count: i64,
    recency_hours: i64,
) -> i64 {
    let name = normalize(name);
    let path = normalize(path);
    let exact_name = name == query;
    let name_match = if exact_name {
        1_000
    } else if name.starts_with(query) {
        700
    } else if name.contains(query) {
        500
    } else {
        200
    };
    let path_match = if path == query {
        450
    } else if path.contains(query) {
        250
    } else {
        80
    };
    let token_bonus = query
        .split_whitespace()
        .filter(|token| name.contains(token))
        .count() as i64
        * 40;
    name_match + path_match + token_bonus + open_count.min(100) * 2 + (100 - recency_hours.min(100))
        - (bm25 * 10.0) as i64
}

#[derive(Debug)]
struct Candidate {
    id: i64,
    kind: String,
    name: String,
    path: String,
    normalized_name: String,
    aliases: String,
    open_count: i64,
    recency_hours: i64,
}

fn normalize(value: &str) -> String {
    value.chars().flat_map(char::to_lowercase).collect()
}

/// Scores an ordered subsequence match. Contiguous and word-boundary matches
/// are preferred while still allowing typo-like gaps.
pub(crate) fn fuzzy_score(query: &str, name: &str, aliases: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let name_score = subsequence_score(query, name);
    let alias_score = subsequence_score(query, &normalize(aliases));
    name_score.or(alias_score)
}

fn subsequence_score(query: &str, candidate: &str) -> Option<i64> {
    let query_chars = query.chars().collect::<Vec<_>>();
    let candidate_chars = candidate.chars().collect::<Vec<_>>();
    let mut cursor = 0;
    let mut score = 0;
    let mut previous = None;
    for character in query_chars {
        let index = candidate_chars[cursor..]
            .iter()
            .position(|value| *value == character)?
            + cursor;
        score += 10;
        if previous.is_some_and(|previous| index == previous + 1) {
            score += 8;
        }
        if index == 0 || !candidate_chars[index - 1].is_alphanumeric() {
            score += 4;
        }
        previous = Some(index);
        cursor = index + 1;
    }
    Some(score - (candidate_chars.len() as i64 - query.chars().count() as i64).min(20))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, ApplicationRecord};

    #[test]
    fn fuzzy_matching_prefers_contiguous_name() {
        assert!(
            fuzzy_score("note", "notepad", "").unwrap()
                > fuzzy_score("note", "OneNote", "").unwrap()
        );
        assert!(fuzzy_score("vsc", "visual studio code", "").is_some());
        assert!(fuzzy_score("xyz", "notepad", "").is_none());
    }

    #[test]
    fn provider_ranks_usage_after_matching() {
        let connection = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
        let first = ApplicationRecord {
            name: "Editor One".into(),
            path: "one.lnk".into(),
            aliases: "".into(),
            parent_path: None,
            source: "test".into(),
        };
        let second = ApplicationRecord {
            name: "Editor Two".into(),
            path: "two.lnk".into(),
            aliases: "".into(),
            parent_path: None,
            source: "test".into(),
        };
        let first_id = db::upsert_application(&connection.lock().unwrap(), &first).unwrap();
        let _ = db::upsert_application(&connection.lock().unwrap(), &second).unwrap();
        db::record_launch(&connection.lock().unwrap(), first_id).unwrap();
        let results = SqliteSearchProvider::new(connection)
            .search("editor", 10)
            .unwrap();
        assert_eq!(results.first().unwrap().name, "Editor One");
    }

    #[test]
    fn file_provider_matches_name_and_path_with_fts() {
        let connection = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
        let file = db::FileRecord {
            kind: "file".into(),
            name: "Quarterly Notes.txt".into(),
            path: "C:/Work/Reports/Quarterly Notes.txt".into(),
            parent_path: Some("C:/Work/Reports".into()),
            mtime: None,
            size: Some(10),
            source: "file_index:C:/Work".into(),
        };
        db::upsert_file(&connection.lock().unwrap(), &file).unwrap();
        let results = SqliteSearchProvider::new(connection)
            .search_files("reports", 10)
            .unwrap();
        assert_eq!(results.first().unwrap().name, "Quarterly Notes.txt");
    }

    #[test]
    fn hot_file_query_stays_under_300ms_with_100k_rows() {
        let connection = bench_connection();
        let started = std::time::Instant::now();
        let results = SqliteSearchProvider::new(connection)
            .search_files("target", 8)
            .unwrap();
        assert!(!results.is_empty());
        assert!(started.elapsed() < std::time::Duration::from_millis(300));
    }

    #[test]
    fn exact_english_directory_is_not_lost_among_path_matches_and_dialog_search_filters_before_limit(
    ) {
        let connection = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
        {
            let connection = connection.lock().unwrap();
            for index in 0..100 {
                db::upsert_file(
                    &connection,
                    &db::FileRecord {
                        kind: "file".into(),
                        name: format!("english lesson {index}.txt"),
                        path: format!("E:/english/english lesson {index}.txt"),
                        parent_path: Some("E:/english".into()),
                        mtime: None,
                        size: None,
                        source: db::file_source("E:/"),
                    },
                )
                .unwrap();
            }
            db::upsert_file(
                &connection,
                &db::FileRecord {
                    kind: "directory".into(),
                    name: "english".into(),
                    path: "E:/english".into(),
                    parent_path: Some("E:/".into()),
                    mtime: None,
                    size: None,
                    source: db::file_source("E:/"),
                },
            )
            .unwrap();
        }
        let provider = SqliteSearchProvider::new(connection);
        assert_eq!(
            provider.search_files("English", 1).unwrap()[0].path,
            "E:/english"
        );
        let folders = provider.search_files_by_kind("English", 8, true).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].path, "E:/english");
    }

    fn bench_connection() -> Arc<Mutex<Connection>> {
        let connection = Arc::new(Mutex::new(db::open_in_memory().unwrap()));
        {
            let connection = connection.lock().unwrap();
            let transaction = connection.unchecked_transaction().unwrap();
            {
                let mut statement = transaction
                    .prepare("INSERT INTO items(kind, name, path, normalized_name, source) VALUES ('file', ?1, ?2, ?3, 'file_index:test')")
                    .unwrap();
                for index in 0..100_000 {
                    let name = if index % 1_000 == 0 {
                        format!("Target Report {index}.txt")
                    } else {
                        format!("Document {index}.txt")
                    };
                    let path = format!("C:/Bench/{name}");
                    statement
                        .execute(rusqlite::params![name, path, name.to_lowercase()])
                        .unwrap();
                }
            }
            transaction.commit().unwrap();
        }
        connection
    }

    #[test]
    fn superseded_file_query_aborts_mid_scan_and_leaves_the_connection_usable() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let connection = bench_connection();
        let provider = SqliteSearchProvider::new(Arc::clone(&connection));

        // Not cancelled: identical to the plain search.
        let plain = provider.search_files("target", 8).unwrap();
        let kept = provider
            .search_files_cancellable("target", 8, || false)
            .unwrap();
        assert_eq!(kept, Some(plain));

        // Already stale before running: no work at all.
        assert_eq!(
            provider
                .search_files_cancellable("document", 8, || true)
                .unwrap(),
            None
        );

        // A newer query arrives while this one scans ~100k matches: the
        // progress handler stops it after a few checks.
        let checks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&checks);
        let cancelled = provider
            .search_files_cancellable("document", 8, move || {
                counter.fetch_add(1, Ordering::SeqCst) >= 3
            })
            .unwrap();
        assert_eq!(cancelled, None);
        assert_eq!(
            checks.load(Ordering::SeqCst),
            4,
            "stopped at the first stale check"
        );

        // The handler is gone: other users of the shared connection run freely.
        assert_eq!(provider.search_files("document", 3).unwrap().len(), 3);
    }
}
