//! Auxiliary JSON API: status, history, memory and profile management, plus
//! shared error handling and optional bearer-token authentication.

use axum::{
    extract::{Path, Query, Request, State},
    http::{header::AUTHORIZATION, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use rpai_core::{modules::GovernorState, state::AppState};

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub fn too_large(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, message)
    }
    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
    /// Logs the detailed error and returns a generic message to the client.
    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(%error, "internal error");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error.")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

/// Requires `Authorization: Bearer <RPAI_SERVER_TOKEN>` when a token is set.
pub async fn require_token(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(expected) = state.config.api_token.as_deref() else {
        return next.run(request).await;
    };
    let provided = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .or_else(|| {
            // Browsers cannot set headers on WebSocket upgrades.
            if !request.uri().path().ends_with("/ws") {
                return None;
            }
            request
                .uri()
                .query()
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=")))
        })
        .unwrap_or("");
    if constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
        next.run(request).await
    } else {
        ApiError::new(StatusCode::UNAUTHORIZED, "Missing or invalid API token.").into_response()
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[derive(Serialize)]
pub struct StatusResponse {
    version: &'static str,
    ollama: OllamaStatus,
    model: String,
    memory_model: String,
    embedding_model: String,
    web_search_enabled: bool,
    memory_auto: bool,
    tts_enabled: bool,
    /// `None` when TTS is not configured.
    tts_reachable: Option<bool>,
    active_requests: usize,
    /// Device protection: power level, active restrictions and readings.
    governor: GovernorState,
    modules_enabled: usize,
}

#[derive(Serialize)]
struct OllamaStatus {
    reachable: bool,
    version: Option<String>,
}

pub async fn status(State(state): State<AppState>) -> Json<StatusResponse> {
    let (version, tts_reachable) = tokio::join!(state.llm.version(), crate::tts::reachable(&state));
    let version = match version {
        Ok(version) => Some(version),
        Err(error) => {
            tracing::warn!(%error, "Ollama health check failed");
            None
        }
    };
    let config = &state.config;
    Json(StatusResponse {
        version: env!("CARGO_PKG_VERSION"),
        ollama: OllamaStatus {
            reachable: version.is_some(),
            version,
        },
        model: config.ollama.chat_model.clone(),
        memory_model: config.ollama.memory_model.clone(),
        embedding_model: config.ollama.embedding_model.clone(),
        web_search_enabled: state.modules.is_enabled("search"),
        memory_auto: config.memory.auto_analysis,
        tts_enabled: state.modules.speech().is_some(),
        tts_reachable,
        active_requests: state.scheduler.active_interactive(),
        governor: state.governor.current(),
        modules_enabled: state.modules.list().iter().filter(|m| m.enabled).count(),
    })
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    #[serde(default = "default_session")]
    session_id: String,
    #[serde(default = "default_history_limit")]
    limit: usize,
}

fn default_session() -> String {
    "default".to_string()
}

fn default_history_limit() -> usize {
    50
}

pub async fn history(
    State(state): State<AppState>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Vec<rpai_core::db::HistoryEntry>>, ApiError> {
    state
        .db
        .recent_history(&query.session_id, query.limit.clamp(1, 200))
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

/// Legacy memory list (used by the old web page): entities in the old record shape.
pub async fn list_memories(
    State(state): State<AppState>,
) -> Result<Json<Vec<serde_json::Value>>, ApiError> {
    let rows = state
        .knowledge
        .list_entities(None, 500)
        .await
        .map_err(ApiError::internal)?;
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.id, "key": r.name, "category": r.category,
                    "content": r.description, "confidence": r.confidence,
                    "updated_at": r.updated_at
                })
            })
            .collect(),
    ))
}

pub async fn delete_memory(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    graph_delete_node(State(state), Path(id)).await
}

#[derive(Deserialize)]
pub struct NodeQuery {
    q: Option<String>,
    #[serde(default = "default_node_limit")]
    limit: usize,
}

fn default_node_limit() -> usize {
    200
}

pub async fn graph_nodes(
    State(state): State<AppState>,
    Query(query): Query<NodeQuery>,
) -> Result<Json<Vec<rpai_core::graph::browse::EntityRow>>, ApiError> {
    state
        .knowledge
        .list_entities(
            query.q.filter(|q| !q.trim().is_empty()),
            query.limit.clamp(1, 1000),
        )
        .await
        .map(Json)
        .map_err(ApiError::internal)
}

pub async fn graph_node(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<Json<rpai_core::graph::browse::EntityDetail>, ApiError> {
    match state.knowledge.entity_detail(id).await {
        Ok(Some(detail)) => Ok(Json(detail)),
        Ok(None) => Err(ApiError::not_found("Node not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

#[derive(Deserialize)]
pub struct NodeEdit {
    name: Option<String>,
    description: Option<String>,
}

pub async fn graph_edit_node(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(edit): Json<NodeEdit>,
) -> Result<StatusCode, ApiError> {
    match state
        .knowledge
        .update_entity(id, edit.name, edit.description)
        .await
    {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found("Node not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

pub async fn graph_delete_node(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    match state.knowledge.forget_entity(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found("Node not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

pub async fn graph_delete_observation(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    match state.knowledge.delete_observation(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found("Observation not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

pub async fn graph_delete_relation(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    match state.knowledge.delete_relation(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found("Relation not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

pub async fn get_profile(
    State(state): State<AppState>,
) -> Result<Json<BTreeMap<String, String>>, ApiError> {
    let entries = state.db.load_profile().await.map_err(ApiError::internal)?;
    Ok(Json(entries.into_iter().collect()))
}

#[derive(Deserialize)]
pub struct ProfileValue {
    value: String,
}

fn valid_profile_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

pub async fn put_profile(
    State(state): State<AppState>,
    Path(key): Path<String>,
    Json(body): Json<ProfileValue>,
) -> Result<StatusCode, ApiError> {
    if !valid_profile_key(&key) {
        return Err(ApiError::bad_request(
            "Profile keys use lowercase letters, digits and '_'.",
        ));
    }
    if body.value.trim().is_empty() || body.value.chars().count() > 500 {
        return Err(ApiError::bad_request(
            "Profile value must be 1-500 characters.",
        ));
    }
    state
        .db
        .set_profile_value(&key, &body.value)
        .await
        .map_err(ApiError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_profile(
    State(state): State<AppState>,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    match state.db.delete_profile_value(&key).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found("Profile key not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

#[derive(Deserialize)]
pub struct ProjectNote {
    category: String,
    content: String,
}

pub async fn add_project(
    State(state): State<AppState>,
    Json(note): Json<ProjectNote>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    if note.category.chars().count() > 64 || note.content.chars().count() > 4000 {
        return Err(ApiError::bad_request("Project note is too long."));
    }
    let id = state
        .db
        .save_project(&note.category, &note.content)
        .await
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": id }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_tokens() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }
}

#[derive(Serialize)]
pub struct ModulesResponse {
    modules: Vec<rpai_core::modules::registry::ModuleStatus>,
    /// Manifests that could not be loaded, with the reason.
    problems: Vec<String>,
}

fn modules_response(state: &AppState) -> Json<ModulesResponse> {
    Json(ModulesResponse {
        modules: state.modules.list(),
        problems: state.modules.problems(),
    })
}

pub async fn list_modules(State(state): State<AppState>) -> Json<ModulesResponse> {
    modules_response(&state)
}

pub async fn reload_modules(State(state): State<AppState>) -> Json<ModulesResponse> {
    state.modules.reload().await;
    modules_response(&state)
}

async fn toggle_module(
    state: &AppState,
    name: &str,
    enabled: bool,
) -> Result<StatusCode, ApiError> {
    match state.modules.set_enabled(name, enabled).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(ApiError::not_found("Module not found.")),
        Err(error) => Err(ApiError::internal(error)),
    }
}

pub async fn enable_module(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    toggle_module(&state, &name, true).await
}

pub async fn disable_module(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    toggle_module(&state, &name, false).await
}

pub async fn governor(State(state): State<AppState>) -> Json<GovernorState> {
    Json(state.governor.current())
}
