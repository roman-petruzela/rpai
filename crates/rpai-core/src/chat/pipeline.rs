//! The chat request pipeline shared by the streaming and non-streaming APIs.
//!
//! The pipeline runs in its own task and reports progress through a channel.
//! When the client goes away the channel closes; generation is then stopped
//! (which also stops Ollama from spending CPU on an answer nobody reads), and
//! any partial answer is stored and marked as interrupted.

use rpai_proto::{AssistantState as ProtoState, Event as ProtoEvent, Metrics};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};
use tokio::sync::mpsc;
use tracing::Instrument;

use super::{
    events::{AssistantState, ChatEvent, Completion, DoneSummary, Timings},
    prompt::{self, TurnContext},
};
use crate::{
    bus::EventBus,
    db::MessageStatus,
    llm::{ChatParams, LlmError, Message, StreamEvent},
    memory,
    modules::{ContextRequest, ContextSection, PowerLevel, Progress},
    state::AppState,
};

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

pub struct ChatInput {
    pub message: String,
    pub session_id: String,
    pub use_search: bool,
    pub speak: bool,
}

/// Wraps the event channel and mirrors everything onto the event bus.
/// Sending fails only when the client is gone.
struct Sink {
    sender: mpsc::Sender<ChatEvent>,
    bus: EventBus,
    stream: String,
    tool_open: AtomicBool,
}

impl Sink {
    fn new(sender: mpsc::Sender<ChatEvent>, bus: EventBus, stream: String) -> Self {
        Self {
            sender,
            bus,
            stream,
            tool_open: AtomicBool::new(false),
        }
    }

    /// Translates a chat event into bus events for the visual clients.
    fn mirror(&self, event: &ChatEvent) {
        match event {
            ChatEvent::Status(state) => {
                let mapped = match state {
                    AssistantState::Thinking => ProtoState::Thinking,
                    AssistantState::Searching => ProtoState::Tool,
                    AssistantState::Queued => ProtoState::Queued,
                    AssistantState::Generating => ProtoState::Speaking,
                    AssistantState::Paused => ProtoState::Paused,
                    AssistantState::Done => ProtoState::Idle,
                    AssistantState::Error => ProtoState::Error,
                };
                if *state == AssistantState::Searching {
                    self.tool_open.store(true, Ordering::Relaxed);
                    self.bus.emit(ProtoEvent::ToolCallStarted {
                        tool: "web.search".into(),
                        category: "web".into(),
                        args_summary: String::new(),
                    });
                } else if self.tool_open.swap(false, Ordering::Relaxed) {
                    self.bus.emit(ProtoEvent::ToolCallFinished {
                        tool: "web.search".into(),
                        category: "web".into(),
                        ok: true,
                    });
                }
                self.bus.emit(ProtoEvent::StateChanged { state: mapped });
            }
            ChatEvent::Token(text) => {
                self.bus.emit(ProtoEvent::Token {
                    text: text.clone(),
                    stream: self.stream.clone(),
                });
            }
            ChatEvent::Log(text) => self.bus.log("core", text.clone()),
            ChatEvent::Sources(sources) => {
                self.bus.log("web", format!("{} sources", sources.len()));
            }
            ChatEvent::Done(summary) => {
                if let Some(tps) = summary.tokens_per_second {
                    let previous = self.bus.live().metrics;
                    self.bus.emit(ProtoEvent::Metrics(Metrics {
                        tokens_per_sec: tps as f32,
                        ..previous
                    }));
                }
                self.bus.emit(ProtoEvent::Done {
                    ok: summary.status == Completion::Complete,
                    stream: self.stream.clone(),
                });
                // Whatever the outcome, the assistant is idle again.
                self.bus.emit(ProtoEvent::StateChanged {
                    state: ProtoState::Idle,
                });
            }
            ChatEvent::Error(message) => {
                self.bus.emit(ProtoEvent::Error {
                    kind: "chat".into(),
                    message: message.clone(),
                });
            }
            ChatEvent::Speech(_) => {}
        }
    }

    async fn send(&self, event: ChatEvent) -> bool {
        self.mirror(&event);
        self.sender.send(event).await.is_ok()
    }

    async fn status(&self, state: AssistantState) -> bool {
        self.send(ChatEvent::Status(state)).await
    }

    async fn log(&self, text: impl Into<String>) -> bool {
        self.send(ChatEvent::Log(text.into())).await
    }

    async fn closed(&self) {
        self.sender.closed().await
    }
}

pub fn spawn(state: AppState, input: ChatInput, sender: mpsc::Sender<ChatEvent>) {
    let bus = state.bus.clone();
    let stream = format!("chat:{}", input.session_id);
    let request_id = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let span = tracing::info_span!("chat", req = request_id);
    tokio::spawn(run(state, input, Sink::new(sender, bus, stream), request_id).instrument(span));
}

async fn run(state: AppState, input: ChatInput, sink: Sink, request_id: u64) {
    let started = Instant::now();
    // Registered for the whole request so background memory work stays paused.
    let _activity = state.scheduler.begin_interactive();
    tracing::info!(
        session = %input.session_id,
        message_chars = input.message.chars().count(),
        search_allowed = input.use_search,
        speak = input.speak,
        "chat request received"
    );

    sink.status(AssistantState::Thinking).await;
    sink.log("ANALYSIS: Evaluating user request.").await;

    let prepared = match prepare(&state, &input, &sink).await {
        Ok(prepared) => prepared,
        Err(message) => {
            sink.status(AssistantState::Error).await;
            sink.send(ChatEvent::Error(message)).await;
            return;
        }
    };
    let context_ms = started.elapsed().as_millis();

    let generation = generate(&state, &input, &sink, prepared.messages, started).await;
    finish(
        &state,
        &input,
        &sink,
        request_id,
        started,
        context_ms,
        prepared.context_reasons,
        generation,
    )
    .await;
}

struct Prepared {
    messages: Vec<Message>,
    /// Module name → loggable reason for what it contributed.
    context_reasons: BTreeMap<String, String>,
}

async fn prepare(state: &AppState, input: &ChatInput, sink: &Sink) -> Result<Prepared, String> {
    let db = &state.db;
    db.save_message(
        &input.session_id,
        "user",
        &input.message,
        MessageStatus::Complete,
    )
    .await
    .map_err(|error| {
        tracing::error!(%error, "failed to save user message");
        "The message could not be saved.".to_string()
    })?;

    let (history, profile) = tokio::join!(
        db.load_context_history(&input.session_id, state.config.history_limit),
        db.load_profile()
    );
    let history = history.map_err(|error| {
        tracing::error!(%error, "failed to load history");
        "Conversation history is unavailable.".to_string()
    })?;
    let profile = profile.unwrap_or_else(|error| {
        tracing::warn!(%error, "profile unavailable");
        Vec::new()
    });

    let request = ContextRequest {
        message: input.message.clone(),
        previous_user_message: history
            .iter()
            .rev()
            .filter(|m| m.role == "user")
            .nth(1)
            .map(|m| m.content.clone()),
        web_allowed: input.use_search,
    };

    let (memories, projects, (sections, context_reasons)) = tokio::join!(
        recall_memories(state, input, sink),
        find_projects(state, input),
        module_context(state, &request, sink),
    );

    let context = TurnContext {
        memories,
        projects,
        sections,
    };
    let system =
        prompt::system_prompt(&state.config.bot_name, &profile, &crate::clock::today_iso());
    let messages = prompt::build_messages(system, history, &context);

    let context_chars: usize = messages.iter().map(|m| m.content.chars().count()).sum();
    tracing::info!(messages = messages.len(), context_chars, "prompt assembled");
    sink.log(format!(
        "LLM: Context: {} messages, {} characters.",
        messages.len(),
        context_chars
    ))
    .await;

    Ok(Prepared {
        messages,
        context_reasons,
    })
}

async fn recall_memories(
    state: &AppState,
    input: &ChatInput,
    sink: &Sink,
) -> Vec<memory::MemoryMatch> {
    if crate::text::is_smalltalk(&crate::text::fold(&input.message)) {
        return Vec::new();
    }
    match memory::recall(
        &state.db,
        &state.llm,
        &input.message,
        state.config.memory.recall_limit,
    )
    .await
    {
        Ok(memories) => {
            tracing::info!(count = memories.len(), "memory recall finished");
            if !memories.is_empty() {
                sink.log(format!(
                    "MEMORY: Retrieved {} relevant memories.",
                    memories.len()
                ))
                .await;
            }
            memories
        }
        Err(error) => {
            tracing::warn!(%error, "memory recall unavailable");
            sink.log("MEMORY: Recall unavailable; continuing without long-term memory.")
                .await;
            Vec::new()
        }
    }
}

async fn find_projects(state: &AppState, input: &ChatInput) -> Vec<String> {
    match state.db.has_projects().await {
        Ok(true) => state
            .db
            .search_projects(&input.message)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "project search failed");
                Vec::new()
            }),
        Ok(false) => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "project lookup failed");
            Vec::new()
        }
    }
}

/// Collects reference sections from context modules (e.g. web search),
/// forwarding their progress to the client while they work.
async fn module_context(
    state: &AppState,
    request: &ContextRequest,
    sink: &Sink,
) -> (Vec<ContextSection>, BTreeMap<String, String>) {
    let (progress, mut updates) = mpsc::unbounded_channel();
    let gather = async move {
        let replies = state.modules.gather_context(request, &progress).await;
        drop(progress);
        replies
    };
    let forward = async {
        while let Some(update) = updates.recv().await {
            match update {
                Progress::Status { state } if state == "searching" => {
                    sink.status(AssistantState::Searching).await;
                }
                Progress::Status { .. } => {}
                Progress::Log { message } => {
                    sink.log(crate::text::truncate_chars(&message, 200)).await;
                }
            }
        }
    };
    let (replies, ()) = tokio::join!(gather, forward);

    let mut sections = Vec::new();
    let mut sources = Vec::new();
    let mut reasons = BTreeMap::new();
    for (module, reply) in replies {
        tracing::info!(module = %module, reason = %reply.reason, "context module finished");
        sections.extend(reply.section);
        sources.extend(reply.sources);
        reasons.insert(module, reply.reason);
    }
    if !sources.is_empty() {
        sink.send(ChatEvent::Sources(sources)).await;
    }
    (sections, reasons)
}

enum Outcome {
    Complete,
    ClientGone,
    Failed(LlmError),
    /// Stopped by the governor to protect the device.
    Protected(String),
}

struct Generation {
    reply: String,
    outcome: Outcome,
    metrics: Option<crate::llm::OllamaMetrics>,
    queue_ms: u128,
    http_ms: Option<u128>,
    first_token_ms: Option<u128>,
    chunks: u64,
}

async fn generate(
    state: &AppState,
    input: &ChatInput,
    sink: &Sink,
    messages: Vec<Message>,
    started: Instant,
) -> Generation {
    let mut generation = Generation {
        reply: String::new(),
        outcome: Outcome::ClientGone,
        metrics: None,
        queue_ms: 0,
        http_ms: None,
        first_token_ms: None,
        chunks: 0,
    };

    if state.governor.level() == PowerLevel::Paused {
        let reason = state.governor.current().summary();
        tracing::warn!(%reason, "generation waiting for device protection");
        sink.status(AssistantState::Paused).await;
        sink.log(format!("PROTECTION: Waiting: {reason}")).await;
        tokio::select! {
            _ = state.governor.wait_at_most(PowerLevel::Reduced) => {
                sink.log("PROTECTION: Conditions improved; continuing.").await;
            }
            _ = tokio::time::sleep(state.config.modules.max_pause_wait) => {
                generation.outcome = Outcome::Protected(reason);
                return generation;
            }
            _ = sink.closed() => return generation,
        }
    }

    let queued = Instant::now();
    if state.scheduler.active_interactive() > state.config.ollama.concurrency {
        sink.status(AssistantState::Queued).await;
    }
    let _permit = tokio::select! {
        permit = state.scheduler.acquire() => permit,
        _ = sink.closed() => return generation,
    };
    generation.queue_ms = queued.elapsed().as_millis();

    sink.status(AssistantState::Generating).await;
    sink.log(format!(
        "LLM: Sending request to {}.",
        state.config.ollama.chat_model
    ))
    .await;

    let llm = &state.llm;
    let mut options = llm.base_options();
    if state.governor.level() == PowerLevel::Reduced {
        let limit = state.config.modules.reduced_max_tokens;
        options.num_predict = Some(limit);
        tracing::info!(limit, reason = %state.governor.current().summary(), "reduced power level: answer length limited");
        sink.log(format!(
            "PROTECTION: Reduced mode, answer limited to {limit} tokens."
        ))
        .await;
    }
    let http_started = Instant::now();
    let params = ChatParams {
        model: &llm.config().chat_model,
        messages: &messages,
        options,
        json_format: false,
    };
    let mut stream = tokio::select! {
        result = llm.chat_stream(params) => match result {
            Ok(stream) => stream,
            Err(error) => {
                generation.outcome = Outcome::Failed(error);
                return generation;
            }
        },
        _ = sink.closed() => return generation,
    };
    generation.http_ms = Some(http_started.elapsed().as_millis());
    sink.log("LLM: Connection established. Waiting for first token...")
        .await;

    let speak = input.speak && state.modules.speech().is_some();
    if input.speak && !speak {
        tracing::info!("speech requested but TTS is not configured");
    }
    let mut segmenter = speak.then(crate::speech::Segmenter::default);

    generation.outcome = loop {
        let event = tokio::select! {
            biased;
            _ = sink.closed() => break Outcome::ClientGone,
            _ = state.governor.wait_above(PowerLevel::Reduced) => {
                break Outcome::Protected(state.governor.current().summary());
            }
            event = stream.next() => event,
        };
        match event {
            Some(Ok(StreamEvent::Token(token))) => {
                if generation.first_token_ms.is_none() {
                    let ms = started.elapsed().as_millis();
                    generation.first_token_ms = Some(ms);
                    tracing::info!(first_token_ms = ms, "first token received");
                }
                generation.reply.push_str(&token);
                let sentences = segmenter
                    .as_mut()
                    .map(|s| s.push(&token))
                    .unwrap_or_default();
                if !sink.send(ChatEvent::Token(token)).await {
                    break Outcome::ClientGone;
                }
                for sentence in sentences {
                    sink.send(ChatEvent::Speech(sentence)).await;
                }
            }
            Some(Ok(StreamEvent::Done(metrics))) => {
                generation.metrics = Some(metrics);
                break Outcome::Complete;
            }
            Some(Err(error)) => break Outcome::Failed(error),
            None => break Outcome::Failed(LlmError::Incomplete),
        }
    };
    // The trailing sentence is only spoken for complete answers.
    if let (Some(segmenter), Outcome::Complete) = (segmenter, &generation.outcome) {
        for sentence in segmenter.finish() {
            sink.send(ChatEvent::Speech(sentence)).await;
        }
    }
    generation.chunks = stream.chunks;
    if stream.malformed_lines > 0 {
        tracing::warn!(
            malformed_lines = stream.malformed_lines,
            "stream contained malformed lines"
        );
    }
    generation
}

#[allow(clippy::too_many_arguments)]
async fn finish(
    state: &AppState,
    input: &ChatInput,
    sink: &Sink,
    request_id: u64,
    started: Instant,
    context_ms: u128,
    context_reasons: BTreeMap<String, String>,
    generation: Generation,
) {
    let has_text = !generation.reply.trim().is_empty();
    let completion = match (&generation.outcome, has_text) {
        (Outcome::Complete, _) => Completion::Complete,
        (_, true) => Completion::Interrupted,
        (_, false) => Completion::Failed,
    };

    // The single place where an assistant message is stored.
    if has_text {
        let status = match completion {
            Completion::Complete => MessageStatus::Complete,
            _ => MessageStatus::Interrupted,
        };
        if let Err(error) = state
            .db
            .save_message(&input.session_id, "assistant", &generation.reply, status)
            .await
        {
            tracing::error!(%error, "failed to save assistant message");
        }
    }

    let memory = if completion == Completion::Complete {
        state.memory.schedule(&input.message)
    } else {
        "skipped_incomplete"
    };

    let metrics = generation.metrics;
    let summary = DoneSummary {
        request_id,
        status: completion,
        model: state.config.ollama.chat_model.clone(),
        context: context_reasons,
        timings: Timings {
            context_ms,
            queue_ms: generation.queue_ms,
            http_ms: generation.http_ms,
            first_token_ms: generation.first_token_ms,
            total_ms: started.elapsed().as_millis(),
        },
        chunks: generation.chunks,
        response_chars: generation.reply.chars().count(),
        tokens_per_second: metrics.as_ref().and_then(|m| m.tokens_per_second()),
        metrics,
    };
    log_summary(&summary, memory, &generation.outcome);

    match &generation.outcome {
        Outcome::Complete => {
            sink.log(format!(
                "COMPLETE: {} characters generated.",
                summary.response_chars
            ))
            .await;
            sink.status(AssistantState::Done).await;
        }
        Outcome::ClientGone => {}
        Outcome::Failed(error) => {
            sink.log(format!("ERROR: {error}")).await;
            sink.status(AssistantState::Error).await;
            let message = if has_text {
                "The response was interrupted; the partial answer was saved.".to_string()
            } else {
                user_facing_error(error)
            };
            sink.send(ChatEvent::Error(message)).await;
        }
        Outcome::Protected(reason) => {
            sink.log(format!("PROTECTION: {reason}")).await;
            sink.status(AssistantState::Error).await;
            let saved = if has_text {
                " The partial answer was saved."
            } else {
                ""
            };
            sink.send(ChatEvent::Error(format!(
                "Generation was stopped to protect the device ({reason}).{saved}"
            )))
            .await;
        }
    }
    sink.send(ChatEvent::Done(Box::new(summary))).await;
}

fn user_facing_error(error: &LlmError) -> String {
    match error {
        LlmError::Connect(_) => "Unable to connect to Ollama. Check whether it is running.".into(),
        LlmError::Status(404, _) => "The configured model is not available in Ollama.".into(),
        _ => format!("Generation failed: {error}"),
    }
}

fn log_summary(summary: &DoneSummary, memory: &'static str, outcome: &Outcome) {
    let m = summary.metrics.as_ref();
    let fields = (
        m.and_then(|m| crate::llm::seconds(m.load_duration)),
        m.and_then(|m| crate::llm::seconds(m.prompt_eval_duration)),
        m.and_then(|m| crate::llm::seconds(m.eval_duration)),
        m.and_then(|m| crate::llm::seconds(m.total_duration)),
    );
    tracing::info!(
        status = ?summary.status,
        model = %summary.model,
        context = ?summary.context,
        memory,
        context_ms = summary.timings.context_ms,
        queue_ms = summary.timings.queue_ms,
        http_ms = ?summary.timings.http_ms,
        first_token_ms = ?summary.timings.first_token_ms,
        total_ms = summary.timings.total_ms,
        load_s = ?fields.0,
        prompt_eval_s = ?fields.1,
        generation_s = ?fields.2,
        ollama_total_s = ?fields.3,
        prompt_tokens = ?m.and_then(|m| m.prompt_eval_count),
        prompt_tps = ?m.and_then(|m| m.prompt_tokens_per_second()).map(|v| (v * 100.0).round() / 100.0),
        generated_tokens = ?m.and_then(|m| m.eval_count),
        tokens_per_second = ?summary.tokens_per_second.map(|v| (v * 100.0).round() / 100.0),
        done_reason = ?m.and_then(|m| m.done_reason.as_deref()),
        chunks = summary.chunks,
        response_chars = summary.response_chars,
        "chat request finished"
    );
    match outcome {
        Outcome::ClientGone => tracing::info!("client disconnected; generation stopped"),
        Outcome::Failed(error) => tracing::warn!(%error, "generation failed"),
        Outcome::Protected(reason) => {
            tracing::warn!(%reason, "generation stopped by device protection")
        }
        Outcome::Complete => {}
    }
}
