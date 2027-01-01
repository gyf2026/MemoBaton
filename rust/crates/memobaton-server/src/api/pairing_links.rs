use super::{audit_best_effort, get_header_compat, json_error, resolve_owner_auth};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::pairing;
use memobaton_core::pairing::{
    ClaimPairingRequest, CreatePairingRequest, PairingError, PairingPurpose,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// P1 Cross-device one-time pairing links (`#pair=<secret>`)
// ---------------------------------------------------------------------------

const PAIR_SECRET_HEADER: &str = "x-memobaton-pair-secret";
const LEGACY_PAIR_SECRET_HEADER: &str = "x-memophin-pair-secret";

fn with_no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    resp
}

fn infer_base_url(state: &AppState, headers: &HeaderMap) -> Option<String> {
    if let Some(first) = state.effective_advertised_urls().first() {
        let trimmed = first.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(host) = headers.get("host").and_then(|v| v.to_str().ok()) {
        let clean = host.trim();
        if !clean.is_empty() && !clean.contains('@') && !clean.chars().any(char::is_control) {
            let scheme = if state.external_access { "https" } else { "http" };
            return Some(format!("{scheme}://{clean}"));
        }
    }
    None
}

fn pairing_error_response(err: PairingError) -> Response {
    let (status, code) = match &err {
        PairingError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
        PairingError::ForbiddenScope(_) => (StatusCode::FORBIDDEN, "forbidden_scope"),
        PairingError::NotFound => (StatusCode::NOT_FOUND, "pairing_not_found"),
        PairingError::AlreadyClaimed => (StatusCode::CONFLICT, "pairing_already_claimed"),
        PairingError::Expired => (StatusCode::GONE, "pairing_expired"),
        PairingError::Cancelled => (StatusCode::GONE, "pairing_cancelled"),
        PairingError::PurposeMismatch { .. } => (StatusCode::CONFLICT, "pairing_purpose_mismatch"),
        PairingError::InstanceMismatch => (StatusCode::CONFLICT, "instance_mismatch"),
        PairingError::ReadOnly => (StatusCode::CONFLICT, "read_only_db"),
        PairingError::Store(_) => (StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    with_no_store(json_error(status, code, &err.to_string(), None))
}

#[derive(Debug, Deserialize)]
pub(super) struct CreatePairingLinkBody {
    purpose: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default)]
    allowed_sources: Option<Vec<String>>,
    #[serde(default)]
    ttl_secs: Option<i64>,
    #[serde(default)]
    base_url: Option<String>,
}

pub(super) async fn post_admin_pairing_links(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreatePairingLinkBody>,
) -> Response {
    let issuer = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let actor = issuer.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| "owner".to_string());
    let Some(purpose) = PairingPurpose::parse(&body.purpose) else {
        return with_no_store(json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "无效的配对用途 purpose（支持 device_record | mobile_client | desktop_recorder）",
            None,
        ));
    };
    if purpose == PairingPurpose::RemoteSync {
        return with_no_store(json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "已取消 remote_sync 配对用途，设备接入仅支持本人全权客户端或仅上传录音设备",
            None,
        ));
    }
    let base_url = body
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| infer_base_url(&state, &headers));
    let base_url = if purpose == PairingPurpose::MobileClient {
        match base_url.as_deref().map(pairing::mobile_entry_url).transpose() {
            Ok(url) => url,
            Err(err) => return pairing_error_response(err),
        }
    } else {
        base_url
    };
    let req = CreatePairingRequest {
        purpose,
        name: body.name,
        display_name: body.display_name,
        scopes: body.scopes,
        allowed_sources: body.allowed_sources,
        ttl_secs: body.ttl_secs,
        base_url,
    };
    let result = if purpose == PairingPurpose::MobileClient {
        let Some(owner) = issuer else {
            return with_no_store(json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "签发本人客户端设备链接需要所有者令牌",
                None,
            ));
        };
        pairing::create_mobile_management_link(&state.store, req, &owner)
    } else {
        pairing::create_pairing_link(&state.store, req)
    };
    match result {
        Ok(created) => {
            // Never log the pairing secret or full URL containing `#pair=`.
            audit_best_effort(
                &state,
                &actor,
                "pairing.create",
                &created.id,
                &format!("purpose={}", created.purpose.as_str()),
            );
            with_no_store(Json(created).into_response())
        }
        Err(err) => pairing_error_response(err),
    }
}

pub(super) async fn get_admin_pairing_links(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50);
    match pairing::list_pairing_links(&state.store, limit) {
        Ok(items) => with_no_store(Json(json!({ "items": items })).into_response()),
        Err(err) => pairing_error_response(err),
    }
}

pub(super) async fn delete_admin_pairing_link(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".to_string()),
        Err(resp) => return resp,
    };
    match pairing::cancel_pairing_link(&state.store, &id) {
        Ok(true) => {
            audit_best_effort(&state, &actor, "pairing.cancel", &id, "");
            with_no_store(Json(json!({ "ok": true, "id": id, "cancelled": true })).into_response())
        }
        Ok(false) => with_no_store(json_error(
            StatusCode::NOT_FOUND,
            "pairing_not_found",
            "未找到可取消的配对链接",
            None,
        )),
        Err(err) => pairing_error_response(err),
    }
}

pub(super) async fn get_pair_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let secret = get_header_compat(&headers, PAIR_SECRET_HEADER, LEGACY_PAIR_SECRET_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    match pairing::preview_pairing_link(&state.store, secret) {
        Ok(preview) => with_no_store(Json(preview).into_response()),
        Err(err) => pairing_error_response(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ClaimPairingBody {
    secret: String,
    #[serde(default)]
    expected_purpose: Option<String>,
    #[serde(default)]
    expected_instance_id: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
}

pub(super) async fn post_pair_claim(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ClaimPairingBody>,
) -> Response {
    let expected_purpose = match body.expected_purpose.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => match PairingPurpose::parse(raw) {
            Some(p) => Some(p),
            None => {
                return with_no_store(json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "expected_purpose 无效",
                    None,
                ))
            }
        },
    };
    let req = ClaimPairingRequest {
        secret: body.secret,
        expected_purpose,
        expected_instance_id: body.expected_instance_id,
        device_name: body.device_name,
    };
    match pairing::claim_pairing_link(&state.store, req) {
        Ok(claimed) => {
            // Never log the pairing secret or minted bearer token.
            audit_best_effort(
                &state,
                &claimed.token_name,
                "pairing.claim",
                &claimed.link_id,
                &format!("purpose={}", claimed.purpose),
            );
            with_no_store(Json(claimed).into_response())
        }
        Err(err) => pairing_error_response(err),
    }
}
