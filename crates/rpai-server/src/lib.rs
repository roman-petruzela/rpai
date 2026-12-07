//! HTTP server: REST API, chat streaming and the embedded web client.

mod api;
mod chat;
mod tts;
mod ws;

use axum::{
    extract::DefaultBodyLimit,
    middleware,
    response::Html,
    routing::{delete, get, post, put},
    Router,
};
use rpai_core::state::AppState;

const INDEX_HTML: &str = include_str!("../static/index.html");
/// Requests are small JSON documents; anything larger is rejected early.
const MAX_BODY_BYTES: usize = 64 * 1024;

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/chat", post(chat::chat_handler))
        .route("/chat/stream", post(chat::chat_stream_handler))
        .route("/status", get(api::status))
        .route("/history", get(api::history))
        .route("/memories", get(api::list_memories))
        .route("/memories/{id}", delete(api::delete_memory))
        .route("/graph/nodes", get(api::graph_nodes))
        .route(
            "/graph/nodes/{id}",
            get(api::graph_node)
                .patch(api::graph_edit_node)
                .delete(api::graph_delete_node),
        )
        .route(
            "/graph/observations/{id}",
            delete(api::graph_delete_observation),
        )
        .route("/graph/relations/{id}", delete(api::graph_delete_relation))
        .route("/profile", get(api::get_profile))
        .route(
            "/profile/{key}",
            put(api::put_profile).delete(api::delete_profile),
        )
        .route("/projects", post(api::add_project))
        .route("/tts", post(tts::synthesize))
        .route("/modules", get(api::list_modules))
        .route("/modules/reload", post(api::reload_modules))
        .route("/modules/{name}/enable", post(api::enable_module))
        .route("/modules/{name}/disable", post(api::disable_module))
        .route("/governor", get(api::governor))
        .route("/ws", get(ws::handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            api::require_token,
        ));

    Router::new()
        .route("/", get(index_handler))
        .nest("/api", api)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

pub async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        let mut terminate =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(signal) => signal,
                Err(error) => {
                    tracing::warn!(%error, "SIGTERM handler unavailable");
                    let _ = ctrl_c.await;
                    return;
                }
            };
        tokio::select! {
            _ = ctrl_c => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
    tracing::info!("shutdown requested");
}

/// Serves the API until a shutdown signal arrives.
pub async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
}
