//! Knowledge graph storage: entities, relations and observations with
//! deduplication, secret redaction and event emission.

use rpai_proto::{Event, NodeId};
use rusqlite::{params, Connection, OptionalExtension};

use super::redact::redact;
use crate::{bus::EventBus, db::Db, llm::Roles};

/// Entities at least this similar (same category) are the same thing.
pub const ENTITY_DUPLICATE_SIMILARITY: f32 = 0.92;
/// Observations at least this similar are not stored twice.
pub const OBSERVATION_DUPLICATE_SIMILARITY: f32 = 0.93;
const MAX_NAME_CHARS: usize = 80;
const MAX_TEXT_CHARS: usize = 500;

pub const CATEGORIES: [&str; 6] = ["memory", "web", "projects", "people", "tools", "shell"];

/// Maps any category text onto one of the six display categories.
pub fn normalize_category(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "web" | "site" | "url" | "article" => "web",
        "projects" | "project" | "goals" | "goal" => "projects",
        "people" | "person" | "profile" | "contact" => "people",
        "tools" | "tool" | "workflow" | "software" => "tools",
        "shell" | "environment" | "device" | "system" => "shell",
        _ => "memory",
    }
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    let denom = (na.sqrt() * nb.sqrt()).max(1e-9);
    dot / denom
}

#[derive(Clone, Debug)]
pub struct EntityInput {
    pub category: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: String,
    pub confidence: f32,
}

#[derive(Clone, Debug)]
pub struct ObservationInput {
    pub content: String,
    /// `chat`, `task`, `web`, ...
    pub source: String,
    pub url: Option<String>,
    pub confidence: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upsert {
    pub id: NodeId,
    pub created: bool,
}

#[derive(Clone)]
pub struct Knowledge {
    pub db: Db,
    pub roles: Roles,
    pub bus: EventBus,
}

fn clean(text: &str, max: usize) -> String {
    let (text, _) = redact(text.trim());
    crate::text::truncate_chars(&text, max)
}

fn parse_embedding(json: Option<String>) -> Option<Vec<f32>> {
    serde_json::from_str(&json?).ok()
}

pub(crate) fn load_aliases(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

fn find_exact(conn: &Connection, name: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT id FROM entities
         WHERE lower(name) = lower(?1)
            OR EXISTS (SELECT 1 FROM json_each(entities.aliases) WHERE lower(value) = lower(?1))
         ORDER BY use_count DESC LIMIT 1",
        [name],
        |row| row.get(0),
    )
    .optional()
}

impl Knowledge {
    pub fn new(db: Db, roles: Roles, bus: EventBus) -> Self {
        Self { db, roles, bus }
    }

    pub(crate) async fn embed_document(&self, text: &str) -> Option<Vec<f32>> {
        self.roles
            .embeddings
            .embed(&format!("search_document: {text}"))
            .await
            .map_err(|error| tracing::warn!(%error, "embedding failed"))
            .ok()
    }

    pub(crate) async fn embed_query(&self, text: &str) -> Option<Vec<f32>> {
        self.roles
            .embeddings
            .embed(&format!("search_query: {text}"))
            .await
            .map_err(|error| tracing::warn!(%error, "query embedding failed"))
            .ok()
    }

    /// Creates the entity or returns the existing one with the same name,
    /// alias or (in the same category) near-identical meaning.
    pub async fn upsert_entity(&self, input: EntityInput) -> Result<Upsert, String> {
        let name = clean(&input.name, MAX_NAME_CHARS);
        let description = clean(&input.description, MAX_TEXT_CHARS);
        if name.is_empty() || name.contains("[redacted]") {
            return Err("entity name is empty or secret".into());
        }
        let category = normalize_category(&input.category).to_string();
        let confidence = input.confidence.clamp(0.0, 1.0);

        // 1. Exact name or alias.
        let lookup = name.clone();
        let existing = self
            .db
            .call(move |c| Ok(find_exact(c, &lookup)?))
            .await
            .map_err(|e| e.to_string())?;
        if let Some(id) = existing {
            self.touch_with_description(id, &description).await?;
            return Ok(Upsert { id, created: false });
        }

        // 2. Near-duplicate by meaning, same category.
        let text = if description.is_empty() {
            name.clone()
        } else {
            format!("{name}: {description}")
        };
        let embedding = self.embed_document(&text).await;
        if let Some(vector) = &embedding {
            let cat = category.clone();
            let rows: Vec<(i64, Option<String>)> = self
                .db
                .call(move |c| {
                    let mut st = c.prepare(
                        "SELECT id, embedding_json FROM entities WHERE category = ?1 AND embedding_json IS NOT NULL",
                    )?;
                    let rows = st
                        .query_map([cat], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(rows)
                })
                .await
                .map_err(|e| e.to_string())?;
            let best = rows
                .into_iter()
                .filter_map(|(id, json)| parse_embedding(json).map(|e| (id, cosine(vector, &e))))
                .filter(|(_, s)| *s >= ENTITY_DUPLICATE_SIMILARITY)
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((id, _)) = best {
                self.add_alias(id, &name).await?;
                self.touch_with_description(id, &description).await?;
                return Ok(Upsert { id, created: false });
            }
        }

        // 3. New entity.
        let aliases: Vec<String> = input
            .aliases
            .iter()
            .map(|a| clean(a, MAX_NAME_CHARS))
            .filter(|a| {
                !a.is_empty() && !a.contains("[redacted]") && !a.eq_ignore_ascii_case(&name)
            })
            .collect();
        let aliases_json = serde_json::to_string(&aliases).map_err(|e| e.to_string())?;
        let embedding_json = embedding
            .as_ref()
            .and_then(|e| serde_json::to_string(e).ok());
        let model = self.roles.embeddings.model.clone();
        let (cat, n, d) = (category.clone(), name.clone(), description.clone());
        let id = self
            .db
            .call(move |c| {
                c.execute(
                    "INSERT INTO entities (category, name, aliases, description, embedding_model,
                                           embedding_json, confidence, use_count)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
                    params![
                        cat,
                        n,
                        aliases_json,
                        d,
                        embedding_json.as_ref().map(|_| model),
                        embedding_json,
                        confidence
                    ],
                )?;
                Ok(c.last_insert_rowid())
            })
            .await
            .map_err(|e| e.to_string())?;
        self.bus.emit(Event::NodeCreated {
            id,
            category,
            label: name,
        });
        Ok(Upsert { id, created: true })
    }

    async fn touch_with_description(&self, id: i64, description: &str) -> Result<(), String> {
        let description = description.to_string();
        self.db
            .call(move |c| {
                c.execute(
                    "UPDATE entities SET last_used_at = CURRENT_TIMESTAMP,
                         description = CASE WHEN description = '' THEN ?2 ELSE description END
                     WHERE id = ?1",
                    params![id, description],
                )?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }

    async fn add_alias(&self, id: i64, alias: &str) -> Result<(), String> {
        let alias = alias.to_string();
        self.db
            .call(move |c| {
                let json: String =
                    c.query_row("SELECT aliases FROM entities WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?;
                let mut aliases = load_aliases(&json);
                if !aliases.iter().any(|a| a.eq_ignore_ascii_case(&alias)) && aliases.len() < 12 {
                    aliases.push(alias);
                    c.execute(
                        "UPDATE entities SET aliases = ?2 WHERE id = ?1",
                        params![
                            id,
                            serde_json::to_string(&aliases).unwrap_or_else(|_| "[]".into())
                        ],
                    )?;
                }
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())
    }

    /// Stores a fact about an entity unless a near-identical one exists.
    /// Returns whether a new observation was written.
    pub async fn add_observation(
        &self,
        entity_id: NodeId,
        input: ObservationInput,
    ) -> Result<bool, String> {
        let content = clean(&input.content, MAX_TEXT_CHARS);
        if content.is_empty() {
            return Ok(false);
        }
        let embedding = self.embed_document(&content).await;
        let existing: Vec<Option<String>> = self
            .db
            .call(move |c| {
                let mut st = c.prepare(
                    "SELECT embedding_json FROM observations
                     WHERE entity_id = ?1 AND superseded_by IS NULL",
                )?;
                let rows = st
                    .query_map([entity_id], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(|e| e.to_string())?;
        if let Some(vector) = &embedding {
            let duplicate = existing
                .into_iter()
                .filter_map(parse_embedding)
                .any(|e| cosine(vector, &e) >= OBSERVATION_DUPLICATE_SIMILARITY);
            if duplicate {
                return Ok(false);
            }
        }
        let embedding_json = embedding.and_then(|e| serde_json::to_string(&e).ok());
        let model = self.roles.embeddings.model.clone();
        let url = input.url.map(|u| crate::text::truncate_chars(&u, 300));
        let confidence = input.confidence.clamp(0.0, 1.0);
        let source = crate::text::truncate_chars(&input.source, 20);
        self.db
            .call(move |c| {
                c.execute(
                    "INSERT INTO observations (entity_id, content, embedding_model, embedding_json,
                                               source, source_url, confidence)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        entity_id,
                        content,
                        embedding_json.as_ref().map(|_| model),
                        embedding_json,
                        source,
                        url,
                        confidence
                    ],
                )?;
                c.execute(
                    "UPDATE entities SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?1",
                    [entity_id],
                )?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Links two entities. Returns whether the relation is new.
    pub async fn relate(
        &self,
        from: NodeId,
        to: NodeId,
        kind: &str,
        source: &str,
    ) -> Result<bool, String> {
        if from == to {
            return Ok(false);
        }
        let kind = clean(kind, 40);
        let kind = if kind.is_empty() {
            "related".to_string()
        } else {
            kind
        };
        let (k, s) = (kind.clone(), source.to_string());
        let created = self
            .db
            .call(move |c| {
                let both: i64 = c.query_row(
                    "SELECT COUNT(*) FROM entities WHERE id IN (?1, ?2)",
                    [from, to],
                    |r| r.get(0),
                )?;
                if both != 2 {
                    return Ok(false);
                }
                let n = c.execute(
                    "INSERT OR IGNORE INTO relations (from_id, to_id, kind, source) VALUES (?1, ?2, ?3, ?4)",
                    params![from, to, k, s],
                )?;
                if n == 0 {
                    c.execute(
                        "UPDATE relations SET weight = MIN(weight + 0.2, 3.0)
                         WHERE from_id = ?1 AND to_id = ?2 AND kind = ?3",
                        params![from, to, k],
                    )?;
                }
                Ok(n == 1)
            })
            .await
            .map_err(|e| e.to_string())?;
        if created {
            self.bus.emit(Event::EdgeCreated { from, to, kind });
        }
        Ok(created)
    }

    pub async fn find_by_name(&self, name: &str) -> Result<Option<NodeId>, String> {
        let name = name.trim().to_string();
        self.db
            .call(move |c| Ok(find_exact(c, &name)?))
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn forget_entity(&self, id: NodeId) -> Result<bool, String> {
        let removed = self
            .db
            .call(move |c| Ok(c.execute("DELETE FROM entities WHERE id = ?1", [id])? > 0))
            .await
            .map_err(|e| e.to_string())?;
        if removed {
            self.bus.emit(Event::NodeRemoved { id });
        }
        Ok(removed)
    }

    /// Folds `remove` into `keep`: facts, relations and names move over.
    pub async fn merge(&self, keep: NodeId, remove: NodeId) -> Result<(), String> {
        if keep == remove {
            return Ok(());
        }
        self.db
            .call(move |c| {
                let tx = c.transaction()?;
                let (name, aliases, uses): (String, String, i64) = tx.query_row(
                    "SELECT name, aliases, use_count FROM entities WHERE id = ?1",
                    [remove],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                let keep_aliases: String =
                    tx.query_row("SELECT aliases FROM entities WHERE id = ?1", [keep], |r| {
                        r.get(0)
                    })?;
                let mut merged = load_aliases(&keep_aliases);
                for a in load_aliases(&aliases)
                    .into_iter()
                    .chain(std::iter::once(name))
                {
                    if !merged.iter().any(|m| m.eq_ignore_ascii_case(&a)) && merged.len() < 12 {
                        merged.push(a);
                    }
                }
                tx.execute(
                    "UPDATE entities SET aliases = ?2, use_count = use_count + ?3 WHERE id = ?1",
                    params![
                        keep,
                        serde_json::to_string(&merged).unwrap_or_else(|_| "[]".into()),
                        uses
                    ],
                )?;
                tx.execute(
                    "UPDATE observations SET entity_id = ?1 WHERE entity_id = ?2",
                    [keep, remove],
                )?;
                tx.execute(
                    "UPDATE OR IGNORE relations SET from_id = ?1 WHERE from_id = ?2",
                    [keep, remove],
                )?;
                tx.execute(
                    "UPDATE OR IGNORE relations SET to_id = ?1 WHERE to_id = ?2",
                    [keep, remove],
                )?;
                tx.execute("DELETE FROM relations WHERE from_id = to_id", [])?;
                tx.execute("DELETE FROM entities WHERE id = ?1", [remove])?;
                tx.commit()?;
                Ok(())
            })
            .await
            .map_err(|e| e.to_string())?;
        self.bus.emit(Event::NodesMerged {
            kept: keep,
            removed: vec![remove],
        });
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        config::{Config, Source},
        llm::{MockProvider, Roles},
    };

    pub fn knowledge() -> Knowledge {
        let config = Config::from_source(&Source::default()).expect("config");
        let provider = Arc::new(MockProvider::default());
        let roles = Roles::from_config(provider, &config.ollama);
        Knowledge::new(Db::open(":memory:").expect("db"), roles, EventBus::new())
    }

    fn entity(name: &str, category: &str, description: &str) -> EntityInput {
        EntityInput {
            category: category.into(),
            name: name.into(),
            aliases: vec![],
            description: description.into(),
            confidence: 0.8,
        }
    }

    #[tokio::test]
    async fn creates_then_finds_by_name_and_alias() {
        let k = knowledge();
        let (_, mut rx) = k.bus.subscribe();
        let a = k
            .upsert_entity(entity("Ratatui", "tools", "terminal ui library"))
            .await
            .expect("a");
        assert!(a.created);
        let again = k
            .upsert_entity(entity("ratatui", "web", "different words entirely"))
            .await
            .expect("b");
        assert_eq!(
            again,
            Upsert {
                id: a.id,
                created: false
            }
        );
        let mut with_alias = entity("Axum", "tools", "web framework");
        with_alias.aliases = vec!["axum-rs".into()];
        let ax = k.upsert_entity(with_alias).await.expect("axum");
        let by_alias = k
            .upsert_entity(entity("AXUM-RS", "tools", ""))
            .await
            .expect("alias");
        assert_eq!(by_alias.id, ax.id);
        assert!(matches!(
            rx.try_recv().map(|e| e.event),
            Ok(Event::NodeCreated { .. })
        ));
    }

    #[tokio::test]
    async fn near_duplicate_in_same_category_is_merged_into_alias() {
        let k = knowledge();
        let a = k
            .upsert_entity(entity(
                "Acer notebook",
                "shell",
                "acer aspire server laptop",
            ))
            .await
            .expect("a");
        // Same words, different order: identical bag-of-words vector.
        let b = k
            .upsert_entity(entity(
                "Notebook Acer",
                "shell",
                "laptop server aspire acer",
            ))
            .await
            .expect("b");
        assert_eq!(a.id, b.id);
        let aliases: String =
            k.db.call(move |c| {
                Ok(
                    c.query_row("SELECT aliases FROM entities WHERE id = ?1", [a.id], |r| {
                        r.get(0)
                    })?,
                )
            })
            .await
            .expect("aliases");
        assert!(aliases.contains("Notebook Acer"));
        let c = k
            .upsert_entity(entity("Gardening", "shell", "tomatoes soil compost"))
            .await
            .expect("c");
        assert_ne!(c.id, a.id);
    }

    #[tokio::test]
    async fn secrets_never_reach_the_database() {
        let k = knowledge();
        assert!(k
            .upsert_entity(entity("sk-abcdefghijklmnopqrstuvwx", "memory", ""))
            .await
            .is_err());
        let e = k
            .upsert_entity(entity(
                "Server",
                "shell",
                "root password = hunter2222 on box",
            ))
            .await
            .expect("e");
        let desc: String =
            k.db.call(move |c| {
                Ok(c.query_row(
                    "SELECT description FROM entities WHERE id = ?1",
                    [e.id],
                    |r| r.get(0),
                )?)
            })
            .await
            .expect("desc");
        assert!(!desc.contains("hunter2222"));
    }

    #[tokio::test]
    async fn observations_dedupe_and_relations_emit_once() {
        let k = knowledge();
        let a = k.upsert_entity(entity("A", "memory", "")).await.expect("a");
        let b = k.upsert_entity(entity("B", "web", "")).await.expect("b");
        let obs = |text: &str| ObservationInput {
            content: text.into(),
            source: "chat".into(),
            url: None,
            confidence: 0.7,
        };
        assert!(k
            .add_observation(a.id, obs("uses arch linux"))
            .await
            .expect("o1"));
        assert!(!k
            .add_observation(a.id, obs("linux arch uses"))
            .await
            .expect("o2"));
        assert!(k
            .add_observation(a.id, obs("lives in prague"))
            .await
            .expect("o3"));
        assert!(k.relate(a.id, b.id, "mentions", "chat").await.expect("r1"));
        assert!(!k.relate(a.id, b.id, "mentions", "chat").await.expect("r2"));
        assert!(!k.relate(a.id, 999, "mentions", "chat").await.expect("r3"));
    }

    #[tokio::test]
    async fn merge_moves_facts_and_forget_removes() {
        let k = knowledge();
        let a = k.upsert_entity(entity("A", "memory", "")).await.expect("a");
        let b = k.upsert_entity(entity("B", "memory", "")).await.expect("b");
        let c = k.upsert_entity(entity("C", "memory", "")).await.expect("c");
        k.add_observation(
            b.id,
            ObservationInput {
                content: "fact".into(),
                source: "chat".into(),
                url: None,
                confidence: 0.5,
            },
        )
        .await
        .expect("obs");
        k.relate(b.id, c.id, "x", "chat").await.expect("rel");
        k.merge(a.id, b.id).await.expect("merge");
        let (obs, rels, left): (i64, i64, i64) =
            k.db.call(move |c| {
                Ok((
                    c.query_row(
                        "SELECT COUNT(*) FROM observations WHERE entity_id = ?1",
                        [a.id],
                        |r| r.get(0),
                    )?,
                    c.query_row(
                        "SELECT COUNT(*) FROM relations WHERE from_id = ?1",
                        [a.id],
                        |r| r.get(0),
                    )?,
                    c.query_row("SELECT COUNT(*) FROM entities WHERE id = ?1", [b.id], |r| {
                        r.get(0)
                    })?,
                ))
            })
            .await
            .expect("counts");
        assert_eq!((obs, rels, left), (1, 1, 0));
        assert!(k.forget_entity(a.id).await.expect("forget"));
        assert!(!k.forget_entity(a.id).await.expect("forget again"));
    }

    #[test]
    fn cosine_basics() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-6);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
    }
}
