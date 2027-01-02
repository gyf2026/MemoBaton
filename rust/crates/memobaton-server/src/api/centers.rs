//! Stage 1A multi-center HTTP API and wakeable background exchange worker.
//!
//! Single-center installations remain completely idle (zero timers, zero outbound HTTP calls).
//! All peer-to-peer endpoints authenticate via invite-bound HMAC/AEAD + Ed25519 signatures.

use super::{audit_best_effort, hub_name, json_error, resolve_owner_auth, updates::call_desktop_control_json};
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::centers::{
    self, CenterError, CenterInvitePreviewRequest, CenterInvitePreviewResponse,
    CenterMemberRecord, EncryptedClaimRequest, EncryptedClaimResponse, ExchangeEnvelope,
};
use memobaton_core::network;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

const RECEIPT_TTL: Duration = Duration::from_secs(300);
const MAX_RECEIPTS: usize = 32;
const BACKOFF_SECS: &[u64] = &[5, 15, 30, 60, 120, 300];
const DEFAULT_IDLE_POLL_SECS: u64 = 30;
const INSTANCE_HEADER: &str = "x-memobaton-instance-id";

fn with_no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    resp
}

fn center_err_resp(err: CenterError) -> Response {
    let (status, code) = match &err {
        CenterError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "invalid_input"),
        CenterError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        CenterError::AlreadyClaimed => (StatusCode::CONFLICT, "invite_already_claimed"),
        CenterError::Expired => (StatusCode::GONE, "invite_expired"),
        CenterError::Cancelled => (StatusCode::GONE, "invite_cancelled"),
        CenterError::SelfJoin => (StatusCode::CONFLICT, "self_join"),
        CenterError::DuplicateMember => (StatusCode::CONFLICT, "duplicate_member"),
        CenterError::AuthFailed(_) => (StatusCode::UNAUTHORIZED, "center_auth_failed"),
        CenterError::CryptoFailed(_) => (StatusCode::BAD_REQUEST, "center_crypto_failed"),
        CenterError::MemberRemoved => (StatusCode::FORBIDDEN, "member_removed"),
        CenterError::TokenRevoked => (StatusCode::UNAUTHORIZED, "token_revoked"),
        CenterError::ProtocolMismatch(_) => (StatusCode::CONFLICT, "protocol_mismatch"),
        CenterError::DetachedBackupCopy => (StatusCode::CONFLICT, "detached_backup_copy"),
        CenterError::ReadOnly => (StatusCode::CONFLICT, "read_only_db"),
        CenterError::Store(_) => (StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    with_no_store(json_error(status, code, &err.to_string(), None))
}

fn allow_loopback() -> bool {
    std::env::var("MEMOBATON_CENTERS_ALLOW_LOOPBACK")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

fn idle_poll_interval() -> Duration {
    let secs = std::env::var("MEMOBATON_CENTER_POLL_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| *s >= 1 && *s <= 3600)
        .unwrap_or(DEFAULT_IDLE_POLL_SECS);
    Duration::from_secs(secs)
}

fn local_display_name(state: &AppState) -> String {
    hub_name(state).unwrap_or_else(|| "MemoBaton".to_string())
}

fn local_reachable_addresses(state: &AppState) -> Vec<String> {
    let mut urls = state.effective_advertised_urls();
    if allow_loopback() && state.port > 0 {
        let lo = format!("http://127.0.0.1:{}", state.port);
        if !urls.contains(&lo) {
            urls.push(lo);
        }
    }
    centers::clean_addresses(urls)
}

pub(crate) fn local_public_urls(state: &AppState) -> Vec<String> {
    let mut out = Vec::new();
    let net = network::build_network_status(
        &state.store,
        &state.host_bind,
        state.port,
        if cfg!(target_os = "android") { &[] } else { &state.advertised_urls },
        state.effective_require_token(),
    );
    if net.tailscale.funnel_enabled {
        for u in net.tailscale.funnel_urls {
            let trimmed = u.trim().trim_end_matches('/').to_string();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
            }
        }
    }
    for u in state.effective_advertised_urls() {
        if let Ok(parsed) = reqwest::Url::parse(&u) {
            let host = parsed.host_str().unwrap_or("");
            if parsed.scheme() == "https" && !host.ends_with(".ts.net") {
                let clean = u.trim().trim_end_matches('/').to_string();
                if !out.contains(&clean) {
                    out.push(clean);
                }
            }
        }
    }
    centers::clean_addresses(out)
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("创建网络客户端失败: {e}"))
}

pub(crate) fn bump_center_state(state: &AppState, summary: &str) {
    if let Ok(true) = centers::bump_local_state_if_joined(&state.store, summary) {
        state.center_wake.notify_one();
    }
}

fn infer_invite_base_url(state: &AppState, headers: &HeaderMap) -> Option<String> {
    if let Some(first) = state.effective_advertised_urls().first() {
        let trimmed = first.trim().trim_end_matches('/');
        if network::backend_url(trimmed).is_some() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(host) = headers.get("host").and_then(|v| v.to_str().ok()) {
        let clean = host.trim();
        let scheme = if state.external_access { "https" } else { "http" };
        let cand = format!("{scheme}://{clean}");
        if network::backend_url(&cand).is_some() {
            return Some(cand);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Peer-to-peer endpoints (authenticated by invite MAC / AEAD + Ed25519)
// ---------------------------------------------------------------------------

pub(super) async fn post_center_invite_preview(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CenterInvitePreviewRequest>,
) -> Response {
    match centers::handle_invite_preview(&state.store, &body) {
        Ok(resp) => with_no_store(Json(resp).into_response()),
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn post_center_invite_claim(
    State(state): State<Arc<AppState>>,
    Json(body): Json<EncryptedClaimRequest>,
) -> Response {
    let display_name = local_display_name(&state);
    let addrs = local_reachable_addresses(&state);
    let req_key = (
        body.invite_id.trim().to_string(),
        body.claim_nonce.trim().to_string(),
        memobaton_core::store::hash_token(&format!("{}|{}", body.ciphertext.trim(), body.signature.trim())),
    );
    match centers::handle_invite_claim(&state.store, &body, &display_name, addrs) {
        Ok(outcome) => {
            // Cache encrypted reply briefly keyed by exact request digest so only an exact
            // retransmission recovers the original encrypted receipt without minting another identity.
            let mut receipts = state.center_claim_receipts.lock().await;
            let now = Instant::now();
            receipts.retain(|_, (_, exp)| *exp > now);
            if receipts.len() >= MAX_RECEIPTS {
                if let Some(oldest) = receipts
                    .iter()
                    .min_by_key(|(_, (_, exp))| *exp)
                    .map(|(k, _)| k.clone())
                {
                    receipts.remove(&oldest);
                }
            }
            receipts.insert(req_key, (outcome.response.clone(), now + RECEIPT_TTL));
            drop(receipts);
            state.center_wake.notify_one();
            with_no_store(Json(outcome.response).into_response())
        }
        Err(CenterError::AlreadyClaimed) => {
            let receipts = state.center_claim_receipts.lock().await;
            let now = Instant::now();
            if let Some((resp, exp)) = receipts.get(&req_key) {
                if *exp > now {
                    return with_no_store(Json(resp.clone()).into_response());
                }
            }
            center_err_resp(CenterError::AlreadyClaimed)
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn post_center_exchange(
    State(state): State<Arc<AppState>>,
    Json(body): Json<ExchangeEnvelope>,
) -> Response {
    let display_name = local_display_name(&state);
    let addrs = local_reachable_addresses(&state);
    let pub_urls = local_public_urls(&state);
    let cap_status = current_capture_status(&state).await;
    match centers::handle_exchange_request_with_meta(&state.store, &body, &display_name, addrs, pub_urls, Some(cap_status)) {
        Ok(resp) => with_no_store(Json(resp).into_response()),
        Err(err) => center_err_resp(err),
    }
}

// ---------------------------------------------------------------------------
// Owner-only admin endpoints
// ---------------------------------------------------------------------------

pub(super) async fn get_admin_centers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let group = centers::get_group(&state.store).unwrap_or(None);
    let detached = centers::is_detached_backup_copy(&state.store);
    let members = centers::list_members(&state.store).unwrap_or_default();
    let invites = centers::list_invites(&state.store, 20).unwrap_or_default();
    let desktop_managed = state.desktop_control_url.is_some() && state.desktop_control_token_file.is_some();
    let (lan_enabled, desktop_setup_completed) = if desktop_managed {
        match call_desktop_control_json(&state, reqwest::Method::GET, "/control/status", None).await {
            Ok(v) => (
                v.get("local_server_lan_enabled").and_then(serde_json::Value::as_bool).unwrap_or(false),
                v.get("setup_completed").and_then(serde_json::Value::as_bool).unwrap_or(true),
            ),
            Err(_) => (false, true),
        }
    } else {
        (!memobaton_core::llm::is_loopback_host(&state.host_bind), true)
    };
    let reachable = local_reachable_addresses(&state);
    let pending_sync_count: usize = if group.is_some() && !detached {
        members
            .iter()
            .filter(|m| m.status == "active")
            .map(|m| memobaton_core::center_sync::pending_count_for_peer(&state.store, &m.member_id).unwrap_or(0))
            .sum()
    } else {
        0
    };
    let config_backups = memobaton_core::center_sync::list_config_backups(&state.store).unwrap_or_default();
    let remote_media_count = memobaton_core::center_sync::list_remote_media_refs(&state.store)
        .map(|v| v.len())
        .unwrap_or(0);
    let share_llm_credentials = state
        .store
        .get_kv(memobaton_core::center_sync::KV_CENTER_SHARE_LLM_CREDS)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let llm_explicitly_disabled = state
        .store
        .get_kv(memobaton_core::center_sync::KV_CENTER_LLM_DISABLED)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let allow_remote_capture_control = state
        .store
        .get_kv(KV_ALLOW_REMOTE_CAPTURE_CONTROL)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let asr_delegate = load_asr_delegate(&state);
    let local_capture_status = current_capture_status(&state).await;
    with_no_store(
        Json(json!({
            "ok": true,
            "protocol_version": centers::CENTER_PROTOCOL_VERSION,
            "stage": "3_all_stages",
            "capabilities": memobaton_core::center_sync::CENTER_CAPABILITIES,
            "joined": group.is_some() && !detached,
            "detached_backup_copy": detached,
            "group_id": group.as_ref().map(|g| &g.group_id),
            "local_member_id": group.as_ref().map(|g| &g.local_member_id),
            "local_state_seq": group.as_ref().map(|g| g.state_seq).unwrap_or(0),
            "local_instance_id": state.instance_id,
            "local_display_name": local_display_name(&state),
            "local_capture_status": local_capture_status,
            "reachable_addresses": reachable,
            "desktop_host_managed": desktop_managed,
            "desktop_setup_completed": desktop_setup_completed,
            "lan_access_enabled": lan_enabled,
            "pending_sync_count": pending_sync_count,
            "config_backups": config_backups,
            "remote_media_count": remote_media_count,
            "share_llm_credentials": share_llm_credentials,
            "llm_explicitly_disabled": llm_explicitly_disabled,
            "allow_remote_capture_control": allow_remote_capture_control,
            "asr_delegate": asr_delegate,
            "members": members,
            "invites": invites,
        }))
        .into_response(),
    )
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct CreateInviteBody {
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    ttl_secs: Option<i64>,
}

pub(super) async fn post_admin_center_invites(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateInviteBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    let Some(base_url) = body
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| infer_invite_base_url(&state, &headers))
    else {
        return with_no_store(json_error(
            StatusCode::BAD_REQUEST,
            "no_reachable_address",
            "暂无可供其他设备访问的地址，请先开启局域网连接或配置 HTTPS 地址",
            None,
        ));
    };
    let label = body
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MemoBaton");
    match centers::create_center_invite(&state.store, &base_url, label, body.ttl_secs) {
        Ok(created) => {
            audit_best_effort(&state, &actor, "center.invite.create", &created.id, "");
            with_no_store(Json(created).into_response())
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn delete_admin_center_invite(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    match centers::cancel_center_invite(&state.store, &id) {
        Ok(true) => {
            audit_best_effort(&state, &actor, "center.invite.cancel", &id, "");
            with_no_store(Json(json!({ "ok": true, "cancelled": true })).into_response())
        }
        Ok(false) => with_no_store(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "未找到可取消的组网邀请",
            None,
        )),
        Err(err) => center_err_resp(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct InviteUrlBody {
    url: String,
    #[serde(default)]
    display_name: Option<String>,
}

pub(super) async fn post_admin_center_join_preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<InviteUrlBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let invite = match centers::parse_center_invite_url(&body.url) {
        Ok(i) => i,
        Err(err) => return center_err_resp(err),
    };
    let req = match centers::build_invite_preview_request(&invite) {
        Ok(r) => r,
        Err(err) => return center_err_resp(err),
    };
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return with_no_store(json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e, None)),
    };
    let endpoint = format!("{}/api/centers/invite/preview", invite.base_url);
    let resp = match client.post(&endpoint).json(&req).send().await {
        Ok(r) => r,
        Err(e) => {
            return with_no_store(json_error(
                StatusCode::BAD_GATEWAY,
                "peer_unreachable",
                &format!("无法连接对方中心: {e}"),
                None,
            ))
        }
    };
    if !resp.status().is_success() {
        let txt = resp.text().await.unwrap_or_default();
        return with_no_store(json_error(
            StatusCode::BAD_GATEWAY,
            "preview_failed",
            if txt.is_empty() { "预览邀请失败" } else { &txt },
            None,
        ));
    }
    let parsed: CenterInvitePreviewResponse = match resp.json().await {
        Ok(p) => p,
        Err(_) => {
            return with_no_store(json_error(
                StatusCode::BAD_GATEWAY,
                "preview_invalid",
                "对方返回了无效的预览数据",
                None,
            ))
        }
    };
    if let Err(err) = centers::verify_invite_preview_response(&invite, &req.challenge, &parsed) {
        return center_err_resp(err);
    }
    with_no_store(
        Json(json!({
            "valid": true,
            "base_url": invite.base_url,
            "invite_id": parsed.invite_id,
            "group_id": parsed.group_id,
            "issuer_instance_id": parsed.issuer_instance_id,
            "display_name": parsed.display_name,
            "expires_at": parsed.expires_at,
            "protocol_version": parsed.protocol_version,
            "sync_scope": "stage_1a_status",
        }))
        .into_response(),
    )
}

pub(super) async fn post_admin_center_join(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<InviteUrlBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    let invite = match centers::parse_center_invite_url(&body.url) {
        Ok(i) => i,
        Err(err) => return center_err_resp(err),
    };
    let local_name = body
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| local_display_name(&state));
    let pending = match centers::build_encrypted_claim(
        &state.store,
        &invite,
        &local_name,
        local_reachable_addresses(&state),
    ) {
        Ok(p) => p,
        Err(err) => return center_err_resp(err),
    };
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return with_no_store(json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e, None)),
    };
    let endpoint = format!("{}/api/centers/invite/claim", invite.base_url);
    let resp = match client.post(&endpoint).json(&pending.request).send().await {
        Ok(r) => r,
        Err(e) => {
            return with_no_store(json_error(
                StatusCode::BAD_GATEWAY,
                "peer_unreachable",
                &format!("无法连接对方中心: {e}"),
                None,
            ))
        }
    };
    if !resp.status().is_success() {
        let code = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return with_no_store(json_error(
            if code == StatusCode::CONFLICT || code == StatusCode::GONE {
                code
            } else {
                StatusCode::BAD_GATEWAY
            },
            "join_failed",
            if txt.is_empty() { "加入组网失败" } else { &txt },
            None,
        ));
    }
    let claim_resp: EncryptedClaimResponse = match resp.json().await {
        Ok(r) => r,
        Err(_) => {
            return with_no_store(json_error(
                StatusCode::BAD_GATEWAY,
                "join_invalid",
                "对方返回了无效的加入响应",
                None,
            ))
        }
    };
    match centers::accept_claim_response(&state.store, &invite, &pending, &claim_resp) {
        Ok(member) => {
            audit_best_effort(&state, &actor, "center.join", &member.member_id, "");
            state.center_wake.notify_one();
            if state.desktop_control_url.is_some() && state.desktop_control_token_file.is_some() {
                let _ = call_desktop_control_json(
                    &state,
                    reqwest::Method::POST,
                    "/control/setup-complete",
                    Some(&json!({})),
                )
                .await;
            }
            with_no_store(Json(json!({ "ok": true, "member": member })).into_response())
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn post_admin_center_sync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let results = run_exchange_pass(&state).await;
    state.center_wake.notify_one();
    with_no_store(Json(json!({ "ok": true, "results": results })).into_response())
}

#[derive(Debug, Deserialize)]
pub(super) struct DesktopSetupBody {
    mode: String,
    #[serde(default)]
    url: Option<String>,
}

pub(super) async fn post_admin_desktop_setup(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<DesktopSetupBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    if state.desktop_control_url.is_none() || state.desktop_control_token_file.is_none() {
        return with_no_store(json_error(
            StatusCode::BAD_REQUEST,
            "desktop_host_unavailable",
            "当前服务不是由桌面应用托管，无法修改桌面启动方式",
            None,
        ));
    }
    match body.mode.as_str() {
        "standalone" => match call_desktop_control_json(
            &state,
            reqwest::Method::POST,
            "/control/setup-complete",
            Some(&json!({})),
        )
        .await
        {
            Ok(_) => {
                audit_best_effort(&state, &actor, "desktop.setup", "standalone", "");
                with_no_store(Json(json!({ "ok": true, "mode": "standalone" })).into_response())
            }
            Err(err) => with_no_store(json_error(
                StatusCode::BAD_GATEWAY,
                "desktop_control_failed",
                &err,
                None,
            )),
        },
        "remote_only" => {
            let url = body.url.as_deref().map(str::trim).unwrap_or("");
            if url.is_empty() {
                return with_no_store(json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "请输入远程记忆中心的授权链接",
                    None,
                ));
            }
            let res = match call_desktop_control_json(
                &state,
                reqwest::Method::POST,
                "/control/remote-only",
                Some(&json!({ "url": url })),
            )
            .await
            {
                Ok(v) => v,
                Err(err) => {
                    return with_no_store(json_error(
                        StatusCode::BAD_REQUEST,
                        "desktop_pair_failed",
                        &err,
                        None,
                    ));
                }
            };
            if res.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
                let msg = res
                    .get("error")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("连接远程记忆中心失败");
                return with_no_store(json_error(
                    StatusCode::BAD_REQUEST,
                    "desktop_pair_failed",
                    msg,
                    None,
                ));
            }
            let remote_url = res.get("server_url").and_then(serde_json::Value::as_str).map(ToString::to_string);
            let launch_url = res.get("launch_url").and_then(serde_json::Value::as_str).map(ToString::to_string);
            let instance_id = res.get("instance_id").and_then(serde_json::Value::as_str).map(ToString::to_string);
            let hub_name = res.get("hub_name").and_then(serde_json::Value::as_str).map(ToString::to_string);
            audit_best_effort(&state, &actor, "desktop.setup", "remote_only", "");
            with_no_store(
                Json(json!({
                    "ok": true,
                    "mode": "remote_only",
                    "remote_url": remote_url,
                    "launch_url": launch_url,
                    "instance_id": instance_id,
                    "hub_name": hub_name,
                }))
                .into_response(),
            )
        }
        _ => with_no_store(json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "无效的启动方式",
            None,
        )),
    }
}

// ---------------------------------------------------------------------------
// Unified Group Agent Management (active ONLY when joined in a center group)
// ---------------------------------------------------------------------------

fn spawn_center_sync_soon(state: &Arc<AppState>) {
    if centers::get_group(&state.store).ok().flatten().is_none() {
        return;
    }
    state.center_wake.notify_one();
    let st = Arc::clone(state);
    tokio::spawn(async move {
        let _ = run_exchange_pass(&st).await;
    });
}

fn format_group_agent_json(
    state: &AppState,
    local_mid: &str,
    member_online: &std::collections::HashMap<String, bool>,
    member_names: &std::collections::HashMap<String, String>,
    agent: &memobaton_core::center_agents::GroupAgentRecord,
    atts: &[memobaton_core::center_agents::AgentAttachmentRecord],
) -> serde_json::Value {
    let att_json: Vec<serde_json::Value> = atts
        .iter()
        .map(|att| {
            let is_local = att.member_id == local_mid;
            let online = if is_local {
                true
            } else {
                member_online.get(&att.member_id).copied().unwrap_or(false)
            };
            let center_name = if !att.center_name.is_empty() {
                att.center_name.clone()
            } else {
                member_names
                    .get(&att.member_id)
                    .cloned()
                    .unwrap_or_else(|| att.member_id.clone())
            };
            let sync_pending = (att.status == "revoked" && att.applied_status != "revoked")
                || (att.status == "active"
                    && (agent.status == "revoked" || att.applied_policy_version < agent.policy_version));
            let local_oauth = is_local && att.client == "oauth";
            let _ = state;
            json!({
                "attachment_id": att.attachment_id,
                "agent_id": att.agent_id,
                "member_id": att.member_id,
                "instance_id": att.instance_id,
                "center_name": center_name,
                "is_local": is_local,
                "member_online": online,
                "local_token_id": if is_local { att.local_token_id } else { None },
                "token_name": att.token_name,
                "client": att.client,
                "via": att.via,
                "status": att.status,
                "applied_status": att.applied_status,
                "applied_policy_version": att.applied_policy_version,
                "sync_pending": sync_pending,
                "can_rotate_local": is_local && !local_oauth && att.status == "active" && att.local_token_id.is_some(),
                "last_seen_at": att.last_seen_at,
                "updated_at": att.updated_at,
            })
        })
        .collect();
    json!({
        "agent_id": agent.agent_id,
        "name": agent.name,
        "display_name": agent.display_name,
        "description": agent.description,
        "client": agent.client,
        "scopes": agent.scopes,
        "allowed_sources": agent.allowed_sources,
        "sync_policy": agent.sync_policy,
        "status": agent.status,
        "policy_version": agent.policy_version,
        "updated_at": agent.updated_at,
        "updated_by_member_id": agent.updated_by_member_id,
        "attachments": att_json,
    })
}

pub(super) async fn get_admin_center_agents(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let group = centers::get_group(&state.store).unwrap_or(None);
    let detached = centers::is_detached_backup_copy(&state.store);
    let Some(group) = group.filter(|_| !detached) else {
        return with_no_store(Json(json!({ "ok": true, "joined": false, "agents": [] })).into_response());
    };
    let local_name = local_display_name(&state);
    let members = centers::list_members(&state.store).unwrap_or_default();
    let mut member_online = std::collections::HashMap::new();
    let mut member_names = std::collections::HashMap::new();
    member_names.insert(group.local_member_id.clone(), local_name.clone());
    for m in members {
        member_online.insert(
            m.member_id.clone(),
            m.status == "active" && m.consecutive_failures == 0 && m.last_exchange_at.is_some(),
        );
        member_names.insert(m.member_id, m.display_name);
    }
    match memobaton_core::center_agents::list_group_agents(&state.store, &state.instance_id, &local_name) {
        Ok(list) => {
            let agents: Vec<serde_json::Value> = list
                .iter()
                .map(|(a, atts)| format_group_agent_json(&state, &group.local_member_id, &member_online, &member_names, a, atts))
                .collect();
            with_no_store(
                Json(json!({
                    "ok": true,
                    "joined": true,
                    "local_member_id": group.local_member_id,
                    "local_display_name": local_name,
                    "agents": agents,
                }))
                .into_response(),
            )
        }
        Err(err) => center_err_resp(err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PatchGroupAgentBody {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    scopes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "super::deserialize_double_option")]
    allowed_sources: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "super::deserialize_double_option")]
    sync_policy: Option<Option<crate::policy::TokenSyncPolicy>>,
    #[serde(default)]
    status: Option<String>,
}

pub(super) async fn patch_admin_center_agent(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PatchGroupAgentBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    let sync_policy = match body.sync_policy {
        Some(Some(mut sp)) => {
            sp.normalize();
            if !sp.valid() {
                return with_no_store(json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "上报同步策略参数无效",
                    None,
                ));
            }
            if sp.history_backfill_days > 0 && sp.backfill_revision == 0 {
                let prev_rev = memobaton_core::center_agents::get_group_agent(&state.store, &agent_id)
                    .ok()
                    .flatten()
                    .and_then(|a| a.sync_policy)
                    .and_then(|v| v.get("backfill_revision").and_then(serde_json::Value::as_u64))
                    .unwrap_or(0);
                sp.backfill_revision = prev_rev.saturating_add(1);
            }
            Some(Some(serde_json::to_value(sp).unwrap_or_else(|_| json!({}))))
        }
        Some(None) => Some(None),
        None => None,
    };
    let patch = memobaton_core::center_agents::GroupAgentPatch {
        display_name: body.display_name,
        description: body.description,
        scopes: body.scopes,
        allowed_sources: body.allowed_sources,
        sync_policy,
        status: body.status,
    };
    match memobaton_core::center_agents::update_group_agent(&state.store, &agent_id, patch) {
        Ok(agent) => {
            audit_best_effort(&state, &actor, "center.agent.update", &agent_id, &agent.status);
            bump_center_state(&state, "agent.update");
            spawn_center_sync_soon(&state);
            with_no_store(Json(json!({ "ok": true, "agent": agent })).into_response())
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn delete_admin_center_agent(
    State(state): State<Arc<AppState>>,
    Path(agent_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    match memobaton_core::center_agents::update_group_agent(
        &state.store,
        &agent_id,
        memobaton_core::center_agents::GroupAgentPatch {
            status: Some("revoked".into()),
            ..Default::default()
        },
    ) {
        Ok(agent) => {
            audit_best_effort(&state, &actor, "center.agent.revoke", &agent_id, "");
            bump_center_state(&state, "agent.revoke");
            spawn_center_sync_soon(&state);
            with_no_store(Json(json!({ "ok": true, "agent": agent })).into_response())
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn delete_admin_center_agent_attachment(
    State(state): State<Arc<AppState>>,
    Path((agent_id, attachment_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    match memobaton_core::center_agents::revoke_agent_attachment(&state.store, &agent_id, &attachment_id) {
        Ok(att) => {
            audit_best_effort(&state, &actor, "center.agent.attachment.revoke", &attachment_id, &agent_id);
            bump_center_state(&state, "agent.attachment.revoke");
            spawn_center_sync_soon(&state);
            with_no_store(Json(json!({ "ok": true, "attachment": att })).into_response())
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn post_admin_center_wake(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    state.center_wake.notify_one();
    with_no_store(Json(json!({ "ok": true })).into_response())
}

#[derive(Debug, Deserialize)]
pub(super) struct UpdateAddressesBody {
    addresses: Vec<String>,
}

pub(super) async fn post_admin_center_member_addresses(
    State(state): State<Arc<AppState>>,
    Path(member_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<UpdateAddressesBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    match centers::update_member_addresses(&state.store, &member_id, body.addresses) {
        Ok(member) => {
            audit_best_effort(&state, &actor, "center.member.addresses", &member_id, "");
            state.center_wake.notify_one();
            let _ = exchange_with_peer(&state, &member).await;
            let refreshed = centers::list_members(&state.store)
                .ok()
                .and_then(|list| list.into_iter().find(|m| m.member_id == member_id))
                .unwrap_or(member);
            with_no_store(Json(json!({ "ok": true, "member": refreshed })).into_response())
        }
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn delete_admin_center_member(
    State(state): State<Arc<AppState>>,
    Path(member_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".into()),
        Err(resp) => return resp,
    };
    match centers::remove_member(&state.store, &member_id) {
        Ok(true) => {
            audit_best_effort(&state, &actor, "center.member.remove", &member_id, "");
            with_no_store(Json(json!({ "ok": true, "removed": true })).into_response())
        }
        Ok(false) => with_no_store(json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "未找到对应成员",
            None,
        )),
        Err(err) => center_err_resp(err),
    }
}

// ---------------------------------------------------------------------------
// Outbound exchange & wakeable worker (zero activity when unjoined)
// ---------------------------------------------------------------------------

fn candidate_addresses(peer: &CenterMemberRecord) -> Vec<String> {
    let allow_lo = allow_loopback();
    let mut out = Vec::new();
    let mut push_if_ok = |raw: &str| {
        let clean = raw.trim().trim_end_matches('/').to_string();
        if clean.is_empty() {
            return;
        }
        if peer.rejected_addresses.iter().any(|r| r.trim_end_matches('/') == clean) {
            return;
        }
        let Some(url) = network::backend_url(&clean) else {
            return;
        };
        if !allow_lo && url.host_str().is_some_and(memobaton_core::llm::is_loopback_host) {
            return;
        }
        if !out.contains(&clean) {
            out.push(clean);
        }
    };
    if let Some(ref active) = peer.active_address {
        push_if_ok(active);
    }
    for u in &peer.addresses {
        push_if_ok(u);
    }
    out
}

pub async fn exchange_with_peer(state: &AppState, peer: &CenterMemberRecord) -> serde_json::Value {
    {
        let mut inflight = state.center_inflight.lock().await;
        if !inflight.insert(peer.member_id.clone()) {
            return json!({ "member_id": peer.member_id, "status": "in_flight" });
        }
    }
    let result = exchange_with_peer_inner(state, peer).await;
    state.center_inflight.lock().await.remove(&peer.member_id);
    result
}

async fn exchange_with_peer_inner(state: &AppState, peer: &CenterMemberRecord) -> serde_json::Value {
    let candidates = candidate_addresses(peer);
    if candidates.is_empty() {
        let msg = "暂无可用入口地址（请补充新地址或检查网络）";
        let _ = centers::record_exchange_failure(&state.store, &peer.member_id, msg);
        return json!({ "member_id": peer.member_id, "ok": false, "error": msg });
    }
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => {
            let _ = centers::record_exchange_failure(&state.store, &peer.member_id, &e);
            return json!({ "member_id": peer.member_id, "ok": false, "error": e });
        }
    };
    let req_env = match centers::build_exchange_request_with_meta(
        &state.store,
        peer,
        &local_display_name(state),
        local_reachable_addresses(state),
        local_public_urls(state),
        Some(current_capture_status(state).await),
    ) {
        Ok(e) => e,
        Err(err) => {
            let _ = centers::record_exchange_failure(&state.store, &peer.member_id, &err.to_string());
            return json!({ "member_id": peer.member_id, "ok": false, "error": err.to_string() });
        }
    };

    let mut last_err = String::new();
    for addr in candidates {
        let url = format!("{addr}/api/centers/exchange");
        let resp = match client
            .post(&url)
            .header(INSTANCE_HEADER, &peer.instance_id)
            .json(&req_env)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("连接失败: {e}");
                continue;
            }
        };
        let status = resp.status();
        if status == StatusCode::CONFLICT {
            let txt = resp.text().await.unwrap_or_default();
            if txt.contains("instance_mismatch") {
                let msg = "地址对应的实例身份不符，已停用该地址";
                let _ = centers::mark_address_rejected(&state.store, &peer.member_id, &addr, msg);
                last_err = msg.to_string();
                continue;
            }
            last_err = txt;
            continue;
        }
        if status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED {
            let msg = if status == StatusCode::FORBIDDEN {
                "已被对方移出组网"
            } else {
                "成员凭据已失效"
            };
            let _ = centers::mark_member_status(&state.store, &peer.member_id, "auth_revoked", Some(msg));
            return json!({ "member_id": peer.member_id, "ok": false, "status": "auth_revoked", "error": msg });
        }
        if !status.is_success() {
            last_err = format!("对方返回 HTTP {}", status.as_u16());
            continue;
        }
        let reply: ExchangeEnvelope = match resp.json().await {
            Ok(r) => r,
            Err(_) => {
                let msg = "对方返回无效的交换响应，已停用该地址";
                let _ = centers::mark_address_rejected(&state.store, &peer.member_id, &addr, msg);
                last_err = msg.to_string();
                continue;
            }
        };
        match centers::apply_exchange_response(&state.store, peer, &req_env.nonce, &addr, &reply) {
            Ok(outcome) => {
                // Drain remaining batches smoothly up to a safe cap.
                let mut total_applied = outcome.applied_changes;
                let mut has_more = outcome.has_more;
                let mut cur_seq = outcome.remote_state_seq;
                let mut cur_acked = outcome.acked_state_seq;
                let mut rounds = 0usize;
                let mut keep_going = has_more && outcome.progressed;
                while keep_going && rounds < 20 {
                    rounds += 1;
                    let Ok(Some(fresh_peer)) = centers::list_members(&state.store).map(|l| l.into_iter().find(|m| m.member_id == peer.member_id)) else {
                        break;
                    };
                    let Ok(next_env) = centers::build_exchange_request_with_meta(
                        &state.store,
                        &fresh_peer,
                        &local_display_name(state),
                        local_reachable_addresses(state),
                        local_public_urls(state),
                        Some(current_capture_status(state).await),
                    ) else {
                        break;
                    };
                    let Ok(next_resp) = client
                        .post(&url)
                        .header(INSTANCE_HEADER, &fresh_peer.instance_id)
                        .json(&next_env)
                        .send()
                        .await
                    else {
                        break;
                    };
                    if !next_resp.status().is_success() {
                        break;
                    }
                    let Ok(next_reply) = next_resp.json::<ExchangeEnvelope>().await else {
                        break;
                    };
                    match centers::apply_exchange_response(&state.store, &fresh_peer, &next_env.nonce, &addr, &next_reply) {
                        Ok(o2) => {
                            total_applied += o2.applied_changes;
                            cur_seq = o2.remote_state_seq;
                            cur_acked = o2.acked_state_seq;
                            has_more = o2.has_more;
                            keep_going = has_more && o2.progressed;
                        }
                        Err(_) => break,
                    }
                }
                return json!({
                    "member_id": outcome.member_id,
                    "ok": true,
                    "address": addr,
                    "remote_state_seq": cur_seq,
                    "acked_state_seq": cur_acked,
                    "applied_changes": total_applied,
                    "has_more": has_more,
                    "rounds": rounds + 1,
                });
            }
            Err(CenterError::AuthFailed(m)) => {
                let msg = format!("身份校验失败，已停用该地址: {m}");
                let _ = centers::mark_address_rejected(&state.store, &peer.member_id, &addr, &msg);
                last_err = msg;
                continue;
            }
            Err(err) => {
                last_err = err.to_string();
                continue;
            }
        }
    }
    let _ = centers::record_exchange_failure(&state.store, &peer.member_id, &last_err);
    json!({ "member_id": peer.member_id, "ok": false, "error": last_err })
}

pub async fn run_exchange_pass(state: &AppState) -> Vec<serde_json::Value> {
    let Ok(members) = centers::list_active_members(&state.store) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(members.len());
    let mut any_ok = false;
    for peer in members {
        let res = exchange_with_peer(state, &peer).await;
        if res.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
            any_ok = true;
        }
        out.push(res);
    }
    if any_ok {
        state.plugins.notify_transcription_queue();
    }
    out
}

/// Passive background worker: zero timers and zero network calls until at least one active member exists.
pub fn spawn_center_worker(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut backoff_idx: usize = 0;
        loop {
            let active = centers::list_active_members(&state.store).unwrap_or_default();
            if active.is_empty() {
                backoff_idx = 0;
                state.center_wake.notified().await;
                continue;
            }
            let results = run_exchange_pass(&state).await;
            let any_ok = results.iter().any(|r| r.get("ok").and_then(serde_json::Value::as_bool) == Some(true));
            let wait = if any_ok || results.is_empty() {
                backoff_idx = 0;
                idle_poll_interval()
            } else {
                let secs = BACKOFF_SECS[backoff_idx.min(BACKOFF_SECS.len() - 1)];
                backoff_idx = (backoff_idx + 1).min(BACKOFF_SECS.len() - 1);
                Duration::from_secs(secs)
            };
            tokio::select! {
                _ = state.center_wake.notified() => {
                    backoff_idx = 0;
                }
                _ = tokio::time::sleep(wait) => {}
            }
        }
    });
}

// ===========================================================================
// Stage 1B config restore & sync settings
// ===========================================================================

#[derive(Debug, Deserialize, Default)]
pub(super) struct SyncSettingsBody {
    #[serde(default)]
    share_llm_credentials: Option<bool>,
    #[serde(default)]
    llm_explicitly_disabled: Option<bool>,
}

pub(super) async fn get_admin_center_sync_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let share = state
        .store
        .get_kv(memobaton_core::center_sync::KV_CENTER_SHARE_LLM_CREDS)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let disabled = state
        .store
        .get_kv(memobaton_core::center_sync::KV_CENTER_LLM_DISABLED)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let backups = memobaton_core::center_sync::list_config_backups(&state.store).unwrap_or_default();
    with_no_store(Json(json!({
        "ok": true,
        "share_llm_credentials": share,
        "llm_explicitly_disabled": disabled,
        "config_backups": backups,
    })).into_response())
}

pub(super) async fn put_admin_center_sync_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<SyncSettingsBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    if let Some(share) = body.share_llm_credentials {
        let _ = state.store.set_kv(
            memobaton_core::center_sync::KV_CENTER_SHARE_LLM_CREDS,
            if share { "true" } else { "false" },
        );
    }
    if let Some(disabled) = body.llm_explicitly_disabled {
        let _ = state.store.set_kv(
            memobaton_core::center_sync::KV_CENTER_LLM_DISABLED,
            if disabled { "true" } else { "false" },
        );
    }
    state.center_wake.notify_one();
    get_admin_center_sync_settings(State(state), headers).await
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct RestoreConfigBody {
    #[serde(default)]
    key: Option<String>,
}

pub(super) async fn post_admin_center_config_restore(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<RestoreConfigBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    match memobaton_core::center_sync::restore_config_backup(&state.store, body.key.as_deref()) {
        Ok(restored) => with_no_store(Json(json!({ "ok": true, "restored": restored })).into_response()),
        Err(err) => center_err_resp(err),
    }
}

// ===========================================================================
// Stage 2: Organizer batch coordination (ask-before-run, reuse-completed)
// ===========================================================================

pub(super) async fn post_center_organize_coord(
    State(state): State<Arc<AppState>>,
    Json(env): Json<ExchangeEnvelope>,
) -> Response {
    let (_group, peer, req): (_, _, memobaton_core::center_organize::OrganizeCoordRequest) =
        match centers::open_peer_rpc_request(&state.store, "organize_coord", &env) {
            Ok(v) => v,
            Err(err) => return center_err_resp(err),
        };
    let reply = match memobaton_core::center_organize::handle_coord_request(&state.store, &req) {
        Ok(r) => r,
        Err(err) => return center_err_resp(err),
    };
    match centers::seal_peer_rpc_reply(&state.store, &peer, "organize_coord", &env.nonce, &reply) {
        Ok(out) => with_no_store(Json(out).into_response()),
        Err(err) => center_err_resp(err),
    }
}

async fn send_peer_rpc<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
    state: &AppState,
    peer: &CenterMemberRecord,
    path: &str,
    purpose: &str,
    req: &Req,
) -> Result<Resp, String> {
    let candidates = candidate_addresses(peer);
    if candidates.is_empty() {
        return Err("对端暂无可用地址".into());
    }
    let env = centers::seal_peer_rpc(&state.store, peer, purpose, req).map_err(|e| e.to_string())?;
    let client = http_client()?;
    let mut last_err = String::new();
    for addr in candidates {
        let url = format!("{addr}{path}");
        let resp = match client
            .post(&url)
            .header(INSTANCE_HEADER, &peer.instance_id)
            .json(&env)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = format!("HTTP {}", resp.status().as_u16());
            continue;
        }
        let reply_env: ExchangeEnvelope = match resp.json().await {
            Ok(r) => r,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        return centers::open_peer_rpc_reply(&state.store, peer, purpose, &env.nonce, &reply_env)
            .map_err(|e| e.to_string());
    }
    Err(last_err)
}

#[derive(Debug)]
pub enum OrganizeCoordDecision {
    RunLocally,
    ReusedCompleted(serde_json::Value),
    SkippedInProgress(String),
}

/// Stage 2 coordinator: ask reachable peers before calling LLM; never blocks on offline peers.
pub async fn check_before_organize(
    state: &AppState,
    batch_key: &str,
    scope_kind: &str,
    scope_id: &str,
) -> OrganizeCoordDecision {
    let Ok(Some(group)) = centers::get_group(&state.store) else {
        return OrganizeCoordDecision::RunLocally;
    };
    let active_peers = centers::list_active_members(&state.store).unwrap_or_default();
    if active_peers.is_empty() {
        return OrganizeCoordDecision::RunLocally;
    }

    // V8: Sync briefly first before running LLM (never fails if peers are offline).
    let _ = run_exchange_pass(state).await;

    // 1. Check local claim store first.
    let now = chrono::Utc::now();
    if let Ok(Some(local_claim)) = memobaton_core::center_organize::get_claim(&state.store, batch_key) {
        if local_claim.status == "completed" {
            if let Some(res) = local_claim.result {
                return OrganizeCoordDecision::ReusedCompleted(res);
            }
        }
        if memobaton_core::center_organize::is_claim_fresh_started(&local_claim, now)
            && local_claim.owner_member_id != group.local_member_id
        {
            return OrganizeCoordDecision::SkippedInProgress(local_claim.owner_member_id);
        }
    }

    // 2. Ask reachable peers for this batch_key.
    let q = memobaton_core::center_organize::OrganizeCoordRequest::Query {
        batch_key: batch_key.to_string(),
    };
    for peer in &active_peers {
        if let Ok(resp) = send_peer_rpc::<_, memobaton_core::center_organize::OrganizeCoordResponse>(
            state,
            peer,
            "/api/centers/organize/coord",
            "organize_coord",
            &q,
        )
        .await
        {
            if let Some(claim) = resp.claim {
                if claim.status == "completed" {
                    if let Some(ref res) = claim.result {
                        let _ = memobaton_core::center_organize::mark_completed(
                            &state.store,
                            batch_key,
                            scope_kind,
                            scope_id,
                            &claim.owner_member_id,
                            res,
                        );
                        // Pull any newly committed memories from the completing peer immediately.
                        let _ = run_exchange_pass(state).await;
                        return OrganizeCoordDecision::ReusedCompleted(res.clone());
                    }
                } else if memobaton_core::center_organize::is_claim_fresh_started(&claim, now) {
                    let _ = memobaton_core::center_organize::mark_started(
                        &state.store,
                        batch_key,
                        scope_kind,
                        scope_id,
                        &claim.owner_member_id,
                    );
                    return OrganizeCoordDecision::SkippedInProgress(claim.owner_member_id);
                }
            }
        }
    }

    // 3. No peer completed or actively running -> claim locally and announce best-effort.
    let _ = memobaton_core::center_organize::mark_started(
        &state.store,
        batch_key,
        scope_kind,
        scope_id,
        &group.local_member_id,
    );
    let ann = memobaton_core::center_organize::OrganizeCoordRequest::AnnounceStarted {
        batch_key: batch_key.to_string(),
        scope_kind: scope_kind.to_string(),
        scope_id: scope_id.to_string(),
        owner_member_id: group.local_member_id,
    };
    for peer in &active_peers {
        let _ = send_peer_rpc::<_, memobaton_core::center_organize::OrganizeCoordResponse>(
            state,
            peer,
            "/api/centers/organize/coord",
            "organize_coord",
            &ann,
        )
        .await;
    }
    OrganizeCoordDecision::RunLocally
}

pub async fn finish_organize_batch(
    state: &AppState,
    batch_key: &str,
    scope_kind: &str,
    scope_id: &str,
    result: &serde_json::Value,
) {
    let Ok(Some(group)) = centers::get_group(&state.store) else {
        return;
    };
    let _ = memobaton_core::center_organize::mark_completed(
        &state.store,
        batch_key,
        scope_kind,
        scope_id,
        &group.local_member_id,
        result,
    );
    let ann = memobaton_core::center_organize::OrganizeCoordRequest::AnnounceCompleted {
        batch_key: batch_key.to_string(),
        scope_kind: scope_kind.to_string(),
        scope_id: scope_id.to_string(),
        owner_member_id: group.local_member_id,
        result: result.clone(),
    };
    for peer in centers::list_active_members(&state.store).unwrap_or_default() {
        let _ = send_peer_rpc::<_, memobaton_core::center_organize::OrganizeCoordResponse>(
            state,
            &peer,
            "/api/centers/organize/coord",
            "organize_coord",
            &ann,
        )
        .await;
    }
    state.center_wake.notify_one();
}

pub struct ServerOrganizeCoordinator {
    state: std::sync::Weak<AppState>,
}

impl ServerOrganizeCoordinator {
    pub fn new(state: std::sync::Weak<AppState>) -> Self {
        Self { state }
    }
}

impl memobaton_core::center_organize::OrganizeCoordinator for ServerOrganizeCoordinator {
    fn pre_sync(&self) -> memobaton_core::center_organize::CoordFuture<'_, ()> {
        let weak = self.state.clone();
        Box::pin(async move {
            let Some(state) = weak.upgrade() else {
                return;
            };
            if centers::get_group(&state.store).ok().flatten().is_some() {
                let _ = run_exchange_pass(&state).await;
            }
        })
    }

    fn check_batch<'a>(
        &'a self,
        batch_key: &'a str,
        scope_kind: &'a str,
        scope_id: &'a str,
    ) -> memobaton_core::center_organize::CoordFuture<
        'a,
        memobaton_core::center_organize::OrganizeCoordOutcome,
    > {
        let weak = self.state.clone();
        let bk = batch_key.to_string();
        let sk = scope_kind.to_string();
        let sid = scope_id.to_string();
        Box::pin(async move {
            let Some(state) = weak.upgrade() else {
                return memobaton_core::center_organize::OrganizeCoordOutcome::RunLocally;
            };
            match check_before_organize(&state, &bk, &sk, &sid).await {
                OrganizeCoordDecision::RunLocally => {
                    memobaton_core::center_organize::OrganizeCoordOutcome::RunLocally
                }
                OrganizeCoordDecision::ReusedCompleted(v) => {
                    memobaton_core::center_organize::OrganizeCoordOutcome::ReusedCompleted(v)
                }
                OrganizeCoordDecision::SkippedInProgress(owner) => {
                    memobaton_core::center_organize::OrganizeCoordOutcome::SkippedInProgress(owner)
                }
            }
        })
    }

    fn finish_batch<'a>(
        &'a self,
        batch_key: &'a str,
        scope_kind: &'a str,
        scope_id: &'a str,
        result: serde_json::Value,
    ) -> memobaton_core::center_organize::CoordFuture<'a, ()> {
        let weak = self.state.clone();
        let bk = batch_key.to_string();
        let sk = scope_kind.to_string();
        let sid = scope_id.to_string();
        Box::pin(async move {
            let Some(state) = weak.upgrade() else {
                return;
            };
            finish_organize_batch(&state, &bk, &sk, &sid, &result).await;
        })
    }
}

// ===========================================================================
// Stage 3·P0: Capture status, on-demand range playback
// ===========================================================================

const MAX_MEDIA_FETCH_BYTES: usize = 2 * 1024 * 1024;
pub(super) const KV_ASR_DELEGATE: &str = "center.asr.delegate";
const KV_ALLOW_REMOTE_CAPTURE_CONTROL: &str = "center.capture.allow_remote_control";

async fn current_capture_status(state: &AppState) -> memobaton_core::center_sync::CaptureStatusSnapshot {
    let paused_intake = state
        .store
        .get_kv("listening.paused")
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let pending_asr: u64 = state
        .store
        .with_conn(|conn| {
            Ok(conn
                .query_row("SELECT COUNT(*) FROM audio_transcription_queue", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as u64)
        })
        .unwrap_or(0);
    let (capture_host_connected, capturing, pending_upload) =
        if state.capture_control_url.is_some() && state.capture_control_token_file.is_some() {
            match super::updates::call_capture_control_json(
                state,
                reqwest::Method::GET,
                "/control/status",
                None,
            )
            .await
            {
                Ok(v) => (
                    true,
                    v.pointer("/snapshot/recording/active")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                    v.pointer("/snapshot/queue/pending")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                ),
                Err(_) => (false, false, 0),
            }
        } else {
            (false, false, 0)
        };
    memobaton_core::center_sync::CaptureStatusSnapshot {
        capture_host_connected,
        capturing,
        paused_intake,
        pending_upload,
        pending_asr,
        updated_at: memobaton_core::store::to_iso(chrono::Utc::now()),
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct MediaFetchReq {
    #[serde(default)]
    audio_id: Option<i64>,
    #[serde(default)]
    offset: u64,
    #[serde(default)]
    max_bytes: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct MediaFetchResp {
    pub ok: bool,
    pub total_bytes: u64,
    pub offset: u64,
    pub data_b64: String,
    pub sha256: String,
    #[serde(default)]
    pub error: Option<String>,
}

pub(super) async fn post_center_media_fetch(
    State(state): State<Arc<AppState>>,
    Json(env): Json<ExchangeEnvelope>,
) -> Response {
    let (_group, peer, req): (_, _, MediaFetchReq) =
        match centers::open_peer_rpc_request(&state.store, "media_fetch", &env) {
            Ok(v) => v,
            Err(err) => return center_err_resp(err),
        };
    let reply = (|| -> Result<MediaFetchResp, String> {
        let audio_id = req.audio_id.ok_or_else(|| "缺少 audio_id".to_string())?;
        let rec = state
            .store
            .get_recording(audio_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未找到录音".to_string())?;
        let safe = memobaton_core::store::resolve_safe_audio_path(&state.store.audio_dir, &rec.path)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "录音文件不存在".to_string())?;
        let bytes = std::fs::read(&safe).map_err(|e| e.to_string())?;
        let total = bytes.len() as u64;
        let start = (req.offset as usize).min(bytes.len());
        let want = if req.max_bytes == 0 {
            MAX_MEDIA_FETCH_BYTES
        } else {
            req.max_bytes.min(MAX_MEDIA_FETCH_BYTES)
        };
        let end = (start + want).min(bytes.len());
        let slice = &bytes[start..end];
        use sha2::Digest;
        Ok(MediaFetchResp {
            ok: true,
            total_bytes: total,
            offset: start as u64,
            data_b64: memobaton_core::pairing::base64url_encode(slice),
            sha256: hex::encode(sha2::Sha256::digest(slice)),
            error: None,
        })
    })()
    .unwrap_or_else(|e| MediaFetchResp {
        ok: false,
        total_bytes: 0,
        offset: 0,
        data_b64: String::new(),
        sha256: String::new(),
        error: Some(e),
    });
    match centers::seal_peer_rpc_reply(&state.store, &peer, "media_fetch", &env.nonce, &reply) {
        Ok(out) => with_no_store(Json(out).into_response()),
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn fetch_remote_media_range(
    state: &AppState,
    holder_member_id: &str,
    remote_audio_id: i64,
    offset: u64,
    max_bytes: usize,
) -> Result<(Vec<u8>, u64), String> {
    let peer = centers::list_active_members(&state.store)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|m| m.member_id == holder_member_id)
        .ok_or_else(|| "持有该原音的设备当前不在组网中".to_string())?;
    let resp: MediaFetchResp = send_peer_rpc(
        state,
        &peer,
        "/api/centers/media/fetch",
        "media_fetch",
        &MediaFetchReq {
            audio_id: Some(remote_audio_id),
            offset,
            max_bytes: max_bytes.min(MAX_MEDIA_FETCH_BYTES),
        },
    )
    .await?;
    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| "远端原音读取失败".into()));
    }
    let data = centers::base64url_decode(&resp.data_b64).map_err(|e| e.to_string())?;
    use sha2::Digest;
    let actual_sha = hex::encode(sha2::Sha256::digest(&data));
    if actual_sha != resp.sha256 {
        return Err("远端原音校验失败".into());
    }
    Ok((data, resp.total_bytes))
}

// ===========================================================================
// Stage 3·P1: Designated ASR delegate & remote capture control
// ===========================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct AsrDelegateConfig {
    #[serde(default)]
    pub target_member_id: Option<String>,
    #[serde(default)]
    pub fallback_local: bool,
    #[serde(default)]
    pub asr_disabled: bool,
}

pub fn load_asr_delegate_from_store(store: &memobaton_core::store::Store) -> AsrDelegateConfig {
    store
        .get_kv(KV_ASR_DELEGATE)
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn load_asr_delegate(state: &AppState) -> AsrDelegateConfig {
    load_asr_delegate_from_store(&state.store)
}

pub(super) async fn get_admin_asr_delegate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    with_no_store(Json(json!({ "ok": true, "asr_delegate": load_asr_delegate(&state) })).into_response())
}

pub(super) async fn put_admin_asr_delegate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<AsrDelegateConfig>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let raw = serde_json::to_string(&body).unwrap_or_else(|_| "{}".into());
    let _ = state.store.set_kv(KV_ASR_DELEGATE, &raw);
    state.plugins.reconcile_workers();
    state.plugins.notify_transcription_queue();
    with_no_store(Json(json!({ "ok": true, "asr_delegate": body })).into_response())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AsrProcessReq {
    pcm_b64: String,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AsrProcessResp {
    pub ok: bool,
    pub utterances: Vec<memobaton_core::asr::AsrUtterance>,
    #[serde(default)]
    pub error: Option<String>,
}

pub(super) async fn post_center_asr_process(
    State(state): State<Arc<AppState>>,
    Json(env): Json<ExchangeEnvelope>,
) -> Response {
    let (_group, peer, req): (_, _, AsrProcessReq) =
        match centers::open_peer_rpc_request(&state.store, "asr_process", &env) {
            Ok(v) => v,
            Err(err) => return center_err_resp(err),
        };
    let reply = if !state.plugins.is_enabled("transcription")
        || state
            .plugins
            .is_explicitly_disabled_or_uninstalled("transcription")
    {
        AsrProcessResp {
            ok: false,
            utterances: Vec::new(),
            error: Some("delegate_offline: 识别组件已停用".into()),
        }
    } else {
        let state_for_asr = Arc::clone(&state);
        tokio::task::spawn_blocking(move || -> Result<AsrProcessResp, String> {
            let pcm = centers::base64url_decode(&req.pcm_b64).map_err(|e| e.to_string())?;
            let provider = &state_for_asr.local_asr;
            if !provider.is_loaded() {
                let _ = provider.load();
            }
            let utterances = provider
                .transcribe(
                    &memobaton_core::asr::AsrRequest {
                        pcm,
                        language: req.language,
                        timeout: Duration::from_secs(60),
                    },
                    &memobaton_core::asr::AsrCancelToken::new(),
                )
                .map_err(|e| e.to_string())?;
            Ok(AsrProcessResp {
                ok: true,
                utterances,
                error: None,
            })
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r)
        .unwrap_or_else(|e| AsrProcessResp {
            ok: false,
            utterances: Vec::new(),
            error: Some(e),
        })
    };
    match centers::seal_peer_rpc_reply(&state.store, &peer, "asr_process", &env.nonce, &reply) {
        Ok(out) => with_no_store(Json(out).into_response()),
        Err(err) => center_err_resp(err),
    }
}

/// Process PCM honoring `asr_disabled`, designated remote peer, and `fallback_local` (V14).
pub async fn process_pcm_with_delegate(
    state: &AppState,
    pcm: Vec<u8>,
    language: Option<String>,
) -> Result<Vec<memobaton_core::asr::AsrUtterance>, String> {
    let cfg = load_asr_delegate(state);
    if cfg.asr_disabled {
        return Err("asr_disabled".into());
    }
    if let Some(target_mid) = cfg.target_member_id.as_deref().filter(|s| !s.trim().is_empty()) {
        if let Some(peer) = centers::list_active_members(&state.store)
            .unwrap_or_default()
            .into_iter()
            .find(|m| m.member_id == target_mid)
        {
            let req = AsrProcessReq {
                pcm_b64: memobaton_core::pairing::base64url_encode(&pcm),
                language: language.clone(),
            };
            match send_peer_rpc::<_, AsrProcessResp>(
                state,
                &peer,
                "/api/centers/asr/process",
                "asr_process",
                &req,
            )
            .await
            {
                Ok(r) if r.ok => return Ok(r.utterances),
                Ok(r) if !cfg.fallback_local => {
                    return Err(r.error.unwrap_or_else(|| "指定识别设备处理失败".into()));
                }
                Err(e) if !cfg.fallback_local => {
                    return Err(format!("delegate_offline: 指定识别设备离线（等待上线）: {e}"));
                }
                _ => {}
            }
        } else if !cfg.fallback_local {
            return Err("delegate_offline: 指定识别设备当前不可用".into());
        }
    }
    let provider = &state.local_asr;
    if !provider.is_loaded() {
        let _ = provider.load();
    }
    provider
        .transcribe(
            &memobaton_core::asr::AsrRequest {
                pcm,
                language,
                timeout: Duration::from_secs(60),
            },
            &memobaton_core::asr::AsrCancelToken::new(),
        )
        .map_err(|e| e.to_string())
}

#[derive(Debug, Deserialize)]
pub(super) struct CaptureControlPolicyBody {
    allow_remote_control: bool,
}

pub(super) async fn get_admin_capture_control_policy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let allowed = state
        .store
        .get_kv(KV_ALLOW_REMOTE_CAPTURE_CONTROL)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    with_no_store(Json(json!({ "ok": true, "allow_remote_control": allowed })).into_response())
}

pub(super) async fn put_admin_capture_control_policy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CaptureControlPolicyBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let _ = state.store.set_kv(
        KV_ALLOW_REMOTE_CAPTURE_CONTROL,
        if body.allow_remote_control { "true" } else { "false" },
    );
    with_no_store(Json(json!({ "ok": true, "allow_remote_control": body.allow_remote_control })).into_response())
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct CaptureControlReq {
    action: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CaptureControlResp {
    ok: bool,
    status: String,
    #[serde(default)]
    error: Option<String>,
}

pub(super) async fn post_center_capture_control(
    State(state): State<Arc<AppState>>,
    Json(env): Json<ExchangeEnvelope>,
) -> Response {
    let (_group, peer, req): (_, _, CaptureControlReq) =
        match centers::open_peer_rpc_request(&state.store, "capture_control", &env) {
            Ok(v) => v,
            Err(err) => return center_err_resp(err),
        };
    let action = req.action.trim().to_ascii_lowercase();
    let allowed = state
        .store
        .get_kv(KV_ALLOW_REMOTE_CAPTURE_CONTROL)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    let reply = if !allowed {
        CaptureControlResp {
            ok: false,
            status: "forbidden".into(),
            error: Some("此设备未允许远程控制录音".into()),
        }
    } else if !matches!(action.as_str(), "start" | "pause" | "stop") {
        CaptureControlResp {
            ok: false,
            status: "invalid_action".into(),
            error: Some("不支持的控制指令".into()),
        }
    } else if state.capture_control_url.is_some() && state.capture_control_token_file.is_some() {
        match super::updates::call_capture_control_json(
            &state,
            reqwest::Method::POST,
            "/control/record",
            Some(&json!({ "action": action })),
        )
        .await
        {
            Ok(_) => CaptureControlResp {
                ok: true,
                status: action,
                error: None,
            },
            Err(e) => CaptureControlResp {
                ok: false,
                status: "error".into(),
                error: Some(e),
            },
        }
    } else {
        CaptureControlResp {
            ok: false,
            status: "no_capture_host".into(),
            error: Some("当前中心未连接本机录音宿主".into()),
        }
    };
    match centers::seal_peer_rpc_reply(&state.store, &peer, "capture_control", &env.nonce, &reply) {
        Ok(out) => with_no_store(Json(out).into_response()),
        Err(err) => center_err_resp(err),
    }
}

pub(super) async fn post_admin_center_capture_control(
    State(state): State<Arc<AppState>>,
    Path(member_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CaptureControlReq>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let Some(peer) = centers::list_active_members(&state.store)
        .unwrap_or_default()
        .into_iter()
        .find(|m| m.member_id == member_id)
    else {
        return with_no_store(json_error(StatusCode::NOT_FOUND, "not_found", "目标成员不在线或不存在", None));
    };
    // Never queue offline remote capture commands (V16).
    match send_peer_rpc::<_, CaptureControlResp>(
        &state,
        &peer,
        "/api/centers/capture/control",
        "capture_control",
        &body,
    )
    .await
    {
        Ok(r) if r.ok => with_no_store(Json(r).into_response()),
        Ok(r) if r.status == "forbidden" => {
            with_no_store(json_error(StatusCode::FORBIDDEN, "remote_capture_disabled", r.error.as_deref().unwrap_or("未允许远控"), None))
        }
        Ok(r) => with_no_store(json_error(StatusCode::BAD_GATEWAY, "capture_control_failed", r.error.as_deref().unwrap_or("远控失败"), None)),
        Err(e) => with_no_store(json_error(StatusCode::SERVICE_UNAVAILABLE, "peer_offline", &format!("目标设备离线，未排队指令: {e}"), None)),
    }
}

// ===========================================================================
// Stage 3·P2: Explicit media archive copy & group recorder endpoints
// ===========================================================================

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct MediaCopyReceiveReq {
    recording_id: String,
    source_name: String,
    started_at: String,
    duration_s: f64,
    sha256: String,
    data_b64: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct MediaCopyReceiveResp {
    ok: bool,
    deduplicated: bool,
    #[serde(default)]
    audio_id: Option<i64>,
    #[serde(default)]
    error: Option<String>,
}

pub(super) async fn post_center_media_receive(
    State(state): State<Arc<AppState>>,
    Json(env): Json<ExchangeEnvelope>,
) -> Response {
    let (_group, peer, req): (_, _, MediaCopyReceiveReq) =
        match centers::open_peer_rpc_request(&state.store, "media_receive", &env) {
            Ok(v) => v,
            Err(err) => return center_err_resp(err),
        };
    let reply = (|| -> Result<MediaCopyReceiveResp, String> {
        let bytes = centers::base64url_decode(&req.data_b64).map_err(|e| e.to_string())?;
        use sha2::Digest;
        let actual_sha = hex::encode(sha2::Sha256::digest(&bytes));
        if actual_sha != req.sha256 {
            return Err("归档原音 SHA-256 校验失败".into());
        }
        let archive_dir = state.store.audio_dir.join("group-archive");
        std::fs::create_dir_all(&archive_dir).map_err(|e| e.to_string())?;
        let safe_name = format!("{}.wav", actual_sha);
        let target = archive_dir.join(&safe_name);
        if target.exists() {
            return Ok(MediaCopyReceiveResp {
                ok: true,
                deduplicated: true,
                audio_id: None,
                error: None,
            });
        }
        let tmp = archive_dir.join(format!(".tmp-{}", memobaton_core::store::generate_uuid_v4()));
        std::fs::write(&tmp, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
        Ok(MediaCopyReceiveResp {
            ok: true,
            deduplicated: false,
            audio_id: None,
            error: None,
        })
    })()
    .unwrap_or_else(|e| MediaCopyReceiveResp {
        ok: false,
        deduplicated: false,
        audio_id: None,
        error: Some(e),
    });
    match centers::seal_peer_rpc_reply(&state.store, &peer, "media_receive", &env.nonce, &reply) {
        Ok(out) => with_no_store(Json(out).into_response()),
        Err(err) => center_err_resp(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CopyMediaBody {
    target_member_id: String,
    audio_ids: Vec<i64>,
}

pub(super) async fn post_admin_center_media_copy(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CopyMediaBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let Some(peer) = centers::list_active_members(&state.store)
        .unwrap_or_default()
        .into_iter()
        .find(|m| m.member_id == body.target_member_id)
    else {
        return with_no_store(json_error(StatusCode::NOT_FOUND, "not_found", "目标成员不在线或不存在", None));
    };
    let mut results = Vec::new();
    for aid in body.audio_ids {
        let Ok(Some(rec)) = state.store.get_recording(aid) else {
            results.push(json!({ "audio_id": aid, "ok": false, "error": "录音不存在" }));
            continue;
        };
        let Ok(Some(safe)) = memobaton_core::store::resolve_safe_audio_path(&state.store.audio_dir, &rec.path) else {
            results.push(json!({ "audio_id": aid, "ok": false, "error": "录音文件不存在" }));
            continue;
        };
        let Ok(bytes) = std::fs::read(&safe) else {
            results.push(json!({ "audio_id": aid, "ok": false, "error": "读取录音失败" }));
            continue;
        };
        use sha2::Digest;
        let sha256 = hex::encode(sha2::Sha256::digest(&bytes));
        let req = MediaCopyReceiveReq {
            recording_id: format!("audio:{aid}"),
            source_name: rec.source,
            started_at: rec.started_at,
            duration_s: rec.duration_s,
            sha256,
            data_b64: memobaton_core::pairing::base64url_encode(&bytes),
        };
        match send_peer_rpc::<_, MediaCopyReceiveResp>(
            &state,
            &peer,
            "/api/centers/media/receive",
            "media_receive",
            &req,
        )
        .await
        {
            Ok(r) => results.push(json!({ "audio_id": aid, "ok": r.ok, "deduplicated": r.deduplicated, "error": r.error })),
            Err(e) => results.push(json!({ "audio_id": aid, "ok": false, "error": e })),
        }
    }
    with_no_store(Json(json!({ "ok": true, "results": results })).into_response())
}

/// Authorized upload endpoints for pure-capture / ESP32 devices (V13).
/// Single-hub tokens only see this hub; tokens with `group:upload` see active group members.
pub(super) async fn get_recording_endpoints(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = super::extract_bearer(&headers) else {
        return with_no_store(json_error(StatusCode::UNAUTHORIZED, "token_required", "需要录音上传令牌", None));
    };
    let Ok(Some(principal)) = state.store.verify_token(token) else {
        return with_no_store(json_error(StatusCode::UNAUTHORIZED, "token_invalid", "令牌无效或已吊销", None));
    };
    if !(principal.has_scope("transcript:write") || principal.is_owner()) {
        return with_no_store(json_error(StatusCode::FORBIDDEN, "permission_denied", "需要 transcript:write 权限", None));
    }
    let mut endpoints = vec![json!({
        "instance_id": state.instance_id,
        "display_name": local_display_name(&state),
        "is_local": true,
        "addresses": local_reachable_addresses(&state),
    })];
    if principal.scopes.iter().any(|s| s == "group:upload") || principal.is_owner() {
        for m in centers::list_active_members(&state.store).unwrap_or_default() {
            endpoints.push(json!({
                "member_id": m.member_id,
                "instance_id": m.instance_id,
                "display_name": m.display_name,
                "is_local": false,
                "addresses": m.addresses.into_iter().filter(|a| !m.rejected_addresses.contains(a)).collect::<Vec<_>>(),
            }));
        }
    }
    with_no_store(Json(json!({ "ok": true, "endpoints": endpoints })).into_response())
}
