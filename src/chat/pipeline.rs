//! The chat request pipeline shared by the streaming and non-streaming APIs.
//!
//! The pipeline runs in its own task and reports progress through a channel.
//! When the client goes away the channel closes; generation is then stopped
//! (which also stops Ollama from spending CPU on an answer nobody reads), and
//! any partial answer is stored and marked as interrupted.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use tokio::sync::mpsc;
use tracing::Instrument;

use super::{
    events::{AssistantState, ChatEvent, Completion, DoneSummary, Timings},
    prompt::{self, TurnContext, WebContext},
};
use crate::{
    db::MessageStatus,
    llm::{ChatParams, LlmError, Message, StreamEvent},
    memory,
    search::{self, SearchDecision},
    state::AppState,
};

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

pub struct ChatInput {
    pub message: String,
    pub session_id: String,
    pub use_search: bool,
    pub speak: bool,
}

/// Wraps the event channel. Sending fails only when the client is gone.
struct Sink(mpsc::Sender<ChatEvent>);

impl Sink {
    async fn send(&self, event: ChatEvent) -> bool {
        self.0.send(event).await.is_ok()
    }

    async fn status(&self, state: AssistantState) -> bool {
        self.send(ChatEvent::Status(state)).await
    }

    async fn log(&self, text: impl Into<String>) -> bool {
        self.send(ChatEvent::Log(text.into())).await
    }

    async fn closed(&self) {
        self.0.closed().await
    }
}

pub fn spawn(state: AppState, input: ChatInput, sender: mpsc::Sender<ChatEvent>) {
    let request_id = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let span = tracing::info_span!("chat", req = request_id);
    tokio::spawn(run(state, input, Sink(sender), request_id).instrument(span));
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
        prepared.search_reason,
        generation,
    )
    .await;
}

struct Prepared {
    messages: Vec<Message>,
    search_reason: &'static str,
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

    let previous_user = history
        .iter()
        .rev()
        .filter(|m| m.role == "user")
        .nth(1)
        .map(|m| m.content.as_str());
    let decision = if state.config.web_search_enabled {
        search::decide(&input.message, previous_user)
    } else {
        SearchDecision::Skip("disabled_by_config")
    };

    let (memories, projects, (web, search_reason)) = tokio::join!(
        recall_memories(state, input, sink),
        find_projects(state, input),
        web_context(state, input, sink, decision),
    );

    let context = TurnContext {
        memories,
        projects,
        web,
    };
    let system = prompt::system_prompt(&profile, &crate::clock::today_iso());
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
        search_reason,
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

async fn web_context(
    state: &AppState,
    input: &ChatInput,
    sink: &Sink,
    decision: SearchDecision,
) -> (WebContext, &'static str) {
    let (query, reason) = match decision {
        SearchDecision::Skip(reason) => {
            tracing::info!(reason, "web search skipped");
            return (WebContext::None, reason);
        }
        SearchDecision::Search { query, reason } => (query, reason),
    };
    if !input.use_search {
        tracing::info!(reason, "web search needed but not permitted by client");
        sink.log("WEB SEARCH: Would help here, but search is switched off.")
            .await;
        return (WebContext::NotPermitted, "not_permitted");
    }

    sink.status(AssistantState::Searching).await;
    sink.log("WEB SEARCH: Querying DuckDuckGo.").await;
    let started = Instant::now();
    match search::search(&state.http, &query).await {
        Ok(results) => {
            tracing::info!(
                reason,
                results = results.len(),
                elapsed_ms = started.elapsed().as_millis(),
                "web search finished"
            );
            sink.log(format!("WEB SEARCH: {} results.", results.len()))
                .await;
            sink.send(ChatEvent::Sources(results.clone())).await;
            (WebContext::Results(results), reason)
        }
        Err(error) => {
            tracing::warn!(reason, %error, "web search failed");
            sink.log("WEB SEARCH: Search failed; answering without it.")
                .await;
            (WebContext::Failed, "failed")
        }
    }
}

enum Outcome {
    Complete,
    ClientGone,
    Failed(LlmError),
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
    let http_started = Instant::now();
    let params = ChatParams {
        model: &llm.config().chat_model,
        messages: &messages,
        options: llm.base_options(),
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

    let speak = input.speak && state.config.tts.is_some();
    if input.speak && !speak {
        tracing::info!("speech requested but TTS is not configured");
    }
    let mut segmenter = speak.then(crate::speech::Segmenter::default);

    generation.outcome = loop {
        let event = tokio::select! {
            biased;
            _ = sink.closed() => break Outcome::ClientGone,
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
    search_reason: &'static str,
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
        search: search_reason,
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
        search = summary.search,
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
        Outcome::Complete => {}
    }
}
