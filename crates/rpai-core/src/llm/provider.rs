//! Provider abstraction: any chat/embedding backend behind one trait, plus
//! per-role routing (chat, agent, curator, embeddings).

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use futures_util::StreamExt;

use super::{
    ChatParams, ChatStream, LlmError, Message, OllamaClient, OllamaMetrics, Options, StreamEvent,
    ToolSpec,
};

/// A chat and embedding backend.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    async fn chat_stream(&self, params: ChatParams<'_>) -> Result<ChatStream, LlmError>;
    async fn embed(&self, model: &str, input: &str) -> Result<Vec<f32>, LlmError>;
    /// Version string when the backend is reachable.
    async fn version(&self) -> Result<String, LlmError>;
}

#[async_trait]
impl LlmProvider for OllamaClient {
    fn name(&self) -> &str {
        "ollama"
    }

    async fn chat_stream(&self, params: ChatParams<'_>) -> Result<ChatStream, LlmError> {
        OllamaClient::chat_stream(self, params).await
    }

    async fn embed(&self, model: &str, input: &str) -> Result<Vec<f32>, LlmError> {
        OllamaClient::embed(self, model, input).await
    }

    async fn version(&self) -> Result<String, LlmError> {
        OllamaClient::version(self).await
    }
}

/// One scripted reply of the [`MockProvider`].
#[derive(Clone, Debug)]
pub enum MockReply {
    Text(String),
    ToolCall {
        name: String,
        arguments: serde_json::Value,
    },
    Error(String),
}

/// Deterministic provider for tests: replays queued replies, embeds text
/// into a small hashed bag-of-words vector.
#[derive(Default)]
pub struct MockProvider {
    replies: Mutex<VecDeque<MockReply>>,
    /// Every request's last user message, for assertions.
    pub seen: Mutex<Vec<String>>,
}

impl MockProvider {
    pub fn new(replies: impl IntoIterator<Item = MockReply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            seen: Mutex::default(),
        })
    }

    pub fn push(&self, reply: MockReply) {
        if let Ok(mut q) = self.replies.lock() {
            q.push_back(reply);
        }
    }

    /// Hashed bag-of-words embedding (dimension 256), L2-normalised.
    pub fn embed_text(input: &str) -> Vec<f32> {
        let mut v = [0.0f32; 256];
        for word in input.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
            if word.is_empty() {
                continue;
            }
            let mut h: u32 = 2166136261;
            for b in word.bytes() {
                h = (h ^ u32::from(b)).wrapping_mul(16777619);
            }
            v[(h % 256) as usize] += 1.0;
        }
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        v.iter().map(|x| x / norm).collect()
    }
}

#[async_trait]
impl LlmProvider for MockProvider {
    fn name(&self) -> &str {
        "mock"
    }

    async fn chat_stream(&self, params: ChatParams<'_>) -> Result<ChatStream, LlmError> {
        if let (Ok(mut seen), Some(last)) = (self.seen.lock(), params.messages.last()) {
            seen.push(last.content.clone());
        }
        let reply = self
            .replies
            .lock()
            .ok()
            .and_then(|mut q| q.pop_front())
            .unwrap_or_else(|| MockReply::Text("ok".into()));
        let events: Vec<Result<StreamEvent, LlmError>> = match reply {
            MockReply::Text(text) => {
                let mut events: Vec<_> = text
                    .split_inclusive(' ')
                    .map(|t| Ok(StreamEvent::Token(t.to_string())))
                    .collect();
                events.push(Ok(StreamEvent::Done(OllamaMetrics::default())));
                events
            }
            MockReply::ToolCall { name, arguments } => vec![
                Ok(StreamEvent::ToolCall(super::ToolCall {
                    function: super::ToolFunction { name, arguments },
                })),
                Ok(StreamEvent::Done(OllamaMetrics::default())),
            ],
            MockReply::Error(message) => vec![Err(LlmError::Model(message))],
        };
        Ok(ChatStream::from_events(
            futures_util::stream::iter(events).boxed(),
        ))
    }

    async fn embed(&self, _model: &str, input: &str) -> Result<Vec<f32>, LlmError> {
        Ok(Self::embed_text(input))
    }

    async fn version(&self) -> Result<String, LlmError> {
        Ok("mock".into())
    }
}

/// A provider with the model and base options to use for one role.
#[derive(Clone)]
pub struct Role {
    pub provider: Arc<dyn LlmProvider>,
    pub model: String,
    pub base: Options,
}

impl Role {
    pub async fn stream(
        &self,
        messages: &[Message],
        options: Options,
        tools: &[ToolSpec],
    ) -> Result<ChatStream, LlmError> {
        self.provider
            .chat_stream(ChatParams {
                model: &self.model,
                messages,
                options,
                json_format: false,
                schema: None,
                tools,
            })
            .await
    }

    /// Runs a request to completion; `schema` requests structured JSON output.
    pub async fn complete(
        &self,
        messages: &[Message],
        options: Options,
        schema: Option<serde_json::Value>,
    ) -> Result<String, LlmError> {
        let mut stream = self
            .provider
            .chat_stream(ChatParams {
                model: &self.model,
                messages,
                options,
                json_format: schema.is_none(),
                schema,
                tools: &[],
            })
            .await?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event? {
                StreamEvent::Token(token) => text.push_str(&token),
                StreamEvent::ToolCall(_) => {}
                StreamEvent::Done(_) => return Ok(text),
            }
        }
        Err(LlmError::Incomplete)
    }

    pub async fn embed(&self, input: &str) -> Result<Vec<f32>, LlmError> {
        self.provider.embed(&self.model, input).await
    }
}

/// Model routing by role. Each role may use a different model or provider.
#[derive(Clone)]
pub struct Roles {
    pub chat: Role,
    pub agent: Role,
    pub curator: Role,
    pub embeddings: Role,
}

impl Roles {
    /// All roles on one provider, with models from the configuration.
    pub fn from_config(
        provider: Arc<dyn LlmProvider>,
        config: &crate::config::OllamaConfig,
    ) -> Self {
        let base = Options {
            num_ctx: config.num_ctx,
            num_thread: config.num_thread,
            ..Options::default()
        };
        let role = |model: &str| Role {
            provider: provider.clone(),
            model: model.to_string(),
            base: base.clone(),
        };
        Self {
            chat: role(&config.chat_model),
            agent: role(&config.agent_model),
            curator: role(&config.memory_model),
            embeddings: role(&config.embedding_model),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mock_streams_text_and_embeds() {
        let mock = MockProvider::new([MockReply::Text("hello big world".into())]);
        let roles = Roles::from_config(
            mock,
            &crate::config::Config::from_source(&crate::config::Source::default())
                .expect("config")
                .ollama,
        );
        let text = roles
            .chat
            .complete(&[Message::new("user", "hi")], Options::default(), None)
            .await
            .expect("text");
        assert_eq!(text, "hello big world");
        let a = roles
            .embeddings
            .embed("rust axum server")
            .await
            .expect("embed");
        let b = roles
            .embeddings
            .embed("rust axum server")
            .await
            .expect("embed");
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn mock_tool_call_and_error() {
        let mock = MockProvider::new([
            MockReply::ToolCall {
                name: "fs.read".into(),
                arguments: serde_json::json!({"path": "a"}),
            },
            MockReply::Error("boom".into()),
        ]);
        let params = |m: &'static [Message]| ChatParams {
            model: "m",
            messages: m,
            options: Options::default(),
            json_format: false,
            schema: None,
            tools: &[],
        };
        let mut stream = mock.chat_stream(params(&[])).await.expect("stream");
        assert!(matches!(
            stream.next().await,
            Some(Ok(StreamEvent::ToolCall(_)))
        ));
        let mut stream = mock.chat_stream(params(&[])).await.expect("stream");
        assert!(matches!(stream.next().await, Some(Err(LlmError::Model(_)))));
    }
}
