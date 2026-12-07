//! Shared API and event types for the rpai server and all clients.
//!
//! This crate only depends on `serde`, so it compiles for `wasm32` as well.

use serde::{Deserialize, Serialize};

/// What the assistant is doing right now. Drives colours, expression and camera.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum AssistantState {
    #[default]
    Idle,
    Thinking,
    /// A tool or web lookup is running.
    Tool,
    Speaking,
    Error,
    /// Waiting for a free model slot.
    Queued,
    /// Paused by the device governor (heat or low power).
    Paused,
}

pub type NodeId = i64;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct NodeInfo {
    pub id: NodeId,
    pub category: String,
    pub label: String,
    /// Usage count; renderers use it to pick which nodes stay visible.
    #[serde(default)]
    pub uses: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct EdgeInfo {
    pub from: NodeId,
    pub to: NodeId,
    pub kind: String,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
pub struct Metrics {
    pub tokens_per_sec: f32,
    /// Requests waiting for the model.
    pub queue: u32,
    /// CPU load of the server host, 0..100.
    pub cpu: f32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TaskInfo {
    pub id: i64,
    pub title: String,
    pub status: String,
    pub step: u32,
    pub total: u32,
}

/// Everything a client needs to draw the scene after (re)connecting.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// Sequence number of the last event reflected in this snapshot. Events
    /// may arrive again after it; clients must drop envelopes with `seq <= seq`.
    pub seq: u64,
    pub state: AssistantState,
    pub nodes: Vec<NodeInfo>,
    pub edges: Vec<EdgeInfo>,
    pub tasks: Vec<TaskInfo>,
    pub metrics: Metrics,
    pub bot_name: String,
    pub user_name: String,
    /// UI language, `en` or `cs`.
    pub language: String,
    pub host: String,
    pub model: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    StateChanged {
        state: AssistantState,
    },
    Token {
        text: String,
        /// Origin of the text: `chat:<session>` or `task:<id>`.
        #[serde(default)]
        stream: String,
    },
    /// A chat answer finished (or was interrupted).
    Done {
        ok: bool,
        #[serde(default)]
        stream: String,
    },
    ToolCallStarted {
        tool: String,
        category: String,
        args_summary: String,
    },
    ToolCallFinished {
        tool: String,
        category: String,
        ok: bool,
    },
    MemoryRecalled {
        node_ids: Vec<NodeId>,
        scores: Vec<f32>,
    },
    NodeCreated {
        id: NodeId,
        category: String,
        label: String,
    },
    EdgeCreated {
        from: NodeId,
        to: NodeId,
        kind: String,
    },
    NodesMerged {
        kept: NodeId,
        removed: Vec<NodeId>,
    },
    NodeRemoved {
        id: NodeId,
    },
    TaskProgress {
        task_id: i64,
        step: u32,
        total: u32,
        message: String,
    },
    Metrics(Metrics),
    /// One line for the HUD log, e.g. `mem   recall 'x' 0.83`.
    Log {
        channel: String,
        text: String,
    },
    Error {
        kind: String,
        message: String,
    },
}

/// An event with its position in the server's global event order.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Envelope {
    pub seq: u64,
    pub event: Event,
}

/// Messages from the server to a WebSocket client.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// Sent on connect and after the client fell behind (`Lagged`).
    Snapshot(Box<Snapshot>),
    Event(Envelope),
}

/// Messages from a client to the server.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Chat {
        message: String,
        #[serde(default)]
        session_id: Option<String>,
        #[serde(default)]
        use_search: bool,
    },
    /// Stops the generation in progress.
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_roundtrip() {
        let env = Envelope {
            seq: 7,
            event: Event::NodeCreated {
                id: 3,
                category: "web".into(),
                label: "ratatui".into(),
            },
        };
        let json = serde_json::to_string(&env).expect("serialize");
        assert!(json.contains("\"type\":\"node_created\""));
        let back: Envelope = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, env);
    }

    #[test]
    fn client_msg_defaults() {
        let msg: ClientMsg =
            serde_json::from_str(r#"{"type":"chat","message":"hi"}"#).expect("parse");
        assert_eq!(
            msg,
            ClientMsg::Chat {
                message: "hi".into(),
                session_id: None,
                use_search: false
            }
        );
    }

    #[test]
    fn snapshot_roundtrip() {
        let snap = Snapshot {
            seq: 2,
            state: AssistantState::Thinking,
            ..Snapshot::default()
        };
        let json =
            serde_json::to_string(&ServerMsg::Snapshot(Box::new(snap.clone()))).expect("serialize");
        let ServerMsg::Snapshot(back) = serde_json::from_str(&json).expect("parse") else {
            panic!("wrong variant");
        };
        assert_eq!(*back, snap);
    }
}
