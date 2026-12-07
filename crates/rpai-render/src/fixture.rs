//! Deterministic demo data for tests and the frame-dump example. Never used
//! by real clients: live mode shows only what the server reports.

use rpai_proto::{AssistantState, EdgeInfo, Metrics, NodeInfo, Snapshot};

use crate::{category, rng::Rng};

/// A snapshot with `n` nodes spread over the categories.
pub fn snapshot(n: usize, seed: u64) -> Snapshot {
    let mut rng = Rng::new(seed);
    let nodes: Vec<NodeInfo> = (1..=n as i64)
        .map(|id| NodeInfo {
            id,
            category: category::NAMES[rng.below(category::COUNT)].to_string(),
            label: format!("node-{id}"),
            uses: rng.below(10) as u32,
        })
        .collect();
    let edges = (0..n / 2)
        .filter_map(|_| {
            let a = 1 + rng.below(n.max(1)) as i64;
            let b = 1 + rng.below(n.max(1)) as i64;
            (a != b && n > 1).then(|| EdgeInfo {
                from: a,
                to: b,
                kind: "related".into(),
            })
        })
        .collect();
    Snapshot {
        seq: 0,
        state: AssistantState::Idle,
        nodes,
        edges,
        tasks: Vec::new(),
        metrics: Metrics::default(),
        bot_name: "RPAI".into(),
        user_name: "nek".into(),
        language: "en".into(),
        host: "acer-01".into(),
        model: "llama3.1:8b".into(),
    }
}
