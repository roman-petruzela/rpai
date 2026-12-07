//! Client-side graph: node layout with force-directed physics.
//!
//! The server sends topology only. Start positions derive from a hash of the
//! node id and its hub, so a snapshot and an incrementally built graph settle
//! into the same picture.

use std::collections::HashMap;

use rpai_proto::{EdgeInfo, NodeId, NodeInfo};

use crate::{
    category::{self, COUNT},
    rng::hash_f32,
};

pub const PHYSICS_DT: f32 = 1.0 / 20.0;

#[derive(Clone, Debug)]
pub struct Node {
    pub id: Option<NodeId>,
    pub cat: usize,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    /// Visual radius factor.
    pub r: f32,
    pub flash: f32,
    pub phase: f32,
    pub hub: bool,
    pub label: String,
    pub uses: u32,
    /// Hubs are pulled to this anchor.
    anchor: [f32; 3],
    mass: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    /// Membership of a node in its category hub.
    Hub,
    /// A relation between two entities.
    Relation,
    /// Between two hubs.
    Link,
}

#[derive(Clone, Debug)]
pub struct Edge {
    pub a: usize,
    pub b: usize,
    pub bend: f32,
    /// Growth 0..1 (new edges grow in).
    pub grow: f32,
    pub kind: EdgeKind,
}

#[derive(Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub hubs: [usize; COUNT],
    pub hub_edges: [Vec<usize>; COUNT],
    index: HashMap<NodeId, usize>,
    accumulator: f32,
}

fn fib_anchor(i: usize) -> [f32; 3] {
    let phi = (1.0 - 2.0 * (i as f32 + 0.5) / COUNT as f32).acos();
    let th = std::f32::consts::PI * (1.0 + 5f32.sqrt()) * i as f32;
    [
        phi.sin() * th.cos() * 1.12,
        phi.cos() * 0.88,
        phi.sin() * th.sin() * 1.12,
    ]
}

impl Graph {
    /// An empty graph with the core and the six hubs, which always exist.
    pub fn new() -> Self {
        let mut g = Self::default();
        g.nodes.push(Node {
            id: None,
            cat: 0,
            pos: [0.0; 3],
            vel: [0.0; 3],
            r: 0.0,
            flash: 0.0,
            phase: 0.0,
            hub: false,
            label: String::new(),
            uses: 0,
            anchor: [0.0; 3],
            mass: 1e6,
        });
        for c in 0..COUNT {
            let anchor = fib_anchor(c);
            g.hubs[c] = g.nodes.len();
            g.nodes.push(Node {
                id: None,
                cat: c,
                pos: anchor,
                vel: [0.0; 3],
                r: 1.0,
                flash: 0.0,
                phase: c as f32 * 1.7,
                hub: true,
                label: category::NAMES[c].to_string(),
                uses: 0,
                anchor,
                mass: 6.0,
            });
        }
        for c in 0..COUNT {
            let next = g.hubs[(c + 1) % COUNT];
            g.edges.push(Edge {
                a: g.hubs[c],
                b: next,
                bend: (hash_f32(c as u64, 1) - 0.5) * 0.5,
                grow: 1.0,
                kind: EdgeKind::Link,
            });
        }
        g
    }

    pub fn from_snapshot(nodes: &[NodeInfo], edges: &[EdgeInfo]) -> Self {
        let mut g = Self::new();
        for n in nodes {
            g.add_node(n);
        }
        for e in edges {
            g.add_edge(e.from, e.to);
        }
        for e in &mut g.edges {
            e.grow = 1.0;
        }
        // Let the layout settle so the first frame is not a pile of nodes.
        for _ in 0..120 {
            g.step();
        }
        for n in &mut g.nodes {
            n.flash = 0.0;
        }
        g
    }

    /// Number of real entities (excludes the core and hubs).
    pub fn entity_count(&self) -> usize {
        self.nodes.len() - 1 - COUNT
    }

    pub fn relation_count(&self) -> usize {
        self.edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Relation)
            .count()
    }

    pub fn index_of(&self, id: NodeId) -> Option<usize> {
        self.index.get(&id).copied()
    }

    /// Adds or updates a node (upsert by id). Returns its index.
    pub fn add_node(&mut self, info: &NodeInfo) -> usize {
        if let Some(&i) = self.index.get(&info.id) {
            self.nodes[i].label = info.label.clone();
            self.nodes[i].uses = info.uses;
            return i;
        }
        let cat = category::index(&info.category);
        let hub = self.hubs[cat];
        let h = self.nodes[hub].anchor;
        let key = info.id as u64;
        let jitter = |salt| (hash_f32(key, salt) - 0.5) * 0.9;
        let i = self.nodes.len();
        self.nodes.push(Node {
            id: Some(info.id),
            cat,
            pos: [h[0] + jitter(1), h[1] + jitter(2) * 0.8, h[2] + jitter(3)],
            vel: [0.0; 3],
            r: 0.5 + 0.9 * hash_f32(key, 4) + (info.uses.min(20) as f32) * 0.03,
            flash: 0.0,
            phase: hash_f32(key, 5) * std::f32::consts::TAU,
            hub: false,
            label: info.label.clone(),
            uses: info.uses,
            anchor: h,
            mass: 1.0,
        });
        self.index.insert(info.id, i);
        self.hub_edges[cat].push(self.edges.len());
        self.edges.push(Edge {
            a: hub,
            b: i,
            bend: (hash_f32(key, 6) - 0.5) * 0.5,
            grow: 0.0,
            kind: EdgeKind::Hub,
        });
        i
    }

    /// Adds a relation edge (upsert). Returns its index when new.
    pub fn add_edge(&mut self, from: NodeId, to: NodeId) -> Option<usize> {
        let (a, b) = (self.index_of(from)?, self.index_of(to)?);
        if a == b
            || self.edges.iter().any(|e| {
                e.kind == EdgeKind::Relation && ((e.a == a && e.b == b) || (e.a == b && e.b == a))
            })
        {
            return None;
        }
        self.edges.push(Edge {
            a,
            b,
            bend: (hash_f32((from ^ to.rotate_left(17)) as u64, 7) - 0.5) * 0.6,
            grow: 0.0,
            kind: EdgeKind::Relation,
        });
        Some(self.edges.len() - 1)
    }

    pub fn remove_node(&mut self, id: NodeId) {
        let Some(i) = self.index.remove(&id) else {
            return;
        };
        self.nodes.remove(i);
        let fix = |x: usize| if x > i { x - 1 } else { x };
        self.edges.retain(|e| e.a != i && e.b != i);
        for e in &mut self.edges {
            e.a = fix(e.a);
            e.b = fix(e.b);
        }
        for v in self.index.values_mut() {
            *v = fix(*v);
        }
        for h in &mut self.hubs {
            *h = fix(*h);
        }
        for list in &mut self.hub_edges {
            list.clear();
        }
        for (k, e) in self.edges.iter().enumerate() {
            if e.kind == EdgeKind::Hub {
                self.hub_edges[self.nodes[e.a].cat].push(k);
            }
        }
    }

    /// Advances the physics in fixed steps regardless of frame rate.
    pub fn advance(&mut self, dt: f32) {
        self.accumulator = (self.accumulator + dt).min(0.25);
        while self.accumulator >= PHYSICS_DT {
            self.accumulator -= PHYSICS_DT;
            self.step();
        }
    }

    fn step(&mut self) {
        let n = self.nodes.len();
        let mut force = vec![[0.0f32; 3]; n];
        // Repulsion (O(n^2); the snapshot caps n at a few hundred).
        for i in 1..n {
            for j in (i + 1)..n {
                let d = [
                    self.nodes[i].pos[0] - self.nodes[j].pos[0],
                    self.nodes[i].pos[1] - self.nodes[j].pos[1],
                    self.nodes[i].pos[2] - self.nodes[j].pos[2],
                ];
                let r2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2] + 0.03;
                if r2 > 2.5 {
                    continue;
                }
                let k = 0.0016 / r2;
                for a in 0..3 {
                    force[i][a] += d[a] * k;
                    force[j][a] -= d[a] * k;
                }
            }
        }
        for e in &self.edges {
            let (rest, k) = match e.kind {
                EdgeKind::Hub => (0.5, 1.6),
                EdgeKind::Relation => (0.9, 0.35),
                EdgeKind::Link => (1.5, 0.1),
            };
            let d = [
                self.nodes[e.b].pos[0] - self.nodes[e.a].pos[0],
                self.nodes[e.b].pos[1] - self.nodes[e.a].pos[1],
                self.nodes[e.b].pos[2] - self.nodes[e.a].pos[2],
            ];
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1e-3);
            let f = (len - rest) * k * 0.02 / len;
            for a in 0..3 {
                force[e.a][a] += d[a] * f;
                force[e.b][a] -= d[a] * f;
            }
        }
        for i in 1..n {
            let node = &self.nodes[i];
            if node.hub {
                for a in 0..3 {
                    force[i][a] += (node.anchor[a] - node.pos[a]) * 0.05;
                }
            } else {
                // Weak pull toward the own hub region and the centre.
                for a in 0..3 {
                    force[i][a] += (node.anchor[a] - node.pos[a]) * 0.006 - node.pos[a] * 0.006;
                }
            }
        }
        for i in 1..n {
            let node = &mut self.nodes[i];
            for a in 0..3 {
                node.vel[a] = (node.vel[a] + force[i][a] / node.mass) * 0.86;
                node.vel[a] = node.vel[a].clamp(-0.08, 0.08);
                node.pos[a] += node.vel[a];
            }
        }
    }

    pub fn decay_flash(&mut self, dt: f32) {
        let k = 0.1f32.powf(dt);
        for n in &mut self.nodes {
            n.flash *= k;
        }
        for e in &mut self.edges {
            if e.grow < 1.0 {
                e.grow = (e.grow + dt * 1.1).min(1.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: i64, cat: &str) -> NodeInfo {
        NodeInfo {
            id,
            category: cat.into(),
            label: format!("n{id}"),
            uses: 0,
        }
    }

    #[test]
    fn hubs_always_exist() {
        let g = Graph::new();
        assert_eq!(g.nodes.len(), 1 + COUNT);
        assert_eq!(g.entity_count(), 0);
    }

    #[test]
    fn add_node_is_upsert() {
        let mut g = Graph::new();
        let a = g.add_node(&info(1, "web"));
        let b = g.add_node(&info(1, "web"));
        assert_eq!(a, b);
        assert_eq!(g.entity_count(), 1);
        assert_eq!(g.nodes[a].cat, category::WEB);
    }

    #[test]
    fn duplicate_edges_ignored() {
        let mut g = Graph::new();
        g.add_node(&info(1, "web"));
        g.add_node(&info(2, "shell"));
        assert!(g.add_edge(1, 2).is_some());
        assert!(g.add_edge(2, 1).is_none());
        assert!(g.add_edge(1, 99).is_none());
        assert_eq!(g.relation_count(), 1);
    }

    #[test]
    fn snapshot_and_incremental_converge() {
        let nodes: Vec<_> = (1..=30).map(|i| info(i, "memory")).collect();
        let a = Graph::from_snapshot(&nodes, &[]);
        let mut b = Graph::new();
        for n in &nodes {
            b.add_node(n);
        }
        for _ in 0..120 {
            b.step();
        }
        for (x, y) in a.nodes.iter().zip(&b.nodes) {
            for k in 0..3 {
                assert!((x.pos[k] - y.pos[k]).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn physics_stays_finite_at_cap() {
        let nodes: Vec<_> = (1..=400)
            .map(|i| info(i, ["web", "shell", "people"][i as usize % 3]))
            .collect();
        let g = Graph::from_snapshot(&nodes, &[]);
        assert!(g
            .nodes
            .iter()
            .all(|n| n.pos.iter().all(|v| v.is_finite() && v.abs() < 10.0)));
    }

    #[test]
    fn remove_keeps_indices_consistent() {
        let mut g = Graph::new();
        for i in 1..=5 {
            g.add_node(&info(i, "tools"));
        }
        g.add_edge(2, 5);
        g.remove_node(3);
        assert_eq!(g.entity_count(), 4);
        assert_eq!(g.nodes[g.index_of(5).unwrap()].id, Some(5));
        assert_eq!(g.relation_count(), 1);
    }
}
