//! Background consolidation ("sleep"): backfills embeddings, merges
//! duplicates, lets newer facts supersede older ones and weakens unused
//! knowledge. Every change goes through the normal store paths, so it is
//! visible in the network as events.

use rusqlite::params;

use super::store::{cosine, Knowledge};

/// Stricter than the ingest threshold: only near-certain duplicates merge.
const MERGE_SIMILARITY: f32 = 0.96;
/// Facts this similar (but not identical) are versions of the same statement.
const SUPERSEDE_SIMILARITY: f32 = 0.80;
const BACKFILL_BATCH: usize = 25;
const DECAY_AFTER_DAYS: f64 = 90.0;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct ConsolidationReport {
    pub embedded: usize,
    pub merged: usize,
    pub superseded: usize,
    pub weakened: usize,
}

fn parse(json: Option<String>) -> Option<Vec<f32>> {
    serde_json::from_str(&json?).ok()
}

impl Knowledge {
    pub async fn consolidate(&self) -> Result<ConsolidationReport, String> {
        let mut report = ConsolidationReport {
            embedded: self.backfill_embeddings().await?,
            ..Default::default()
        };
        report.merged = self.merge_duplicates().await?;
        report.superseded = self.supersede_facts().await?;
        report.weakened = self.weaken_unused().await?;
        if report != ConsolidationReport::default() {
            self.bus.log(
                "mem",
                format!(
                    "sleep: {} merged, {} superseded, {} weakened",
                    report.merged, report.superseded, report.weakened
                ),
            );
        }
        Ok(report)
    }

    async fn backfill_embeddings(&self) -> Result<usize, String> {
        let missing: Vec<(i64, String)> = self
            .db
            .call(|c| {
                let mut st = c.prepare(
                    "SELECT id, CASE WHEN description = '' THEN name ELSE name || ': ' || description END
                     FROM entities WHERE embedding_json IS NULL LIMIT ?1",
                )?;
                let rows = st
                    .query_map([BACKFILL_BATCH as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(|e| e.to_string())?;
        let mut done = 0;
        for (id, text) in missing {
            let Some(vector) = self.embed_document(&text).await else {
                break;
            };
            let json = serde_json::to_string(&vector).map_err(|e| e.to_string())?;
            let model = self.roles.embeddings.model.clone();
            self.db
                .call(move |c| {
                    c.execute(
                        "UPDATE entities SET embedding_json = ?2, embedding_model = ?3 WHERE id = ?1",
                        params![id, json, model],
                    )?;
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())?;
            done += 1;
        }
        Ok(done)
    }

    async fn merge_duplicates(&self) -> Result<usize, String> {
        let rows: Vec<(i64, String, i64, Option<String>)> = self
            .db
            .call(|c| {
                let mut st = c.prepare(
                    "SELECT id, category, use_count, embedding_json FROM entities
                     WHERE embedding_json IS NOT NULL ORDER BY id",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(|e| e.to_string())?;
        let items: Vec<(i64, String, i64, Vec<f32>)> = rows
            .into_iter()
            .filter_map(|(id, cat, uses, e)| parse(e).map(|e| (id, cat, uses, e)))
            .collect();
        let mut gone = std::collections::HashSet::new();
        let mut merged = 0;
        for i in 0..items.len() {
            if gone.contains(&items[i].0) {
                continue;
            }
            for j in (i + 1)..items.len() {
                if gone.contains(&items[j].0) || items[i].1 != items[j].1 {
                    continue;
                }
                if cosine(&items[i].3, &items[j].3) >= MERGE_SIMILARITY {
                    // Keep the one used more (ties: the older id).
                    let (keep, remove) = if items[j].2 > items[i].2 {
                        (items[j].0, items[i].0)
                    } else {
                        (items[i].0, items[j].0)
                    };
                    self.merge(keep, remove).await?;
                    gone.insert(remove);
                    merged += 1;
                    if remove == items[i].0 {
                        break;
                    }
                }
            }
        }
        Ok(merged)
    }

    /// Within one entity, a newer fact that restates an older one replaces it;
    /// the old one stays as history.
    async fn supersede_facts(&self) -> Result<usize, String> {
        let rows: Vec<(i64, i64, Option<String>)> = self
            .db
            .call(|c| {
                let mut st = c.prepare(
                    "SELECT id, entity_id, embedding_json FROM observations
                     WHERE superseded_by IS NULL AND embedding_json IS NOT NULL ORDER BY entity_id, id",
                )?;
                let rows = st
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
            .map_err(|e| e.to_string())?;
        let items: Vec<(i64, i64, Vec<f32>)> = rows
            .into_iter()
            .filter_map(|(id, entity, e)| parse(e).map(|e| (id, entity, e)))
            .collect();
        let mut updates = Vec::new();
        for i in 0..items.len() {
            for j in (i + 1)..items.len() {
                if items[i].1 != items[j].1 {
                    break;
                }
                if cosine(&items[i].2, &items[j].2) >= SUPERSEDE_SIMILARITY
                    && !updates.iter().any(|(old, _)| *old == items[i].0)
                {
                    // `j` has the higher id, so it is the newer fact.
                    updates.push((items[i].0, items[j].0));
                }
            }
        }
        let count = updates.len();
        if count > 0 {
            self.db
                .call(move |c| {
                    for (old, new) in updates {
                        c.execute(
                            "UPDATE observations SET superseded_by = ?2 WHERE id = ?1",
                            [old, new],
                        )?;
                    }
                    Ok(())
                })
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(count)
    }

    /// Unused, old, low-confidence entities lose confidence (never deleted here).
    async fn weaken_unused(&self) -> Result<usize, String> {
        self.db
            .call(|c| {
                let n = c.execute(
                    "UPDATE entities SET confidence = MAX(0.1, confidence - 0.1)
                     WHERE use_count = 0 AND confidence > 0.1
                       AND julianday('now') - julianday(COALESCE(last_used_at, created_at)) > ?1",
                    [DECAY_AFTER_DAYS],
                )?;
                Ok(n)
            })
            .await
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use crate::graph::store::{tests::knowledge, EntityInput, ObservationInput};

    #[tokio::test]
    async fn backfills_merges_and_supersedes() {
        let k = knowledge();
        let mk = |name: &str, desc: &str| EntityInput {
            category: "tools".into(),
            name: name.into(),
            aliases: vec![],
            description: desc.into(),
            confidence: 0.8,
        };
        // Two entities that only the stricter consolidation catches are not
        // created here; instead insert a duplicate behind the store's back.
        let a = k
            .upsert_entity(mk("Alpha", "same words here"))
            .await
            .expect("a");
        let b = k
            .upsert_entity(mk("Beta", "completely different text"))
            .await
            .expect("json");
        k.db.call(move |c| {
            c.execute(
                "INSERT INTO entities (category, name, description, embedding_json, embedding_model)
                 SELECT 'tools', 'Alpha twin', 'same words here', embedding_json, embedding_model
                 FROM entities WHERE id = ?1",
                [a.id],
            )?;
            c.execute("INSERT INTO entities (category, name, description) VALUES ('tools', 'Gamma', 'needs embedding')", [])?;
            Ok(())
        })
        .await
        .expect("seed");
        let obs = |t: &str| ObservationInput {
            content: t.into(),
            source: "chat".into(),
            url: None,
            confidence: 0.8,
        };
        k.add_observation(b.id, obs("uses version one of the tool"))
            .await
            .expect("o1");
        k.add_observation(b.id, obs("uses version two of the tool"))
            .await
            .expect("o2");

        let report = k.consolidate().await.expect("consolidate");
        assert_eq!(report.embedded, 1);
        assert_eq!(report.merged, 1);
        assert!(report.superseded >= 1);
        let remaining: i64 =
            k.db.call(|c| Ok(c.query_row("SELECT COUNT(*) FROM entities", [], |r| r.get(0))?))
                .await
                .expect("count");
        assert_eq!(remaining, 3);
        assert!(k.entity_detail(a.id).await.expect("d").is_some());
        // Idempotent.
        let again = k.consolidate().await.expect("again");
        assert_eq!((again.merged, again.embedded), (0, 0));
    }
}
