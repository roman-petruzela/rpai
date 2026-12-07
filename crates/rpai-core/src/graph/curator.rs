//! Model-based extraction: turns text (chat, web pages, agent results) into
//! entities, relations and observations, then stores them in the graph.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::json;

use super::{
    redact::redact,
    store::{EntityInput, Knowledge, ObservationInput},
};
use crate::llm::{Message, Options};

const MAX_INPUT_CHARS: usize = 3000;
const MAX_ENTITIES: usize = 8;
const MAX_OBSERVATIONS: usize = 12;
const MAX_RELATIONS: usize = 10;
const MIN_CONFIDENCE: f32 = 0.6;

const PROMPT: &str = r#"You maintain the long-term knowledge graph of a personal assistant.
Read the text and extract durable, useful knowledge as JSON.

Output exactly this JSON shape:
{"entities":[{"name":"...","category":"memory|web|projects|people|tools|shell","aliases":["..."],"description":"one short sentence"}],
 "observations":[{"entity":"entity name","content":"one complete factual sentence","confidence":0.0}],
 "relations":[{"from":"entity name","to":"entity name","kind":"short_verb_phrase"}],
 "forget":["entity name"]}

Categories: people (the user and other people), projects (things being built or planned), tools (software, libraries, services), shell (the user's computers, OS, environment), web (facts learned from web pages), memory (anything else worth keeping).

Rules:
- Only durable facts: preferences, projects, tools, environment, decisions, and facts learned from sources. Skip small talk, one-off questions and guesses.
- Use the exact entity names from "known_entities" when the text refers to them.
- Every observation must name an entity from your "entities" or from "known_entities".
- Write in the language of the text. Keep every sentence under 200 characters.
- Never include passwords, keys, tokens, card numbers or other credentials.
- Do not infer sensitive traits (health, religion, politics, sexuality, ethnicity, finances).
- "forget" only when "forget_requested" is true and the user asked to forget that entity.
- If nothing qualifies, return {"entities":[],"observations":[],"relations":[],"forget":[]}."#;

#[derive(Deserialize, Default, Debug)]
struct Output {
    #[serde(default)]
    entities: Vec<EntityOut>,
    #[serde(default)]
    observations: Vec<ObservationOut>,
    #[serde(default)]
    relations: Vec<RelationOut>,
    #[serde(default)]
    forget: Vec<String>,
}

#[derive(Deserialize, Debug)]
struct EntityOut {
    name: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize, Debug)]
struct ObservationOut {
    entity: String,
    content: String,
    #[serde(default = "default_confidence")]
    confidence: f32,
}

#[derive(Deserialize, Debug)]
struct RelationOut {
    from: String,
    to: String,
    #[serde(default)]
    kind: String,
}

fn default_confidence() -> f32 {
    0.7
}

fn schema() -> serde_json::Value {
    let strings = json!({"type": "array", "items": {"type": "string"}});
    json!({
        "type": "object",
        "properties": {
            "entities": {"type": "array", "items": {"type": "object", "properties": {
                "name": {"type": "string"}, "category": {"type": "string"},
                "aliases": strings, "description": {"type": "string"}},
                "required": ["name", "category"]}},
            "observations": {"type": "array", "items": {"type": "object", "properties": {
                "entity": {"type": "string"}, "content": {"type": "string"},
                "confidence": {"type": "number"}}, "required": ["entity", "content"]}},
            "relations": {"type": "array", "items": {"type": "object", "properties": {
                "from": {"type": "string"}, "to": {"type": "string"}, "kind": {"type": "string"}},
                "required": ["from", "to"]}},
            "forget": strings
        },
        "required": ["entities"]
    })
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct IngestReport {
    pub entities_created: usize,
    pub entities_matched: usize,
    pub observations: usize,
    pub relations: usize,
    pub forgotten: usize,
}

/// Parses model output, tolerating text around the JSON object.
fn parse_output(raw: &str) -> Result<Output, String> {
    let start = raw.find('{').ok_or("no JSON object in output")?;
    let end = raw.rfind('}').ok_or("unterminated JSON object")?;
    if end < start {
        return Err("malformed JSON object".into());
    }
    serde_json::from_str(&raw[start..=end]).map_err(|e| e.to_string())
}

impl Knowledge {
    /// Extracts knowledge from `text` and stores it. `source` is `chat`,
    /// `web`, `task`, ...; `forget_requested` allows deleting named entities.
    pub async fn ingest(
        &self,
        source: &str,
        text: &str,
        url: Option<&str>,
        forget_requested: bool,
    ) -> Result<IngestReport, String> {
        let (clean, _) = redact(text);
        let clean = crate::text::truncate_chars(clean.trim(), MAX_INPUT_CHARS);
        if clean.is_empty() {
            return Ok(IngestReport::default());
        }

        // Names of related entities keep extraction consistent with the graph.
        let known: Vec<String> = self.recall_names(&clean, 8).await.unwrap_or_default();
        let payload = json!({
            "source": source,
            "text": clean,
            "known_entities": known,
            "forget_requested": forget_requested,
        });
        let mut messages = vec![
            Message::new("system", PROMPT),
            Message::new("user", payload.to_string()),
        ];
        let options = Options {
            temperature: Some(0.0),
            num_predict: Some(700),
            ..self.roles.curator.base.clone()
        };

        let mut parsed = None;
        let mut last_error = String::new();
        for attempt in 0..2 {
            let raw = self
                .roles
                .curator
                .complete(&messages, options.clone(), Some(schema()))
                .await
                .map_err(|e| e.to_string())?;
            match parse_output(&raw) {
                Ok(output) => {
                    parsed = Some(output);
                    break;
                }
                Err(error) => {
                    tracing::warn!(attempt, %error, "curator output rejected");
                    messages.push(Message::new("assistant", raw));
                    messages.push(Message::new(
                        "user",
                        format!("That was not valid. Error: {error}. Return only the JSON object."),
                    ));
                    last_error = error;
                }
            }
        }
        let Some(output) = parsed else {
            return Err(format!("curator returned invalid JSON: {last_error}"));
        };
        self.apply(source, url, output, forget_requested).await
    }

    async fn recall_names(&self, text: &str, limit: usize) -> Result<Vec<String>, String> {
        Ok(self
            .recall_quiet(text, limit)
            .await?
            .into_iter()
            .map(|r| r.name)
            .collect())
    }

    async fn apply(
        &self,
        source: &str,
        url: Option<&str>,
        output: Output,
        forget_requested: bool,
    ) -> Result<IngestReport, String> {
        let mut report = IngestReport::default();
        let mut ids: HashMap<String, i64> = HashMap::new();
        let confidence_for = |c: f32| c.clamp(0.0, 1.0);

        for entity in output.entities.into_iter().take(MAX_ENTITIES) {
            let key = entity.name.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            match self
                .upsert_entity(EntityInput {
                    category: entity.category,
                    name: entity.name,
                    aliases: entity.aliases,
                    description: entity.description,
                    confidence: 0.7,
                })
                .await
            {
                Ok(up) => {
                    if up.created {
                        report.entities_created += 1;
                    } else {
                        report.entities_matched += 1;
                    }
                    ids.insert(key, up.id);
                }
                Err(error) => tracing::debug!(%error, "entity rejected"),
            }
        }

        // Resolves an entity mentioned by name, creating a plain one if the
        // model forgot to list it.
        async fn resolve(
            k: &Knowledge,
            ids: &mut HashMap<String, i64>,
            name: &str,
            report: &mut IngestReport,
        ) -> Option<i64> {
            let key = name.trim().to_lowercase();
            if key.is_empty() {
                return None;
            }
            if let Some(id) = ids.get(&key) {
                return Some(*id);
            }
            let up = k
                .upsert_entity(EntityInput {
                    category: "memory".into(),
                    name: name.to_string(),
                    aliases: vec![],
                    description: String::new(),
                    confidence: 0.5,
                })
                .await
                .ok()?;
            if up.created {
                report.entities_created += 1;
            } else {
                report.entities_matched += 1;
            }
            ids.insert(key, up.id);
            Some(up.id)
        }

        for obs in output.observations.into_iter().take(MAX_OBSERVATIONS) {
            if obs.confidence < MIN_CONFIDENCE {
                continue;
            }
            let Some(id) = resolve(self, &mut ids, &obs.entity, &mut report).await else {
                continue;
            };
            let stored = self
                .add_observation(
                    id,
                    ObservationInput {
                        content: obs.content,
                        source: source.to_string(),
                        url: url.map(str::to_string),
                        confidence: confidence_for(obs.confidence),
                    },
                )
                .await;
            if matches!(stored, Ok(true)) {
                report.observations += 1;
            }
        }

        for rel in output.relations.into_iter().take(MAX_RELATIONS) {
            let from = resolve(self, &mut ids, &rel.from, &mut report).await;
            let to = resolve(self, &mut ids, &rel.to, &mut report).await;
            if let (Some(from), Some(to)) = (from, to) {
                if matches!(self.relate(from, to, &rel.kind, source).await, Ok(true)) {
                    report.relations += 1;
                }
            }
        }

        if forget_requested {
            for name in output.forget.iter().take(3) {
                let key = name.trim().to_lowercase();
                let id = match ids.get(&key) {
                    Some(id) => Some(*id),
                    None => self.find_by_name(name).await.ok().flatten(),
                };
                if let Some(id) = id {
                    if matches!(self.forget_entity(id).await, Ok(true)) {
                        report.forgotten += 1;
                    }
                }
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        bus::EventBus,
        config::{Config, Source},
        db::Db,
        llm::{MockProvider, MockReply, Roles},
    };

    fn knowledge(replies: Vec<MockReply>) -> (Knowledge, Arc<MockProvider>) {
        let config = Config::from_source(&Source::default()).expect("config");
        let provider = MockProvider::new(replies);
        let roles = Roles::from_config(provider.clone(), &config.ollama);
        (
            Knowledge::new(Db::open(":memory:").expect("db"), roles, EventBus::new()),
            provider,
        )
    }

    const GOOD: &str = r#"{"entities":[{"name":"rpai","category":"projects","description":"Rust assistant"},
        {"name":"Ollama","category":"tools"}],
      "observations":[{"entity":"rpai","content":"runs on an old Acer laptop","confidence":0.9},
        {"entity":"rpai","content":"vague guess","confidence":0.2}],
      "relations":[{"from":"rpai","to":"Ollama","kind":"uses"}],"forget":[]}"#;

    #[tokio::test]
    async fn ingest_stores_entities_facts_and_relations() {
        let (k, _) = knowledge(vec![MockReply::Text(GOOD.into())]);
        let report = k
            .ingest("chat", "I build rpai on ollama", None, false)
            .await
            .expect("ingest");
        assert_eq!(report.entities_created, 2);
        assert_eq!(report.observations, 1, "low confidence fact is dropped");
        assert_eq!(report.relations, 1);
    }

    #[tokio::test]
    async fn invalid_json_is_retried_once_then_reported() {
        let (k, p) = knowledge(vec![
            MockReply::Text("not json".into()),
            MockReply::Text(GOOD.into()),
        ]);
        let report = k
            .ingest("chat", "text", None, false)
            .await
            .expect("retry succeeds");
        assert_eq!(report.entities_created, 2);
        assert!(p
            .seen
            .lock()
            .expect("lock")
            .iter()
            .any(|m| m.contains("not valid")));

        let (k, _) = knowledge(vec![
            MockReply::Text("nope".into()),
            MockReply::Text("still nope".into()),
        ]);
        assert!(k.ingest("chat", "text", None, false).await.is_err());
    }

    #[tokio::test]
    async fn secrets_are_masked_before_the_model_sees_them() {
        let (k, p) = knowledge(vec![MockReply::Text(r#"{"entities":[]}"#.into())]);
        k.ingest(
            "chat",
            "my password = hunter2222 and I like rust",
            None,
            false,
        )
        .await
        .expect("ingest");
        let seen = p.seen.lock().expect("lock").join(" ");
        assert!(!seen.contains("hunter2222"));
    }

    #[tokio::test]
    async fn forget_only_when_requested() {
        let (k, _) = knowledge(vec![
            MockReply::Text(GOOD.into()),
            MockReply::Text(r#"{"entities":[],"forget":["rpai"]}"#.into()),
            MockReply::Text(r#"{"entities":[],"forget":["rpai"]}"#.into()),
        ]);
        k.ingest("chat", "x", None, false).await.expect("seed");
        let r = k
            .ingest("chat", "forget rpai", None, false)
            .await
            .expect("no flag");
        assert_eq!(r.forgotten, 0);
        let r = k
            .ingest("chat", "forget rpai", None, true)
            .await
            .expect("flag");
        assert_eq!(r.forgotten, 1);
    }
}
