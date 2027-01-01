use super::{json_error, resolve_owner_auth};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::ops;
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct HealthQuery {
    include_resolved: Option<bool>,
}

pub(super) async fn get_admin_health(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HealthQuery>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let failed_tx = state.store.transcription_failure_count().unwrap_or(0).max(0) as usize;
    let org_err = state
        .organizer
        .status()
        .items
        .into_iter()
        .find(|i| i.status == "failed")
        .and_then(|i| i.error);
    let low_power = state.plugins.is_low_power();
    let db_ok = state
        .store
        .with_conn(|conn| {
            let res: String = conn
                .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
                .unwrap_or_default();
            Ok(res.eq_ignore_ascii_case("ok"))
        })
        .unwrap_or(false);
    if !state.store.read_only {
        let _ = ops::evaluate_health(&state.store, low_power, failed_tx, org_err.as_deref(), db_ok);
    }
    let alerts = ops::list_health_alerts(&state.store, query.include_resolved.unwrap_or(false))
        .unwrap_or_default();
    Json(json!({
        "alerts": alerts,
        "checks": {
            "db_integrity_ok": db_ok,
            "failed_transcriptions": failed_tx,
            "low_power": low_power,
            "organizer_error": org_err,
            "listening": ops::get_listening_status(&state.store).ok(),
        }
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct HealthRespondBody {
    version: i64,
    action: String,
    #[serde(default)]
    snooze_minutes: Option<i64>,
}

pub(super) async fn post_admin_health_respond(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<HealthRespondBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    match ops::respond_health_alert(&state.store, &id, body.version, &body.action, body.snooze_minutes) {
        Ok(alert) => Json(alert).into_response(),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("conflict") {
                json_error(StatusCode::CONFLICT, "conflict", &msg, None)
            } else if msg.contains("not found") {
                json_error(StatusCode::NOT_FOUND, "not_found", &msg, None)
            } else {
                json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None)
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct AuditQuery {
    limit: Option<usize>,
    offset: Option<usize>,
}

pub(super) async fn get_admin_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let offset = query.offset.unwrap_or(0);
    match ops::list_audit_log(&state.store, limit, offset) {
        Ok(items) => Json(json!({ "items": items, "limit": limit, "offset": offset })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}
