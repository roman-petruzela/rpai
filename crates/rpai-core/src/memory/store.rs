//! Long-term memory storage and semantic recall.

use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::{db::Db, llm::Roles};

/// Minimum cosine similarity for a memory to be considered relevant.
const MIN_SIMILARITY: f32 = 0.45;
/// Above this similarity a new memory replaces the existing one instead of
/// being stored as a near-duplicate.
const DUPLICATE_SIMILARITY: f32 = 0.92;
const MAX_MEMORY_CHARS: usize = 500;

pub const CATEGORIES: &[&str] = &[
    "profile",
    "preferences",
    "projects",
    "goals",
    "environment",
    "workflow",
    "general",
];

#[derive(Clone, Debug, Serialize)]
pub struct MemoryRecord {
    pub id: i64,
    pub key: String,
    pub category: String,
    pub content: String,
    pub confidence: f32,
    pub updated_at: String,
}

#[derive(Clone, Debug)]
pub struct MemoryMatch {
    pub record: MemoryRecord,
    pub similarity: f32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpsertOutcome {
    Created,
    Updated,
    Unchanged,
}

pub fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 80
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

pub fn normalize_category(category: &str) -> &'static str {
    CATEGORIES
        .iter()
        .find(|known| **known == category)
        .copied()
        .unwrap_or("general")
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }
    let (mut dot, mut norm_a, mut norm_b) = (0.0_f32, 0.0_f32, 0.0_f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denominator = norm_a.sqrt() * norm_b.sqrt();
    if denominator <= f32::EPSILON {
        return None;
    }
    let score = dot / denominator;
    score.is_finite().then_some(score)
}

struct Embedded {
    record: MemoryRecord,
    embedding: Vec<f32>,
}

async fn load_embedded(db: &Db, model: &str) -> Result<Vec<Embedded>, String> {
    let model = model.to_string();
    let rows = db
        .call(move |c| {
            let mut statement = c.prepare(
                "SELECT id, memory_key, category, content, confidence,
                        COALESCE(updated_at, ''), embedding_json
                 FROM sector_memory WHERE embedding_model = ?1",
            )?;
            let rows = statement.query_map(params![model], |row| {
                Ok((
                    MemoryRecord {
                        id: row.get(0)?,
                        key: row.get(1)?,
                        category: row.get(2)?,
                        content: row.get(3)?,
                        confidence: row.get(4)?,
                        updated_at: row.get(5)?,
                    },
                    row.get::<_, String>(6)?,
                ))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(|e| e.to_string())?;

    Ok(rows
        .into_iter()
        .filter_map(|(record, json)| match serde_json::from_str(&json) {
            Ok(embedding) => Some(Embedded { record, embedding }),
            Err(error) => {
                tracing::warn!(memory_id = record.id, %error, "skipping memory with invalid embedding");
                None
            }
        })
        .collect())
}

fn rank(stored: Vec<Embedded>, query: &[f32], threshold: f32, limit: usize) -> Vec<MemoryMatch> {
    let mut matches: Vec<MemoryMatch> = stored
        .into_iter()
        .filter_map(|memory| {
            let similarity = cosine_similarity(query, &memory.embedding)?;
            (similarity >= threshold).then_some(MemoryMatch {
                record: memory.record,
                similarity,
            })
        })
        .collect();
    matches.sort_by(|a, b| b.similarity.total_cmp(&a.similarity));
    matches.truncate(limit);
    matches
}

/// Returns memories relevant to `query`, most relevant first.
pub async fn recall(
    db: &Db,
    roles: &Roles,
    query: &str,
    limit: usize,
) -> Result<Vec<MemoryMatch>, String> {
    if query.trim().is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let stored = load_embedded(db, &roles.embeddings.model).await?;
    if stored.is_empty() {
        return Ok(Vec::new());
    }
    let query = roles
        .embeddings
        .embed(&format!("search_query: {query}"))
        .await
        .map_err(|e| e.to_string())?;
    Ok(rank(stored, &query, MIN_SIMILARITY, limit))
}

/// Inserts a memory or updates the existing one with the same key or with
/// near-identical meaning, so facts are refreshed instead of duplicated.
pub async fn upsert(
    db: &Db,
    roles: &Roles,
    key: &str,
    category: &str,
    content: &str,
    confidence: f32,
) -> Result<UpsertOutcome, String> {
    let (key, content) = (key.trim().to_string(), content.trim().to_string());
    if !valid_key(&key) {
        return Err("invalid memory key".into());
    }
    if content.is_empty() || content.chars().count() > MAX_MEMORY_CHARS {
        return Err("memory content is empty or too long".into());
    }
    if !(0.0..=1.0).contains(&confidence) {
        return Err("memory confidence out of range".into());
    }

    let model = roles.embeddings.model.clone();
    let embedding = roles
        .embeddings
        .embed(&format!("search_document: {content}"))
        .await
        .map_err(|e| e.to_string())?;

    let duplicate = rank(
        load_embedded(db, &model).await?,
        &embedding,
        DUPLICATE_SIMILARITY,
        1,
    )
    .into_iter()
    .next()
    .filter(|m| m.record.key != key);
    let embedding_json = serde_json::to_string(&embedding).map_err(|e| e.to_string())?;
    let category = normalize_category(category);

    db.call(move |c| {
        let target_key = match &duplicate {
            Some(existing) => existing.record.key.clone(),
            None => key,
        };
        let previous: Option<String> = c
            .query_row(
                "SELECT content FROM sector_memory WHERE memory_key = ?1",
                params![target_key],
                |row| row.get(0),
            )
            .optional()?;
        if previous.as_deref() == Some(content.as_str()) {
            return Ok(UpsertOutcome::Unchanged);
        }
        c.execute(
            "INSERT INTO sector_memory
                (memory_key, category, content, embedding_model, embedding_json, confidence)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(memory_key) DO UPDATE SET
                category = excluded.category,
                content = excluded.content,
                embedding_model = excluded.embedding_model,
                embedding_json = excluded.embedding_json,
                confidence = excluded.confidence,
                updated_at = CURRENT_TIMESTAMP",
            params![
                target_key,
                category,
                content,
                model,
                embedding_json,
                confidence
            ],
        )?;
        Ok(if previous.is_some() {
            UpsertOutcome::Updated
        } else {
            UpsertOutcome::Created
        })
    })
    .await
    .map_err(|e| e.to_string())
}

pub async fn list(db: &Db) -> Result<Vec<MemoryRecord>, String> {
    db.call(|c| {
        let mut statement = c.prepare(
            "SELECT id, memory_key, category, content, confidence, COALESCE(updated_at, '')
             FROM sector_memory ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(MemoryRecord {
                id: row.get(0)?,
                key: row.get(1)?,
                category: row.get(2)?,
                content: row.get(3)?,
                confidence: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    })
    .await
    .map_err(|e| e.to_string())
}

/// Returns whether a memory was deleted.
pub async fn delete_by_id(db: &Db, id: i64) -> Result<bool, String> {
    db.call(move |c| Ok(c.execute("DELETE FROM sector_memory WHERE id = ?1", params![id])? > 0))
        .await
        .map_err(|e| e.to_string())
}

pub async fn delete_by_key(db: &Db, key: &str) -> Result<bool, String> {
    let key = key.to_string();
    db.call(move |c| {
        Ok(c.execute(
            "DELETE FROM sector_memory WHERE memory_key = ?1",
            params![key],
        )? > 0)
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_and_ranking() {
        assert_eq!(cosine_similarity(&[1.0, 0.0], &[1.0, 0.0]), Some(1.0));
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 0.0]), None);
        let record = |id| MemoryRecord {
            id,
            key: format!("k{id}"),
            category: "general".into(),
            content: String::new(),
            confidence: 1.0,
            updated_at: String::new(),
        };
        let stored = vec![
            Embedded {
                record: record(1),
                embedding: vec![0.0, 1.0],
            },
            Embedded {
                record: record(2),
                embedding: vec![1.0, 0.1],
            },
            Embedded {
                record: record(3),
                embedding: vec![1.0, 0.0],
            },
        ];
        let ranked = rank(stored, &[1.0, 0.0], 0.5, 5);
        assert_eq!(
            ranked.iter().map(|m| m.record.id).collect::<Vec<_>>(),
            vec![3, 2]
        );
    }

    #[test]
    fn validates_keys_and_categories() {
        assert!(valid_key("preferred_editor"));
        assert!(!valid_key("Preferred Editor"));
        assert_eq!(normalize_category("projects"), "projects");
        assert_eq!(normalize_category("health"), "general");
    }
}
