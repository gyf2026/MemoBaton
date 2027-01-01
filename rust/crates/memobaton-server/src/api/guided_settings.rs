use super::{audit_best_effort, json_error, resolve_owner_auth, resolve_owner_principal};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::guided;
use memobaton_core::guided::GuidedSettings;
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub(super) async fn get_admin_guided_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(guided::load_guided_settings(&state.store)).into_response()
}

pub(super) async fn put_admin_guided_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let explicit_delay = input.get("voice_silence_secs").is_some();
    let body = match serde_json::from_value::<GuidedSettings>(input) {
        Ok(body) => body,
        Err(_) => return json_error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_input", "整理设置格式无效", None),
    };
    let result = if explicit_delay {
        guided::save_guided_settings(&state.store, &body)
    } else {
        guided::save_without_voice_delay(&state.store, &body)
    };
    match result {
        Ok(saved) => {
            if explicit_delay {
                state.organizer.set_settle_secs(u64::from(saved.voice_silence_secs));
            }
            state.organizer.refresh_worker();
            audit_best_effort(&state, &principal.name, "guided_settings.update", "guided", "");
            Json(saved).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct WatchlistQuery {
    limit: Option<usize>,
}

pub(super) async fn get_admin_watchlist(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<WatchlistQuery>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    Json(json!({ "items": guided::list_watchlist(&state.store, limit) })).into_response()
}

pub(super) async fn post_admin_watchlist_dismiss(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match guided::dismiss_watchlist_item(&state.store, &id) {
        Ok(dismissed) => {
            audit_best_effort(&state, &principal.name, "watchlist.dismiss", &id, "");
            Json(json!({ "ok": true, "dismissed": dismissed, "id": id })).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None),
    }
}
