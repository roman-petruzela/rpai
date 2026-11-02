mod api;
mod chat;
mod clock;
mod config;
mod db;
mod llm;
mod memory;
mod modules;
mod search;
mod speech;
mod state;
mod text;
mod tts;

use axum::{
    extract::DefaultBodyLimit,
    middleware,
    response::Html,
    routing::{delete, get, post, put},
    Router,
};
use std::error::Error;
use tracing_subscriber::EnvFilter;

use config::Config;
use db::Db;
use state::AppState;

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

async fn shutdown_signal() {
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,rpai=info")),
        )
        .with_target(false)
        .init();

    let config = Config::from_env()?;
    let address = config.address;

    let db = Db::open(&config.database_path)?;
    tracing::info!(
        model = %config.ollama.chat_model,
        memory_model = %config.ollama.memory_model,
        ollama = %config.ollama.base_url,
        concurrency = config.ollama.concurrency,
        web_search = config.web_search_enabled,
        memory_auto = config.memory.auto_analysis,
        tts = config.tts.is_some(),
        "configuration loaded"
    );
    if config.api_token.is_none() && !address.ip().is_loopback() {
        tracing::warn!(
            %address,
            "listening on a non-loopback address without JARVIS_API_TOKEN; anyone on the network can use the assistant"
        );
    }

    let state = AppState::new(config, db).await?;
    match state.llm.version().await {
        Ok(version) => tracing::info!(%version, "Ollama reachable"),
        Err(error) => tracing::warn!(%error, "Ollama is not reachable yet"),
    }

    let listener = tokio::net::TcpListener::bind(address).await?;
    tracing::info!("J.A.R.V.I.S. online at http://{address}");
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}
