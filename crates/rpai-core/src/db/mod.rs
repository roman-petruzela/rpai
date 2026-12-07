//! SQLite storage: conversation history, profile and project notes.
//!
//! All database work runs on Tokio's blocking pool through [`Db::call`], so
//! the connection mutex is never held across an `.await` and SQLite I/O never
//! blocks async worker threads.

mod migrations;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::{
    collections::HashSet,
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::llm::Message;
use std::path::Path;

const MAX_PROJECT_TERMS: usize = 8;
const MAX_PROJECT_RESULTS: usize = 5;
/// Long messages are shortened when replayed as context to bound prompt size.
const MAX_HISTORY_MESSAGE_CHARS: usize = 3000;

#[derive(Debug)]
pub struct DbError(String);

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "database error: {}", self.0)
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        Self(error.to_string())
    }
}

#[derive(Clone)]
pub struct Db {
    connection: Arc<Mutex<Connection>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStatus {
    Complete,
    /// Generation stopped early (client disconnect or stream failure).
    Interrupted,
}

impl MessageStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Serialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub status: String,
    pub created_at: String,
}

impl Db {
    pub fn open(path: &str) -> Result<Self, DbError> {
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;
        migrations::run(&mut connection, path)?;
        tracing::info!(
            schema_version = migrations::latest_version(),
            "database ready"
        );
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    /// Runs a closure against the connection on the blocking thread pool.
    pub async fn call<T, F>(&self, operation: F) -> Result<T, DbError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, DbError> + Send + 'static,
    {
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = connection
                .lock()
                .map_err(|_| DbError("connection mutex poisoned".into()))?;
            operation(&mut guard)
        })
        .await
        .map_err(|error| DbError(format!("blocking task failed: {error}")))?
    }

    pub async fn save_message(
        &self,
        session_id: &str,
        role: &'static str,
        content: &str,
        status: MessageStatus,
    ) -> Result<i64, DbError> {
        if content.trim().is_empty() {
            return Err(DbError("refusing to save an empty message".into()));
        }
        let (session_id, content) = (session_id.to_string(), content.to_string());
        self.call(move |c| {
            c.execute(
                "INSERT INTO sector_history (session_id, role, content, status)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session_id, role, content, status.as_str()],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// Loads recent messages for the model context.
    ///
    /// The window start only moves in steps of `limit / 2` messages. A window
    /// that slid by one message every turn would change the prompt prefix each
    /// time and defeat Ollama's prompt cache; a stepped window keeps the
    /// prefix identical for several turns. The window holds between `limit`
    /// and `limit + step - 1` messages.
    pub async fn load_context_history(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<Message>, DbError> {
        let session_id = session_id.to_string();
        self.call(move |c| {
            let total: i64 = c.query_row(
                "SELECT COUNT(*) FROM sector_history WHERE session_id = ?1",
                params![session_id],
                |row| row.get(0),
            )?;
            let offset = window_start(total as usize, limit);
            let mut statement = c.prepare(
                "SELECT role, content FROM sector_history
                 WHERE session_id = ?1 AND role IN ('user', 'assistant')
                 ORDER BY id ASC LIMIT -1 OFFSET ?2",
            )?;
            let rows = statement.query_map(params![session_id, offset as i64], |row| {
                let role: String = row.get(0)?;
                let content: String = row.get(1)?;
                Ok(Message::new(
                    &role,
                    crate::text::truncate_chars(&content, MAX_HISTORY_MESSAGE_CHARS),
                ))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// Recent history for display in clients.
    pub async fn recent_history(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>, DbError> {
        let session_id = session_id.to_string();
        self.call(move |c| {
            let mut statement = c.prepare(
                "SELECT id, role, content, status, COALESCE(created_at, '') FROM (
                     SELECT * FROM sector_history WHERE session_id = ?1
                     ORDER BY id DESC LIMIT ?2
                 ) ORDER BY id ASC",
            )?;
            let rows = statement.query_map(params![session_id, limit as i64], |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    role: row.get(1)?,
                    content: row.get(2)?,
                    status: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn load_profile(&self) -> Result<Vec<(String, String)>, DbError> {
        self.call(|c| {
            let mut statement =
                c.prepare("SELECT key, value FROM sector_profile ORDER BY key ASC")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    pub async fn set_profile_value(&self, key: &str, value: &str) -> Result<(), DbError> {
        let (key, value) = (key.trim().to_string(), value.trim().to_string());
        if key.is_empty() || value.is_empty() {
            return Err(DbError("profile key and value cannot be empty".into()));
        }
        self.call(move |c| {
            c.execute(
                "INSERT INTO sector_profile (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }

    /// Returns whether a value was deleted.
    pub async fn delete_profile_value(&self, key: &str) -> Result<bool, DbError> {
        let key = key.to_string();
        self.call(move |c| {
            Ok(c.execute("DELETE FROM sector_profile WHERE key = ?1", params![key])? > 0)
        })
        .await
    }

    pub async fn save_project(&self, category: &str, content: &str) -> Result<i64, DbError> {
        let (category, content) = (category.trim().to_string(), content.trim().to_string());
        if category.is_empty() || content.is_empty() {
            return Err(DbError(
                "project category and content cannot be empty".into(),
            ));
        }
        self.call(move |c| {
            c.execute(
                "INSERT INTO sector_projects (category, content) VALUES (?1, ?2)",
                params![category, content],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    pub async fn has_projects(&self) -> Result<bool, DbError> {
        self.call(|c| {
            Ok(
                c.query_row("SELECT 1 FROM sector_projects LIMIT 1", [], |_| Ok(()))
                    .optional()?
                    .is_some(),
            )
        })
        .await
    }

    /// Keyword search over project notes.
    pub async fn search_projects(&self, query: &str) -> Result<Vec<String>, DbError> {
        let terms = extract_terms(query);
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        self.call(move |c| {
            let mut statement = c.prepare(
                "SELECT category, content FROM sector_projects
                 WHERE content LIKE ?1 ESCAPE '\\' OR category LIKE ?1 ESCAPE '\\'
                 ORDER BY id DESC LIMIT 3",
            )?;
            let mut results = Vec::new();
            let mut seen = HashSet::new();
            for term in terms {
                let pattern = format!("%{}%", escape_like(&term));
                let rows = statement.query_map(params![pattern], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (category, content) = row?;
                    if seen.insert((category.clone(), content.clone())) {
                        results.push(format!("[{category}] {content}"));
                    }
                    if results.len() >= MAX_PROJECT_RESULTS {
                        return Ok(results);
                    }
                }
            }
            Ok(results)
        })
        .await
    }
}

impl Db {
    pub async fn load_module_settings(
        &self,
    ) -> Result<std::collections::HashMap<String, bool>, DbError> {
        self.call(|c| {
            let mut statement = c.prepare("SELECT name, enabled FROM module_settings")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    pub async fn set_module_enabled(&self, name: &str, enabled: bool) -> Result<(), DbError> {
        let name = name.to_string();
        self.call(move |c| {
            c.execute(
                "INSERT INTO module_settings (name, enabled) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET enabled = excluded.enabled, updated_at = CURRENT_TIMESTAMP",
                params![name, enabled],
            )?;
            Ok(())
        })
        .await
    }
}

fn window_start(total: usize, limit: usize) -> usize {
    if total <= limit {
        return 0;
    }
    let step = (limit / 2).max(1);
    ((total - limit) / step) * step
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn extract_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    for word in query.split(|c: char| !c.is_alphanumeric()) {
        if word.chars().count() < 3 {
            continue;
        }
        if seen.insert(word.to_lowercase()) {
            terms.push(word.to_string());
        }
        if terms.len() >= MAX_PROJECT_TERMS {
            break;
        }
    }
    terms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_window_moves_in_steps() {
        assert_eq!(window_start(5, 10), 0);
        assert_eq!(window_start(10, 10), 0);
        assert_eq!(window_start(14, 10), 0);
        assert_eq!(window_start(15, 10), 5);
        assert_eq!(window_start(19, 10), 5);
        assert_eq!(window_start(20, 10), 10);
    }

    #[tokio::test]
    async fn saves_and_loads_history() {
        let db = Db::open(":memory:").unwrap();
        db.save_message("s", "user", "ahoj", MessageStatus::Complete)
            .await
            .unwrap();
        db.save_message("s", "assistant", "dobrý den", MessageStatus::Interrupted)
            .await
            .unwrap();
        let context = db.load_context_history("s", 10).await.unwrap();
        assert_eq!(context.len(), 2);
        let recent = db.recent_history("s", 10).await.unwrap();
        assert_eq!(recent[1].status, "interrupted");
        assert!(db
            .save_message("s", "user", "  ", MessageStatus::Complete)
            .await
            .is_err());

        db.set_module_enabled("search", false).await.unwrap();
        db.set_module_enabled("search", true).await.unwrap();
        db.set_module_enabled("thermal", false).await.unwrap();
        let settings = db.load_module_settings().await.unwrap();
        assert_eq!(settings.get("search"), Some(&true));
        assert_eq!(settings.get("thermal"), Some(&false));
    }
}

/// `(legacy memories, graph entities)` in a database file; missing tables count as 0.
pub fn row_counts(path: &Path) -> Result<(i64, i64), DbError> {
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let count = |table: &str| -> i64 {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap_or(0)
    };
    Ok((count("sector_memory"), count("entities")))
}

/// Copies a pre-v2 database (`./rpai.db`) into `target` on first run. The
/// original is never modified or removed. Returns whether a copy was made.
pub fn import_legacy(legacy: &Path, target: &Path) -> Result<bool, DbError> {
    if target.exists() || !legacy.exists() {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| DbError(format!("cannot create {}: {e}", parent.display())))?;
    }
    let source = Connection::open_with_flags(legacy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // Write to a temporary file first so a failure never leaves a truncated target.
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".importing");
    let tmp = std::path::PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    source.execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])?;
    std::fs::rename(&tmp, target)
        .map_err(|e| DbError(format!("cannot place {}: {e}", target.display())))?;
    Ok(true)
}

/// Explicit import for `rpai import`: an existing target is first set aside as
/// `<target>.pre-import` (never deleted), then replaced by a copy of `legacy`.
pub fn import_replace(legacy: &Path, target: &Path) -> Result<(), DbError> {
    if target.exists() {
        let mut aside = target.as_os_str().to_owned();
        aside.push(".pre-import");
        std::fs::rename(target, &aside)
            .map_err(|e| DbError(format!("cannot move {}: {e}", target.display())))?;
        for suffix in ["-wal", "-shm"] {
            let mut sidecar = target.as_os_str().to_owned();
            sidecar.push(suffix);
            let _ = std::fs::remove_file(sidecar);
        }
    }
    import_legacy(legacy, target)?;
    Ok(())
}

#[cfg(test)]
mod import_tests {
    use super::*;

    #[test]
    fn copies_once_and_keeps_original() {
        let dir = std::env::temp_dir().join(format!("rpai-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let legacy = dir.join("old.db");
        let target = dir.join("new/rpai.db");
        let _ = std::fs::remove_file(&legacy);
        let connection = Connection::open(&legacy).expect("open");
        connection
            .execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1);")
            .expect("seed");
        drop(connection);

        assert!(import_legacy(&legacy, &target).expect("import"));
        assert!(!import_legacy(&legacy, &target).expect("second"));
        assert!(legacy.exists());
        let copy = Connection::open(&target).expect("open copy");
        let n: i64 = copy
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .expect("count");
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
