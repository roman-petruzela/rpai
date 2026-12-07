//! `GET /api/ws`: live event stream plus chat commands for visual clients.
//!
//! The client first receives a `Snapshot`, then every event in order. When it
//! falls behind the bus (`Lagged`), it gets a fresh snapshot instead of a gap.

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::Response,
};
use rpai_core::{
    chat::pipeline::{self, ChatInput},
    graph,
    state::AppState,
};
use rpai_proto::{ClientMsg, ServerMsg};
use std::time::Duration;
use tokio::{sync::mpsc, task::JoinHandle};

const MAX_MESSAGE_CHARS: usize = 12_000;

pub async fn handler(State(state): State<AppState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| client_loop(socket, state))
}

async fn send(socket: &mut WebSocket, message: &ServerMsg) -> bool {
    match serde_json::to_string(message) {
        // A client that stops reading must not wedge the loop.
        Ok(text) => matches!(
            tokio::time::timeout(Duration::from_secs(10), socket.send(Message::text(text))).await,
            Ok(Ok(()))
        ),
        Err(error) => {
            tracing::error!(%error, "failed to encode websocket message");
            true
        }
    }
}

async fn client_loop(mut socket: WebSocket, state: AppState) {
    let (_, mut events) = state.bus.subscribe();
    let snapshot = graph::snapshot(&state).await;
    if !send(&mut socket, &ServerMsg::Snapshot(Box::new(snapshot))).await {
        return;
    }
    // Chat answers already reach the bus through the pipeline; this task only
    // keeps the pipeline's channel open (dropping it cancels generation).
    let mut chat: Option<JoinHandle<()>> = None;

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(envelope) => {
                    if !send(&mut socket, &ServerMsg::Event(envelope)).await {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::debug!(missed, "websocket client lagged; resending snapshot");
                    let snapshot = graph::snapshot(&state).await;
                    if !send(&mut socket, &ServerMsg::Snapshot(Box::new(snapshot))).await {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<ClientMsg>(&text) {
                        Ok(message) => handle(&state, message, &mut chat),
                        Err(error) => tracing::debug!(%error, "ignoring invalid client message"),
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    if let Some(task) = chat {
        task.abort();
    }
}

fn handle(state: &AppState, message: ClientMsg, chat: &mut Option<JoinHandle<()>>) {
    match message {
        ClientMsg::Chat {
            message,
            session_id,
            use_search,
        } => {
            let text = message.trim().to_string();
            if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS {
                return;
            }
            if let Some(task) = chat.take() {
                task.abort();
            }
            let (sender, mut receiver) = mpsc::channel(64);
            pipeline::spawn(
                state.clone(),
                ChatInput {
                    message: text,
                    session_id: session_id.unwrap_or_else(|| "default".into()),
                    use_search,
                    speak: false,
                },
                sender,
            );
            *chat = Some(tokio::spawn(async move {
                while receiver.recv().await.is_some() {}
            }));
        }
        ClientMsg::Cancel => {
            if let Some(task) = chat.take() {
                task.abort();
            }
        }
    }
}
