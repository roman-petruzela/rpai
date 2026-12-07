//! Read access to the knowledge graph for visual clients.

pub mod browse;
pub mod consolidate;
pub mod curator;
pub mod recall;
pub mod redact;
pub mod store;

use rpai_proto::{EdgeInfo, NodeInfo, Snapshot};

use crate::{
    db::{Db, DbError},
    state::AppState,
};

/// Upper bound of nodes sent to clients; the rest stays in the database.
pub const MAX_VISIBLE_NODES: usize = 400;

/// Nodes (most used and most recently used first) and the edges between them.
pub async fn visible(db: &Db, limit: usize) -> Result<(Vec<NodeInfo>, Vec<EdgeInfo>), DbError> {
    db.call(move |connection| {
        let mut statement = connection.prepare(
            "SELECT id, category, name, use_count FROM entities
             ORDER BY use_count DESC, last_used_at DESC, id DESC LIMIT ?1",
        )?;
        let nodes: Vec<NodeInfo> = statement
            .query_map([limit as i64], |row| {
                Ok(NodeInfo {
                    id: row.get(0)?,
                    category: row.get(1)?,
                    label: row.get(2)?,
                    uses: row.get::<_, i64>(3)?.clamp(0, i64::from(u32::MAX)) as u32,
                })
            })?
            .collect::<Result<_, _>>()?;
        let ids = nodes
            .iter()
            .map(|n| n.id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let mut statement = connection.prepare(&format!(
            "SELECT from_id, to_id, kind FROM relations
             WHERE from_id IN ({ids}) AND to_id IN ({ids})"
        ))?;
        let edges: Vec<EdgeInfo> = statement
            .query_map([], |row| {
                Ok(EdgeInfo {
                    from: row.get(0)?,
                    to: row.get(1)?,
                    kind: row.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok((nodes, edges))
    })
    .await
}

/// Builds the full scene description sent on connect and after lag.
pub async fn snapshot(state: &AppState) -> Snapshot {
    let live = state.bus.live();
    let (nodes, edges) = match visible(&state.db, MAX_VISIBLE_NODES).await {
        Ok(pair) => pair,
        Err(error) => {
            tracing::warn!(%error, "graph snapshot failed");
            (Vec::new(), Vec::new())
        }
    };
    Snapshot {
        seq: live.seq,
        state: live.state,
        nodes,
        edges,
        tasks: Vec::new(),
        metrics: live.metrics,
        bot_name: state.config.bot_name.clone(),
        user_name: state.config.user_name.clone(),
        language: state.config.language.clone(),
        host: state.config.host_name.clone(),
        model: state.config.ollama.chat_model.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn visible_limits_nodes_and_filters_edges() {
        let db = Db::open(":memory:").expect("db");
        db.call(|c| {
            for i in 1..=5 {
                c.execute(
                    "INSERT INTO entities (category, name, use_count) VALUES ('memory', ?1, ?2)",
                    rusqlite::params![format!("n{i}"), i],
                )?;
            }
            c.execute(
                "INSERT INTO relations (from_id, to_id, kind) VALUES (5, 4, 'a'), (5, 1, 'b')",
                [],
            )?;
            Ok(())
        })
        .await
        .expect("seed");
        let (nodes, edges) = visible(&db, 2).await.expect("visible");
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].label, "n5");
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].to, 4);
    }
}
