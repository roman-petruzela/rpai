//! Versioned schema migrations tracked with `PRAGMA user_version`.
//!
//! Migrations only add tables, columns and indexes. Version 1 is written to be
//! idempotent so databases created by earlier releases (which never set
//! `user_version`) are adopted without data changes.

use rusqlite::{Connection, Transaction};
use std::path::Path;

type Migration = fn(&Transaction<'_>) -> rusqlite::Result<()>;

const MIGRATIONS: &[Migration] = &[
    baseline,
    history_status,
    module_settings,
    knowledge_graph,
    legacy_observations,
];

pub fn latest_version() -> u32 {
    MIGRATIONS.len() as u32
}

pub fn run(connection: &mut Connection, database_path: &str) -> rusqlite::Result<()> {
    let current: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if current >= latest_version() {
        return Ok(());
    }

    if has_user_tables(connection)? {
        backup(connection, database_path, current)?;
    }

    for (index, migration) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let version = index as u32 + 1;
        let transaction = connection.transaction()?;
        migration(&transaction)?;
        transaction.pragma_update(None, "user_version", version)?;
        transaction.commit()?;
        tracing::info!(version, "applied database migration");
    }
    Ok(())
}

fn has_user_tables(connection: &Connection) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name LIKE 'sector_%')",
        [],
        |row| row.get(0),
    )
}

/// Writes a consistent copy of the database before changing its schema.
fn backup(connection: &Connection, database_path: &str, version: u32) -> rusqlite::Result<()> {
    if database_path == ":memory:" {
        return Ok(());
    }
    let target = format!("{database_path}-backup-v{version}");
    if Path::new(&target).exists() {
        tracing::info!(target = %target, "database backup already exists");
        return Ok(());
    }
    connection.execute("VACUUM INTO ?1", [&target])?;
    tracing::info!(target = %target, "database backed up before migration");
    Ok(())
}

fn column_exists(tx: &Transaction<'_>, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut statement = tx.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = statement.query_map([], |row| row.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Version 1: the schema used by earlier releases, including the in-place
/// upgrade of the first `sector_memory` format.
fn baseline(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS sector_profile (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sector_projects (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            category TEXT NOT NULL,
            content TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sector_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );

        CREATE INDEX IF NOT EXISTS idx_history_session_id ON sector_history(session_id, id);
        CREATE INDEX IF NOT EXISTS idx_projects_category ON sector_projects(category);

        CREATE TABLE IF NOT EXISTS sector_memory (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            memory_key TEXT,
            category TEXT NOT NULL DEFAULT 'general',
            content TEXT NOT NULL,
            embedding_model TEXT NOT NULL,
            embedding_json TEXT NOT NULL,
            confidence REAL NOT NULL DEFAULT 0,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        ",
    )?;

    if !column_exists(tx, "sector_memory", "memory_key")? {
        tx.execute("ALTER TABLE sector_memory ADD COLUMN memory_key TEXT", [])?;
    }
    if !column_exists(tx, "sector_memory", "confidence")? {
        tx.execute(
            "ALTER TABLE sector_memory ADD COLUMN confidence REAL NOT NULL DEFAULT 0",
            [],
        )?;
    }

    tx.execute_batch(
        "
        UPDATE sector_memory SET memory_key = 'legacy_' || id
        WHERE memory_key IS NULL OR TRIM(memory_key) = '';

        CREATE UNIQUE INDEX IF NOT EXISTS idx_memory_key ON sector_memory(memory_key);
        CREATE INDEX IF NOT EXISTS idx_memory_category ON sector_memory(category);
        CREATE INDEX IF NOT EXISTS idx_memory_model ON sector_memory(embedding_model);

        ",
    )
}

/// Version 2: marks assistant messages that were cut short.
fn history_status(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    if !column_exists(tx, "sector_history", "status")? {
        tx.execute(
            "ALTER TABLE sector_history ADD COLUMN status TEXT NOT NULL DEFAULT 'complete'",
            [],
        )?;
    }
    Ok(())
}

/// Version 3: the user's enable/disable choices for modules.
fn module_settings(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS module_settings (
            name TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL,
            updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );",
    )
}

/// Maps the old memory categories onto the graph's display categories.
fn graph_category(legacy: &str) -> &'static str {
    match legacy {
        "profile" => "people",
        "projects" | "goals" => "projects",
        "environment" => "shell",
        "workflow" => "tools",
        _ => "memory",
    }
}

/// Version 4: the knowledge graph (entities, relations, observations) and the
/// copy of `sector_memory` / `sector_projects` into it. The old tables stay.
fn knowledge_graph(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS entities (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            category TEXT NOT NULL,
            name TEXT NOT NULL,
            aliases TEXT NOT NULL DEFAULT '[]',
            description TEXT NOT NULL DEFAULT '',
            embedding_model TEXT,
            embedding_json TEXT,
            confidence REAL NOT NULL DEFAULT 0.5,
            use_count INTEGER NOT NULL DEFAULT 0,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            last_used_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            legacy_key TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_entities_category ON entities(category);
        CREATE INDEX IF NOT EXISTS idx_entities_name ON entities(name);

        CREATE TABLE IF NOT EXISTS relations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            from_id INTEGER NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            to_id INTEGER NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            kind TEXT NOT NULL,
            weight REAL NOT NULL DEFAULT 1.0,
            source TEXT NOT NULL DEFAULT 'chat',
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
            UNIQUE (from_id, to_id, kind)
        );
        CREATE INDEX IF NOT EXISTS idx_relations_to ON relations(to_id);

        CREATE TABLE IF NOT EXISTS observations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            entity_id INTEGER NOT NULL REFERENCES entities(id) ON DELETE CASCADE,
            content TEXT NOT NULL,
            embedding_model TEXT,
            embedding_json TEXT,
            source TEXT NOT NULL DEFAULT 'chat',
            source_url TEXT,
            confidence REAL NOT NULL DEFAULT 0.5,
            superseded_by INTEGER,
            created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_observations_entity ON observations(entity_id);
        ",
    )?;

    // sector_memory -> entity, keeping the key as name and the old row id for
    // traceability. Embeddings are copied as they are.
    let memories: Vec<(String, String, String, String, String, f64)> = {
        let mut statement = tx.prepare(
            "SELECT memory_key, category, content, embedding_model, embedding_json, confidence
             FROM sector_memory ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })?;
        rows.collect::<Result<_, _>>()?
    };
    for (key, category, content, model, embedding, confidence) in memories {
        tx.execute(
            "INSERT INTO entities (category, name, description, embedding_model, embedding_json,
                                   confidence, legacy_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                graph_category(&category),
                key,
                content,
                model,
                embedding,
                confidence,
                format!("memory:{key}")
            ],
        )?;
    }

    let projects: Vec<(i64, String, String)> = {
        let mut statement =
            tx.prepare("SELECT id, category, content FROM sector_projects ORDER BY id")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    for (id, category, content) in projects {
        let name: String = content.chars().take(60).collect();
        let category = if category.trim().is_empty() {
            "projects"
        } else {
            graph_category(&category)
        };
        tx.execute(
            "INSERT INTO entities (category, name, description, legacy_key)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![category, name, content, format!("project:{id}")],
        )?;
    }
    Ok(())
}

/// Version 5: every entity imported from the legacy tables gets an
/// observation (its description with the copied embedding), so recall treats
/// old and new knowledge the same way. The legacy tables are frozen.
fn legacy_observations(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "INSERT INTO observations (entity_id, content, embedding_model, embedding_json, source, confidence)
         SELECT id, description, embedding_model, embedding_json, 'legacy', confidence
         FROM entities
         WHERE legacy_key IS NOT NULL AND description <> ''
           AND NOT EXISTS (SELECT 1 FROM observations o WHERE o.entity_id = entities.id);",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_legacy_database_without_losing_rows() {
        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE sector_history (id INTEGER PRIMARY KEY AUTOINCREMENT,
                    session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT NOT NULL,
                    created_at DATETIME DEFAULT CURRENT_TIMESTAMP);
                 INSERT INTO sector_history (session_id, role, content) VALUES ('s', 'user', 'hi');
                 CREATE TABLE sector_memory (id INTEGER PRIMARY KEY AUTOINCREMENT,
                    category TEXT NOT NULL DEFAULT 'general', content TEXT NOT NULL,
                    embedding_model TEXT NOT NULL, embedding_json TEXT NOT NULL);
                 INSERT INTO sector_memory (content, embedding_model, embedding_json)
                    VALUES ('old', 'm', '[1.0]');",
            )
            .unwrap();

        run(&mut connection, ":memory:").unwrap();
        run(&mut connection, ":memory:").unwrap();

        let status: String = connection
            .query_row("SELECT status FROM sector_history", [], |r| r.get(0))
            .unwrap();
        assert_eq!(status, "complete");
        let key: String = connection
            .query_row("SELECT memory_key FROM sector_memory", [], |r| r.get(0))
            .unwrap();
        assert_eq!(key, "legacy_1");
        let version: u32 = connection
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, latest_version());
    }

    #[test]
    fn graph_migration_copies_legacy_rows() {
        let mut connection = Connection::open_in_memory().unwrap();
        // Apply the first three migrations only, then add data and upgrade.
        for (index, migration) in MIGRATIONS.iter().take(3).enumerate() {
            let tx = connection.transaction().unwrap();
            migration(&tx).unwrap();
            tx.pragma_update(None, "user_version", index as u32 + 1)
                .unwrap();
            tx.commit().unwrap();
        }
        connection
            .execute_batch(
                "INSERT INTO sector_memory (memory_key, category, content, embedding_model, embedding_json)
                    VALUES ('os', 'environment', 'Uses Arch', 'm', '[1.0]');
                 INSERT INTO sector_projects (category, content) VALUES ('projects', 'rpai v2');",
            )
            .unwrap();
        run(&mut connection, ":memory:").unwrap();
        let rows: Vec<(String, String)> = connection
            .prepare("SELECT category, name FROM entities ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(
            rows,
            vec![
                ("shell".to_string(), "os".to_string()),
                ("projects".to_string(), "rpai v2".to_string())
            ]
        );
        let legacy: i64 = connection
            .query_row("SELECT COUNT(*) FROM sector_memory", [], |r| r.get(0))
            .unwrap();
        assert_eq!(legacy, 1);
    }
}
