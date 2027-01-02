use super::{audit_best_effort, json_error, resolve_owner_auth, resolve_owner_principal};
use crate::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::network;
use memobaton_core::network::NetworkError;
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub(super) async fn get_admin_network_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(network::build_network_status(
        &state.store,
        &state.host_bind,
        state.port,
        // Only editable URLs here. Never persist transient Android listeners
        // when appending a proxy. Core status still reports all live addresses.
        if cfg!(target_os = "android") { &[] } else { &state.advertised_urls },
        state.effective_require_token(),
    ))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct AdvertisedUrlsBody {
    urls: Vec<String>,
}

pub(super) async fn post_admin_network_advertised(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<AdvertisedUrlsBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match network::save_advertised_urls(&state.store, body.urls) {
        Ok(urls) => {
            crate::oauth::prune_remote(&state);
            audit_best_effort(&state, &principal.name, "network.advertised", "urls", "");
            Json(json!({ "ok": true, "advertised_urls": urls })).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct FunnelBody {
    enabled: bool,
    #[serde(default)]
    public_access_consent: bool,
}

pub(super) async fn post_admin_network_funnel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<FunnelBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let state_for_task = Arc::clone(&state);
    let res = tokio::task::spawn_blocking(move || {
        network::set_tailscale_funnel(
            state_for_task.port,
            body.enabled,
            body.public_access_consent,
            state_for_task.effective_require_token(),
        )
    })
    .await;
    match res {
        Ok(Ok(outcome)) => {
            audit_best_effort(
                &state,
                &principal.name,
                if outcome.enabled {
                    "network.funnel.enable"
                } else {
                    "network.funnel.disable"
                },
                "tailscale",
                outcome.funnel_url.as_deref().unwrap_or(""),
            );
            Json(outcome).into_response()
        }
        Ok(Err(err)) => {
            let status = match err {
                NetworkError::ConsentRequired(_) => StatusCode::FORBIDDEN,
                NetworkError::TokenRequired(_) => StatusCode::CONFLICT,
                NetworkError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
                NetworkError::CommandFailed(_) => StatusCode::BAD_GATEWAY,
            };
            (status, Json(network::network_error_json(&err))).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct LanAccessBody {
    enabled: bool,
}

pub(super) async fn post_admin_network_lan_access(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LanAccessBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if state.desktop_control_url.is_none() || state.desktop_control_token_file.is_none() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "unsupported_host",
            "当前运行方式不支持一键切换局域网监听，请在启动参数或 Docker Compose 中配置",
            None,
        );
    }
    let payload = json!({ "enabled": body.enabled });
    match super::updates::call_desktop_control_json(
        &state,
        reqwest::Method::POST,
        "/control/lan-access",
        Some(&payload),
    )
    .await
    {
        Ok(res) => {
            if body.enabled {
                let mut urls = state.effective_advertised_urls();
                let mut changed = false;
                for ip in network::detect_lan_ipv4s() {
                    let cand = format!("http://{ip}:{}", state.port);
                    if !urls.contains(&cand) {
                        urls.push(cand);
                        changed = true;
                    }
                }
                if changed {
                    let _ = network::save_advertised_urls(&state.store, urls);
                }
            }
            audit_best_effort(
                &state,
                &principal.name,
                if body.enabled {
                    "network.lan.enable"
                } else {
                    "network.lan.disable"
                },
                "desktop",
                "",
            );
            Json(res).into_response()
        }
        Err(err) => json_error(StatusCode::BAD_GATEWAY, "lan_toggle_failed", &err, None),
    }
}
