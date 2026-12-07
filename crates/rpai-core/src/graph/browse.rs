//! Reading and editing the graph for the memory UI.

use rpai_proto::{Event, NodeId};
use rusqlite::params;
use serde::Serialize;

use super::store::{load_aliases, Knowledge};
use crate::db::DbError;

#[derive(Serialize, Clone, Debug)]
pub struct EntityRow {
    pub id: NodeId,
    pub category: String,
    pub name: String,
    pub description: String,
    pub uses: i64,
    pub confidence: f64,
    pub updated_at: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct ObservationRow {
    pub id: i64,
    pub content: String,
    pub source: String,
    pub url: Option<String>,
    pub created_at: String,
    /// Replaced by a newer fact; kept as history.
    pub superseded: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct RelationRow {
    pub id: i64,
    pub outgoing: bool,
    pub other_id: NodeId,
    pub other_name: String,
    pub kind: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct EntityDetail {
    pub entity: EntityRow,
    pub aliases: Vec<String>,
    pub observations: Vec<ObservationRow>,
    pub relations: Vec<RelationRow>,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EntityRow> {
    Ok(EntityRow {
        id: r.get(0)?,
        category: r.get(1)?,
        name: r.get(2)?,
        description: r.get(3)?,
        uses: r.get(4)?,
        confidence: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

const COLUMNS: &str =
    "id, category, name, description, use_count, confidence, COALESCE(last_used_at, created_at, '')";

impl Knowledge {
    /// Entities, optionally filtered by a text match on name, alias or description.
    pub async fn list_entities(
        &self,
        query: Option<String>,
        limit: usize,
    ) -> Result<Vec<EntityRow>, DbError> {
        self.db
            .call(move |c| {
                let pattern = query
                    .map(|q| format!("%{}%", q.replace(['%', '_'], "")))
                    .unwrap_or_else(|| "%".into());
                let mut st = c.prepare(&format!(
                    "SELECT {COLUMNS} FROM entities
                     WHERE name LIKE ?1 OR description LIKE ?1 OR aliases LIKE ?1
                     ORDER BY use_count DESC, last_used_at DESC LIMIT ?2"
                ))?;
                let rows = st
                    .query_map(params![pattern, limit as i64], row)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn entity_detail(&self, id: NodeId) -> Result<Option<EntityDetail>, DbError> {
        self.db
            .call(move |c| {
                let entity = match c.query_row(
                    &format!("SELECT {COLUMNS} FROM entities WHERE id = ?1"),
                    [id],
                    row,
                ) {
                    Ok(e) => e,
                    Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
                    Err(e) => return Err(e.into()),
                };
                let aliases: String =
                    c.query_row("SELECT aliases FROM entities WHERE id = ?1", [id], |r| r.get(0))?;
                let mut st = c.prepare(
                    "SELECT id, content, source, source_url, COALESCE(created_at, ''), superseded_by IS NOT NULL
                     FROM observations WHERE entity_id = ?1 ORDER BY id DESC",
                )?;
                let observations = st
                    .query_map([id], |r| {
                        Ok(ObservationRow {
                            id: r.get(0)?,
                            content: r.get(1)?,
                            source: r.get(2)?,
                            url: r.get(3)?,
                            created_at: r.get(4)?,
                            superseded: r.get(5)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut st = c.prepare(
                    "SELECT r.id, r.from_id = ?1, e.id, e.name, r.kind
                     FROM relations r
                     JOIN entities e ON e.id = CASE WHEN r.from_id = ?1 THEN r.to_id ELSE r.from_id END
                     WHERE r.from_id = ?1 OR r.to_id = ?1 ORDER BY r.id",
                )?;
                let relations = st
                    .query_map([id], |r| {
                        Ok(RelationRow {
                            id: r.get(0)?,
                            outgoing: r.get(1)?,
                            other_id: r.get(2)?,
                            other_name: r.get(3)?,
                            kind: r.get(4)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Some(EntityDetail {
                    entity,
                    aliases: load_aliases(&aliases),
                    observations,
                    relations,
                }))
            })
            .await
    }

    /// Renames or re-describes an entity (user edit).
    pub async fn update_entity(
        &self,
        id: NodeId,
        name: Option<String>,
        description: Option<String>,
    ) -> Result<bool, DbError> {
        let clean = |s: String| super::redact::redact(s.trim()).0;
        let (name, description) = (name.map(clean), description.map(clean));
        let changed = self
            .db
            .call(move |c| {
                let mut n = 0;
                if let Some(name) = name.filter(|n| !n.is_empty()) {
                    n += c.execute("UPDATE entities SET name = ?2 WHERE id = ?1", params![id, name])?;
                }
                if let Some(description) = description {
                    n += c.execute(
                        "UPDATE entities SET description = ?2, embedding_json = NULL, embedding_model = NULL WHERE id = ?1",
                        params![id, description],
                    )?;
                }
                Ok(n > 0)
            })
            .await?;
        Ok(changed)
    }

    pub async fn delete_observation(&self, id: i64) -> Result<bool, DbError> {
        self.db
            .call(move |c| Ok(c.execute("DELETE FROM observations WHERE id = ?1", [id])? > 0))
            .await
    }

    pub async fn delete_relation(&self, id: i64) -> Result<bool, DbError> {
        self.db
            .call(move |c| Ok(c.execute("DELETE FROM relations WHERE id = ?1", [id])? > 0))
            .await
    }

    /// Announces a deletion made outside the usual paths.
    pub fn announce_removed(&self, id: NodeId) {
        self.bus.emit(Event::NodeRemoved { id });
    }
}

#[cfg(test)]
mod tests {
    use crate::graph::store::{tests::knowledge, EntityInput, ObservationInput};

    #[tokio::test]
    async fn list_detail_edit_delete() {
        let k = knowledge();
        let a = k
            .upsert_entity(EntityInput {
                category: "tools".into(),
                name: "Axum".into(),
                aliases: vec!["axum-rs".into()],
                description: "web framework".into(),
                confidence: 0.8,
            })
            .await
            .expect("a");
        let b = k
            .upsert_entity(EntityInput {
                category: "projects".into(),
                name: "rpai".into(),
                aliases: vec![],
                description: "assistant".into(),
                confidence: 0.8,
            })
            .await
            .expect("b");
        k.add_observation(
            a.id,
            ObservationInput {
                content: "version 0.8".into(),
                source: "web".into(),
                url: Some("https://x".into()),
                confidence: 0.9,
            },
        )
        .await
        .expect("o");
        k.relate(b.id, a.id, "uses", "chat").await.expect("r");

        assert_eq!(
            k.list_entities(Some("axum".into()), 10)
                .await
                .expect("list")
                .len(),
            1
        );
        let d = k.entity_detail(a.id).await.expect("detail").expect("some");
        assert_eq!(d.aliases, vec!["axum-rs"]);
        assert_eq!(d.observations.len(), 1);
        assert_eq!(d.relations.len(), 1);
        assert!(!d.relations[0].outgoing);
        assert!(k
            .update_entity(a.id, Some("Axum 0.8".into()), None)
            .await
            .expect("edit"));
        assert!(k
            .delete_observation(d.observations[0].id)
            .await
            .expect("del"));
        assert!(k.delete_relation(d.relations[0].id).await.expect("del"));
        assert!(k.entity_detail(9999).await.expect("none").is_none());
    }
}
