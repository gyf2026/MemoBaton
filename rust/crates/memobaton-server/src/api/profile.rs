//! HTTP endpoints for the 4th Agent permission category: Memory Profile (`profile:read` / `profile:write`).

use super::{
    audit_best_effort, json_error, require_admin_header_only, resolve_actor_principal,
    resolve_owner_principal, resolve_read_auth,
};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::profile::{self, ProfileError, UpsertProfileFactInput};
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct ProfileQuery {
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    agent: Option<String>,
}

fn map_profile_error(err: ProfileError) -> Response {
    match err {
        ProfileError::Invalid(msg) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None)
        }
        ProfileError::Forbidden(msg) => {
            json_error(StatusCode::FORBIDDEN, "permission_denied", &msg, None)
        }
        ProfileError::NotFound => {
            json_error(StatusCode::NOT_FOUND, "not_found", "画像条目不存在", None)
        }
        ProfileError::Store(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        ProfileError::Store(e) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None)
        }
    }
}

pub(super) async fn get_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ProfileQuery>,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Some(p) = principal.as_ref() {
        if !p.can_read_profile() {
            return json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "需要 profile:read 或 owner 权限",
                None,
            );
        }
    }
    let filter = query
        .source
        .as_deref()
        .or(query.agent.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match profile::get_profile_view(&state.store, filter) {
        Ok(view) => Json(view).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn post_profile_fact(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpsertProfileFactInput>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_write_profile() {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "需要 profile:write 或 owner 权限",
            None,
        );
    }
    if principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    let (source, label, is_owner) = profile::actor_source(Some(&principal));
    match profile::upsert_profile_fact(&state.store, &source, &label, body, is_owner) {
        Ok(fact) => {
            audit_best_effort(
                &state,
                &principal.name,
                "profile_fact.upsert",
                &fact.id.to_string(),
                &format!("{}:{}", fact.category, fact.fact_key),
            );
            Json(fact).into_response()
        }
        Err(err) => map_profile_error(err),
    }
}

pub(super) async fn delete_profile_fact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    match profile::delete_profile_fact(&state.store, id, Some(&principal)) {
        Ok(true) => {
            state.center_wake.notify_one();
            audit_best_effort(
                &state,
                &principal.name,
                "profile_fact.delete",
                &id.to_string(),
                "",
            );
            Json(json!({ "ok": true, "id": id })).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "not_found", "画像条目不存在", None),
        Err(err) => map_profile_error(err),
    }
}

pub(super) async fn post_admin_profile_synthesize(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let provider = match state.organizer.resolve_provider() {
        Ok(p) => p,
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "llm_not_configured",
                "未配置语言模型，当前仍可按来源直接查询原始画像事实",
                None,
            );
        }
    };
    match profile::synthesize_profile(&state.store, provider.as_ref(), true).await {
        Ok(synthesized) => {
            audit_best_effort(&state, &principal.name, "profile.synthesize", "", "");
            Json(json!({ "ok": true, "synthesized": synthesized })).into_response()
        }
        Err(msg) => json_error(StatusCode::BAD_GATEWAY, "synthesize_failed", &msg, None),
    }
}
