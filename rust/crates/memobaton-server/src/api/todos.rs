use super::{
    deserialize_double_option, has_auth_header, map_handoff_error, require_admin_header_only,
    resolve_actor_principal,
};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::store::generate_uuid_v4;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Todos (shared state with project progress)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub(super) struct TodosQuery {
    project_id: Option<String>,
    status: Option<String>,
}

pub(super) async fn review_todo_suggestion(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = require_admin_header_only(&headers) { return resp; }
    match state.store.handoff(&principal,"review_voice_todo",&body) {
        Ok(val) => Json(val).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn get_todos(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<TodosQuery>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let mut args = json!({
        "status": query.status.as_deref().unwrap_or("all"),
    });
    if let Some(pid) = query.project_id.as_deref().filter(|s| !s.is_empty()) {
        args["project_id"] = json!(pid);
    }
    match state.store.handoff(&principal, "list_todos", &args) {
        Ok(val) => Json(val).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTodoBody {
    title: String,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    due: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    material_id: Option<String>,
}

pub(super) async fn post_todos(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateTodoBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    let mut args = json!({
        "title": body.title,
        "message_id": body.message_id.unwrap_or_else(generate_uuid_v4),
    });
    if let Some(pid) = body.project_id.filter(|s| !s.is_empty()) {
        args["project_id"] = json!(pid);
    }
    if let Some(due) = body.due.filter(|s| !s.is_empty()) {
        args["due"] = json!(due);
    }
    if let Some(notes) = body.notes {
        args["notes"] = json!(notes);
    }
    if let Some(mid) = body.material_id.filter(|s| !s.is_empty()) {
        args["material_id"] = json!(mid);
    }
    match state.store.handoff(&principal, "create_todo", &args) {
        Ok(val) => Json(val).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateTodoBody {
    #[serde(default)]
    status: Option<String>,
    version: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    due: Option<Option<String>>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    material_id: Option<String>,
}

pub(super) async fn patch_todo(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<UpdateTodoBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    let mut args = json!({
        "id": id,
        "version": body.version,
        "message_id": body.message_id.unwrap_or_else(generate_uuid_v4),
    });
    if let Some(status) = body.status {
        args["status"] = json!(status);
    }
    if let Some(title) = body.title {
        args["title"] = json!(title);
    }
    if let Some(due) = body.due {
        args["due"] = match due {
            Some(s) => json!(s),
            None => Value::Null,
        };
    }
    if let Some(pid) = body.project_id.filter(|s| !s.is_empty()) {
        args["project_id"] = json!(pid);
    }
    if let Some(notes) = body.notes {
        args["notes"] = json!(notes);
    }
    if let Some(mid) = body.material_id.filter(|s| !s.is_empty()) {
        args["material_id"] = json!(mid);
    }
    match state.store.handoff(&principal, "update_todo", &args) {
        Ok(val) => Json(val).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn get_sources(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = super::resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    source_response(&state)
}

fn source_response(state: &AppState) -> Response {
    match state.store.todo_sources() {
        Ok(value) => Json(value).into_response(),
        Err(e) => super::json_error(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TodoSource {
    Agent,
    Voice,
}

#[derive(Deserialize)]
pub(super) struct SourceChange {
    source: TodoSource,
    enabled: bool,
}

pub(super) async fn put_source(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<SourceChange>,
) -> Response {
    let principal = match super::resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let key = match body.source {
        TodoSource::Agent => memobaton_core::store::KV_TODO_AGENT,
        TodoSource::Voice => memobaton_core::store::KV_TODO_VOICE,
    };
    let value = body.enabled.to_string();
    if let Err(e) = state.store.set_kv(key, &value) {
        return super::json_error(axum::http::StatusCode::CONFLICT, "write_failed", &e.to_string(), None);
    }
    super::audit_best_effort(&state, &principal.name, "todo_sources.update", key, &value);
    source_response(&state)
}
