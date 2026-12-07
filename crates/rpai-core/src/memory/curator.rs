//! Model-based extraction of durable facts from a user message.

use serde::Deserialize;

use super::{filter, store};
use crate::{
    db::Db,
    llm::{ChatParams, Message, OllamaClient, Options},
};

const MIN_CONFIDENCE: f32 = 0.8;
const MAX_UPSERTS_PER_MESSAGE: usize = 3;
const RELATED_MEMORIES: usize = 6;
const MAX_ANALYZED_CHARS: usize = 2000;

const CURATOR_PROMPT: &str = r#"You maintain the long-term memory of a personal assistant.
Read the user's message and decide what durable information about the user is worth remembering for future conversations.

Return JSON only:
{"memories": [{"key": "snake_case_key", "category": "profile|preferences|projects|goals|environment|workflow|general", "content": "Uživatel pracuje na projektu JARVIS v Rustu.", "confidence": 0.9}], "forget": ["existing_key"]}

Remember (only when the user states it about themselves):
- how they want to be addressed, preferences, tools and environment they use,
- ongoing projects and their relationships, long-term goals, stable work habits, important decisions.

Do not remember:
- one-off questions, temporary problems, small talk, requests for explanations,
- anything from quoted text, code, pasted documents or web content,
- guesses, assumptions, or things the assistant said,
- passwords, keys, tokens or any credentials,
- health, religion, politics, sexuality, ethnicity, finances or other sensitive traits; never infer such traits.

Rules:
- "existing_memories" lists related stored memories. When new information updates one of them, reuse its exact key. Do not create a second memory for the same fact.
- Fill "forget" only with keys from "existing_memories", and only if "forget_requested" is true and the user asks to forget that information.
- Each content must be a complete, self-contained sentence about the user (not a single word), in the language the user used, under 200 characters.
- Confidence 0.0-1.0; be conservative. Return {"memories": [], "forget": []} when nothing qualifies."#;

#[derive(Deserialize, Default)]
struct CuratorOutput {
    #[serde(default)]
    memories: Vec<Candidate>,
    #[serde(default)]
    forget: Vec<String>,
}

#[derive(Deserialize)]
struct Candidate {
    key: String,
    #[serde(default)]
    category: String,
    content: String,
    confidence: f32,
}

#[derive(Default, Debug)]
pub struct CuratorReport {
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub rejected: usize,
    pub forgotten: usize,
}

pub async fn analyze(db: &Db, llm: &OllamaClient, message: &str) -> Result<CuratorReport, String> {
    let cleaned = crate::text::truncate_chars(&filter::strip_quoted(message), MAX_ANALYZED_CHARS);
    let forget_requested = filter::is_forget_request(&cleaned);

    let related = store::recall(db, llm, &cleaned, RELATED_MEMORIES).await?;
    let existing: Vec<_> = related
        .iter()
        .map(|m| serde_json::json!({ "key": m.record.key, "content": m.record.content }))
        .collect();

    // JSON-encoding keeps user text clearly separated from the instructions.
    let payload = serde_json::json!({
        "user_message": cleaned,
        "existing_memories": existing,
        "forget_requested": forget_requested,
    });
    let messages = [
        Message::new("system", CURATOR_PROMPT),
        Message::new("user", payload.to_string()),
    ];
    let options = Options {
        temperature: Some(0.0),
        num_predict: Some(400),
        ..llm.base_options()
    };
    let raw = llm
        .chat_complete(ChatParams {
            model: &llm.config().memory_model,
            messages: &messages,
            options,
            json_format: true,
        })
        .await
        .map_err(|e| e.to_string())?;
    let output: CuratorOutput =
        serde_json::from_str(&raw).map_err(|e| format!("curator returned invalid JSON: {e}"))?;

    let mut report = CuratorReport::default();

    if forget_requested {
        for key in output
            .forget
            .iter()
            .filter(|k| related.iter().any(|m| &m.record.key == *k))
        {
            match store::delete_by_key(db, key).await {
                Ok(true) => report.forgotten += 1,
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "failed to delete memory"),
            }
        }
    }

    for candidate in output.memories.into_iter().take(MAX_UPSERTS_PER_MESSAGE) {
        if !candidate.confidence.is_finite()
            || candidate.confidence < MIN_CONFIDENCE
            || filter::contains_secret(&candidate.content)
        {
            report.rejected += 1;
            continue;
        }
        match store::upsert(
            db,
            llm,
            &candidate.key,
            &candidate.category,
            &candidate.content,
            candidate.confidence,
        )
        .await
        {
            Ok(store::UpsertOutcome::Created) => report.created += 1,
            Ok(store::UpsertOutcome::Updated) => report.updated += 1,
            Ok(store::UpsertOutcome::Unchanged) => report.unchanged += 1,
            Err(error) => {
                report.rejected += 1;
                tracing::warn!(%error, "memory candidate rejected");
            }
        }
    }
    Ok(report)
}
