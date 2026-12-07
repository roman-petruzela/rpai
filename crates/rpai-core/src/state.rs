//! Shared application state.

use std::sync::Arc;
use tokio::sync::Semaphore;

use crate::{
    bus::EventBus,
    config::Config,
    db::Db,
    graph::store::Knowledge,
    llm::{LlmProvider, LlmScheduler, OllamaClient, Roles},
    memory::MemoryQueue,
    modules::{builtin::BuiltinEnv, Governor, ProcessRuntime, Registry, RegistryOptions},
};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Db,
    pub bus: EventBus,
    pub llm: Arc<dyn LlmProvider>,
    pub roles: Roles,
    pub knowledge: Knowledge,
    pub scheduler: Arc<LlmScheduler>,
    pub memory: MemoryQueue,
    pub modules: Arc<Registry>,
    pub governor: Governor,
    pub tts_permits: Arc<Semaphore>,
}

impl AppState {
    pub async fn new(config: Config, db: Db) -> Result<Self, reqwest::Error> {
        // One connection pool for everything. There is deliberately no total
        // timeout: long generations are bounded by the idle (read) timeout,
        // and short requests set their own per-request timeout.
        let http = reqwest::Client::builder()
            .connect_timeout(config.ollama.connect_timeout)
            .read_timeout(config.ollama.idle_timeout)
            .build()?;

        let llm: Arc<dyn LlmProvider> =
            Arc::new(OllamaClient::new(http.clone(), config.ollama.clone()));
        Self::with_provider(config, db, http, llm).await
    }

    /// Builds the state around any provider (used by tests with the mock).
    pub async fn with_provider(
        config: Config,
        db: Db,
        http: reqwest::Client,
        llm: Arc<dyn LlmProvider>,
    ) -> Result<Self, reqwest::Error> {
        let roles = Roles::from_config(llm.clone(), &config.ollama);
        let bus = EventBus::new();
        let scheduler = Arc::new(LlmScheduler::new(config.ollama.concurrency));

        let modules = Arc::new(
            Registry::load(
                db.clone(),
                RegistryOptions {
                    modules_dir: config.modules.dir.clone(),
                    runtime: ProcessRuntime {
                        data_root: config.modules.data_dir.clone(),
                        allow_unsandboxed: config.modules.allow_unsandboxed,
                    },
                    builtin: BuiltinEnv {
                        http: http.clone(),
                        web_search_enabled: config.web_search_enabled,
                        tts: config.tts.clone(),
                    },
                },
            )
            .await,
        );
        let governor = Governor::start(modules.clone(), config.modules.governor_interval);

        let knowledge = Knowledge::new(db.clone(), roles.clone(), bus.clone());
        let memory = if config.memory.auto_analysis {
            MemoryQueue::start(
                knowledge.clone(),
                scheduler.clone(),
                governor.clone(),
                config.memory.queue_capacity,
                config.memory.idle_delay,
            )
        } else {
            MemoryQueue::disabled()
        };

        Ok(Self {
            config: Arc::new(config),
            db,
            bus,
            llm,
            roles,
            knowledge,
            scheduler,
            memory,
            modules,
            governor,
            tts_permits: Arc::new(Semaphore::new(1)),
        })
    }
}
