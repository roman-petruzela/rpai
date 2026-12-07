//! Hybrid recall: vector similarity over entities and observations, a
//! one-hop neighbour boost, recency and usage weighting.

use std::collections::HashMap;

use rpai_proto::{Event, NodeId};
use rusqlite::params;

use super::store::{cosine, Knowledge};

/// Minimum cosine similarity for a node to count as relevant by itself.
pub const MIN_SIMILARITY: f32 = 0.42;
const NEIGHBOUR_FACTOR: f32 = 0.35;
const MAX_CANDIDATES: usize = 3000;

#[derive(Clone, Debug)]
pub struct Recalled {
    pub id: NodeId,
    pub name: String,
    pub category: String,
    pub description: String,
    pub score: f32,
    /// The facts most relevant to the query.
    pub facts: Vec<String>,
}

struct Row {
    id: NodeId,
    category: String,
    name: String,
    description: String,
    embedding: Option<Vec<f32>>,
    uses: i64,
    age_days: f32,
}

fn parse(json: Option<String>) -> Option<Vec<f32>> {
    serde_json::from_str(&json?).ok()
}

impl Knowledge {
    /// Returns up to `limit` relevant nodes, best first. Emits `MemoryRecalled`.
    pub async fn recall(&self, query: &str, limit: usize) -> Result<Vec<Recalled>, String> {
        let result = self.recall_quiet(query, limit).await?;
        self.mark_recalled(&result).await;
        Ok(result)
    }

    /// Like [`Knowledge::recall`] but without usage bumps or events.
    pub(crate) async fn recall_quiet(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Recalled>, String> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let Some(q) = self.embed_query(query).await else {
            return Ok(Vec::new());
        };
        let lowered = query.to_lowercase();

        let (rows, observations, relations) = self
            .db
            .call(|c| {
                let mut st = c.prepare(
                    "SELECT id, category, name, description, embedding_json, use_count,
                            MAX(0.0, julianday('now') - julianday(last_used_at))
                     FROM entities ORDER BY use_count DESC, last_used_at DESC LIMIT ?1",
                )?;
                let rows = st
                    .query_map([MAX_CANDIDATES as i64], |r| {
                        Ok(Row {
                            id: r.get(0)?,
                            category: r.get(1)?,
                            name: r.get(2)?,
                            description: r.get(3)?,
                            embedding: parse(r.get(4)?),
                            uses: r.get(5)?,
                            age_days: r.get::<_, f64>(6)? as f32,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut st = c.prepare(
                    "SELECT entity_id, content, embedding_json FROM observations
                     WHERE superseded_by IS NULL",
                )?;
                let observations = st
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            parse(r.get(2)?),
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut st = c.prepare("SELECT from_id, to_id FROM relations")?;
                let relations = st
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((rows, observations, relations))
            })
            .await
            .map_err(|e| e.to_string())?;

        // Facts per entity, scored against the query.
        let mut facts: HashMap<NodeId, Vec<(f32, String)>> = HashMap::new();
        for (entity, content, embedding) in observations {
            let sim = embedding.map(|e| cosine(&q, &e)).unwrap_or(0.0);
            facts.entry(entity).or_default().push((sim, content));
        }

        // Base similarity: best of entity text and its facts, plus a name hit.
        let mut base: HashMap<NodeId, f32> = HashMap::new();
        for row in &rows {
            let own = row.embedding.as_ref().map(|e| cosine(&q, e)).unwrap_or(0.0);
            let best_fact = facts
                .get(&row.id)
                .and_then(|f| f.iter().map(|x| x.0).reduce(f32::max))
                .unwrap_or(0.0);
            let name_hit =
                row.name.chars().count() >= 3 && lowered.contains(&row.name.to_lowercase());
            let sim = own.max(best_fact) + if name_hit { 0.25 } else { 0.0 };
            base.insert(row.id, sim);
        }

        // Neighbours of strong matches get a share of their score.
        let mut boosted = base.clone();
        for (a, b) in &relations {
            for (from, to) in [(a, b), (b, a)] {
                if let (Some(seed), Some(target)) = (base.get(from), boosted.get_mut(to)) {
                    if *seed >= MIN_SIMILARITY {
                        *target = target.max(
                            seed * NEIGHBOUR_FACTOR + base.get(to).copied().unwrap_or(0.0) * 0.5,
                        );
                    }
                }
            }
        }

        let mut scored: Vec<(f32, &Row)> = rows
            .iter()
            .filter_map(|row| {
                let sim = *boosted.get(&row.id)?;
                let reached_by_neighbour =
                    base.get(&row.id).copied().unwrap_or(0.0) < MIN_SIMILARITY;
                if sim < MIN_SIMILARITY * if reached_by_neighbour { 0.45 } else { 1.0 } {
                    return None;
                }
                let usage = 0.05 * (1.0 + row.uses as f32).ln();
                let fresh = 0.08 * (-row.age_days / 30.0).exp();
                Some((sim + usage + fresh, row))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored.truncate(limit);

        let result: Vec<Recalled> = scored
            .into_iter()
            .map(|(score, row)| {
                let mut f = facts.remove(&row.id).unwrap_or_default();
                f.sort_by(|a, b| b.0.total_cmp(&a.0));
                Recalled {
                    id: row.id,
                    name: row.name.clone(),
                    category: row.category.clone(),
                    description: row.description.clone(),
                    score,
                    facts: f.into_iter().take(3).map(|x| x.1).collect(),
                }
            })
            .collect();

        Ok(result)
    }

    async fn mark_recalled(&self, result: &[Recalled]) {
        if !result.is_empty() {
            let ids: Vec<NodeId> = result.iter().map(|r| r.id).collect();
            let touched = ids.clone();
            let _ = self
                .db
                .call(move |c| {
                    for id in touched {
                        c.execute(
                            "UPDATE entities SET use_count = use_count + 1,
                                 last_used_at = CURRENT_TIMESTAMP WHERE id = ?1",
                            params![id],
                        )?;
                    }
                    Ok(())
                })
                .await;
            self.bus.emit(Event::MemoryRecalled {
                node_ids: ids,
                scores: result.iter().map(|r| r.score).collect(),
            });
        }
    }
}

/// Compact text for the prompt: one line per node with its best facts.
pub fn summarize(items: &[Recalled]) -> String {
    let mut out = String::new();
    for item in items {
        out.push_str(&format!("- {} ({})", item.name, item.category));
        if !item.description.is_empty() {
            out.push_str(&format!(": {}", item.description));
        }
        for fact in &item.facts {
            out.push_str(&format!("; {fact}"));
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::store::{tests::knowledge, EntityInput, ObservationInput};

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
    async fn recalls_by_meaning_and_boosts_neighbours() {
        let k = knowledge();
        let rust = k
            .upsert_entity(entity("rpai", "projects", "rust assistant over ollama"))
            .await
            .expect("e");
        let acer = k
            .upsert_entity(entity("acer", "shell", "old laptop server cpu only"))
            .await
            .expect("e");
        k.upsert_entity(entity("tomatoes", "memory", "garden compost soil"))
            .await
            .expect("e");
        k.add_observation(
            rust.id,
            ObservationInput {
                content: "uses ratatui for the terminal client".into(),
                source: "chat".into(),
                url: None,
                confidence: 0.8,
            },
        )
        .await
        .expect("o");
        k.relate(rust.id, acer.id, "runs_on", "chat")
            .await
            .expect("r");
        let (_, mut rx) = k.bus.subscribe();

        let found = k.recall("rust assistant ollama", 5).await.expect("recall");
        assert_eq!(found.first().map(|r| r.id), Some(rust.id));
        assert!(found.iter().all(|r| r.name != "tomatoes"));
        assert!(
            found.iter().any(|r| r.id == acer.id),
            "neighbour is pulled in"
        );
        assert!(found[0].facts.iter().any(|f| f.contains("ratatui")));
        assert!(matches!(
            rx.try_recv().map(|e| e.event),
            Ok(Event::MemoryRecalled { .. })
        ));

        let uses: i64 =
            k.db.call(move |c| {
                Ok(c.query_row(
                    "SELECT use_count FROM entities WHERE id = ?1",
                    [rust.id],
                    |r| r.get(0),
                )?)
            })
            .await
            .expect("uses");
        assert_eq!(uses, 1);
    }

    #[tokio::test]
    async fn empty_graph_and_unrelated_query_return_nothing() {
        let k = knowledge();
        assert!(k.recall("anything at all", 5).await.expect("r").is_empty());
        k.upsert_entity(entity("tomatoes", "memory", "garden compost soil"))
            .await
            .expect("e");
        assert!(k
            .recall("quantum chromodynamics lecture", 5)
            .await
            .expect("r")
            .is_empty());
    }

    #[test]
    fn summary_is_compact() {
        let items = vec![Recalled {
            id: 1,
            name: "rpai".into(),
            category: "projects".into(),
            description: "assistant".into(),
            score: 1.0,
            facts: vec!["uses rust".into()],
        }];
        assert_eq!(
            summarize(&items),
            "- rpai (projects): assistant; uses rust\n"
        );
    }
}
