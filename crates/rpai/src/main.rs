use rpai_core::{config::Config, db::Db, state::AppState};
use std::error::Error;
use tracing_subscriber::EnvFilter;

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
    tracing::info!("rpai online at http://{address}");
    rpai_server::serve(listener, state).await?;
    Ok(())
}
