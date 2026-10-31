//! Shared application state.

use std::sync::Arc;
use tokio::sync::Semaphore;

use crate::{
    config::Config,
    db::Db,
    llm::{LlmScheduler, OllamaClient},
    memory::MemoryQueue,
};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Db,
    pub llm: OllamaClient,
    pub scheduler: Arc<LlmScheduler>,
    pub memory: MemoryQueue,
    /// Shared client for search and other outbound HTTP.
    pub http: reqwest::Client,
    pub tts_permits: Arc<Semaphore>,
}

impl AppState {
    pub fn new(config: Config, db: Db) -> Result<Self, reqwest::Error> {
        // One connection pool for everything. There is deliberately no total
        // timeout: long generations are bounded by the idle (read) timeout,
        // and short requests set their own per-request timeout.
        let http = reqwest::Client::builder()
            .connect_timeout(config.ollama.connect_timeout)
            .read_timeout(config.ollama.idle_timeout)
            .build()?;

        let llm = OllamaClient::new(http.clone(), config.ollama.clone());
        let scheduler = Arc::new(LlmScheduler::new(config.ollama.concurrency));
        let memory = if config.memory.auto_analysis {
            MemoryQueue::start(
                db.clone(),
                llm.clone(),
                scheduler.clone(),
                config.memory.queue_capacity,
                config.memory.idle_delay,
            )
        } else {
            MemoryQueue::disabled()
        };

        Ok(Self {
            config: Arc::new(config),
            db,
            llm,
            scheduler,
            memory,
            http,
            tts_permits: Arc::new(Semaphore::new(1)),
        })
    }
}
