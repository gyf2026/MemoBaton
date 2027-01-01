use super::{extract_bearer, json_error, resolve_owner_principal};
use crate::AppState;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

fn ensure_direct_loopback(req_connect: Option<&ConnectInfo<std::net::SocketAddr>>, headers: &HeaderMap) -> Result<(), Response> {
    if ["forwarded", "x-forwarded-for", "x-real-ip", "x-forwarded-host"]
        .iter()
        .any(|k| headers.contains_key(*k))
    {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "loopback_required",
            "控制台启动票据仅限本机直连使用",
            None,
        ));
    }
    if let Some(ci) = req_connect {
        if !ci.0.ip().is_loopback() {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "loopback_required",
                "控制台启动票据仅限本机回环地址使用",
                None,
            ));
        }
    }
    Ok(())
}

pub(super) async fn post_admin_console_launch_ticket(
    State(state): State<Arc<AppState>>,
    connect: Option<axum::extract::Extension<ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = ensure_direct_loopback(connect.as_ref().map(|e| &e.0), &headers) {
        return resp;
    }
    if let Err(resp) = resolve_owner_principal(&state, &headers, true) {
        return resp;
    }
    let Some(raw_token) = extract_bearer(&headers) else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要 owner 访问令牌签发启动票据",
            None,
        );
    };
    let ticket = state.console_tickets.issue(raw_token);
    let mut resp = Json(json!({
        "ticket": ticket,
        "expires_in_secs": 60,
    }))
    .into_response();
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}

#[derive(Debug, Deserialize)]
pub(super) struct ConsoleLaunchBody {
    ticket: String,
}

pub(super) async fn post_auth_console_launch(
    State(state): State<Arc<AppState>>,
    connect: Option<axum::extract::Extension<ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    Json(body): Json<ConsoleLaunchBody>,
) -> Response {
    if let Err(resp) = ensure_direct_loopback(connect.as_ref().map(|e| &e.0), &headers) {
        return resp;
    }
    let Some(token) = state.console_tickets.consume(&body.ticket) else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_or_expired_ticket",
            "控制台启动票据无效、已过期或已使用",
            None,
        );
    };
    let mut resp = Json(json!({ "token": token })).into_response();
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}

/// Issue a short-lived single-use launch ticket for an authenticated remote desktop client.
/// Reuses `state.console_tickets` so the raw owner token is never placed in browser URLs.
pub(super) async fn post_admin_remote_console_ticket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_principal(&state, &headers, true) {
        return resp;
    }
    let Some(raw_token) = extract_bearer(&headers) else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要 owner 访问令牌签发远程启动票据",
            None,
        );
    };
    let ticket = state.console_tickets.issue(raw_token);
    let mut resp = Json(json!({
        "ticket": ticket,
        "expires_in_secs": 60,
    }))
    .into_response();
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}

/// Redeem a single-use remote console launch ticket over HTTPS.
pub(super) async fn post_auth_remote_console_launch(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ConsoleLaunchBody>,
) -> Response {
    let Some(token) = state.console_tickets.consume(&body.ticket) else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_or_expired_ticket",
            "启动票据无效、已过期或已使用",
            None,
        );
    };
    let mut resp = Json(json!({ "token": token })).into_response();
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}
