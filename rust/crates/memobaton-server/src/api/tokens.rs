use super::{
    audit_best_effort, deserialize_double_option, json_error, resolve_owner_auth,
    resolve_owner_principal,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::access::normalize_allowed_sources;
use memobaton_core::store::{
    generate_uuid_v4, mint_token, Principal, StoreError, KV_REQUIRE_TOKEN,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Auth & Tokens admin routes
// ---------------------------------------------------------------------------

pub(super) async fn get_admin_tokens(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let global = crate::policy::load_global_policy(&state.store)
        .map(|(_, p)| p)
        .unwrap_or_default();
    match state.store.list_tokens() {
        Ok(tokens) => {
            let has_active_oauth = tokens
                .iter()
                .any(|t| t.client == "oauth" && t.revoked_at.is_none());
            let enriched: Vec<serde_json::Value> = tokens
                .into_iter()
                .map(|t| {
                    let id = t.id;
                    let mut val = serde_json::to_value(t).unwrap_or_else(|_| json!({}));
                    val["sync_policy"] =
                        crate::policy::token_sync_summary(&state.store, id, &global);
                    val["paused"] = json!(state.store.is_token_paused(id).unwrap_or(false));
                    val
                })
                .collect();
            let mut result = json!({ "tokens": enriched });
            if has_active_oauth {
                result["oauth_labels"] = json!(crate::oauth::dynamic::labels(&state));
            }
            Json(result).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateTokenBody {
    agent_usage: Option<String>,
    name: String,
    scopes: Vec<String>,
    #[serde(default)]
    client: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    sources: Option<Vec<String>>,
    #[serde(default)]
    sync_policy: Option<crate::policy::TokenSyncPolicy>,
    #[serde(default)]
    agent_id: Option<String>,
}

pub(crate) fn agent_preset(_state: &AppState, _issuer: &Principal, usage: &str) -> Result<Vec<String>, Response> {
    let preset: &[&str] = match usage {
        "both" => &[
            "project:read",
            "project:write",
            "commitments:read",
            "commitments:write",
        ],
        "upload" => &["project:write", "commitments:write"],
        "read" => &["project:read", "commitments:read"],
        "todos" => &["commitments:read", "commitments:write"],
        "full" => &[
            "project:read",
            "project:write",
            "commitments:read",
            "commitments:write",
            "activity:read",
            "profile:read",
            "profile:write",
        ],
        _ => {
            return Err(json_error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "未知使用方式（已移除普通 admin 预设）",
                None,
            ))
        }
    };
    Ok(preset.iter().map(|s| (*s).to_string()).collect())
}

pub(super) async fn post_admin_tokens(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateTokenBody>,
) -> Response {
    let issuer = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let name = body.name.trim();
    if name.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "缺少令牌名称", None);
    }
    let mut scopes: Vec<String> = body
        .scopes
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut display_name = body.display_name.trim().to_string();
    let mut requested_sources = body.sources;
    let mut sync_policy = body.sync_policy;
    let requested_agent_id = body
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    // If explicitly attaching to an existing group Agent, inherit its authoritative shared policy
    // so the minted token, API response, and runtime enforcement always match.
    if let Some(ref aid) = requested_agent_id {
        if memobaton_core::centers::get_group(&state.store)
            .ok()
            .flatten()
            .is_some()
        {
            if body.agent_usage.is_some() {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "复用已有 Agent 身份时不支持同时指定权限预设",
                    None,
                );
            }
            match memobaton_core::center_agents::get_group_agent(&state.store, aid) {
                Ok(Some(agent)) => {
                    if agent.status == "revoked" {
                        return json_error(
                            StatusCode::CONFLICT,
                            "agent_revoked",
                            "该 Agent 授权已解除，不能新增接入点",
                            None,
                        );
                    }
                    scopes = agent.scopes;
                    requested_sources = agent.allowed_sources;
                    if display_name.is_empty() {
                        display_name = agent.display_name;
                    }
                    sync_policy = agent
                        .sync_policy
                        .and_then(|sp_val| serde_json::from_value(sp_val).ok());
                }
                Ok(None) => {
                    return json_error(StatusCode::NOT_FOUND, "not_found", "未找到指定的组内 Agent", None);
                }
                Err(e) => {
                    return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None);
                }
            }
        }
    }

    // A preset is an alternative to caller-supplied scopes. Old servers reject
    // the empty scope list instead of silently issuing a narrower grant.
    let mut via = "admin-api";
    if let Some(usage) = body.agent_usage.as_deref() {
        if !scopes.is_empty() || requested_sources.is_some() || issuer.allowed_sources.is_some() {
            return json_error(StatusCode::BAD_REQUEST, "invalid_input", "预设不接受额外范围", None);
        }
        scopes = match agent_preset(&state, &issuer, usage) {
            Ok(scopes) => scopes,
            Err(resp) => return resp,
        };
        via = "agent-preset-v1";
    } else if scopes.iter().any(|s| matches!(s.as_str(), "agent:shared" | "memory:report" | "memory:cross_source")) {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "已改用 4 类目权限（project / commitments / activity / profile）", None);
    } else if scopes.iter().any(|s| s == "admin") {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "已移除普通 admin 令牌，请使用 owner 或授权预设", None);
    }
    if scopes.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "至少需要一个 scope", None);
    }
    let non_agent = body.agent_usage.is_none()
        && (scopes.iter().any(|s| s == "owner")
            || (scopes.len() == 1 && scopes[0] == "audio:upload"));
    if !non_agent && !state.store.agent_access_enabled().unwrap_or(false) {
        return json_error(
            StatusCode::FORBIDDEN,
            "agent_access_disabled",
            "Agent 接入已关闭",
            None,
        );
    }
    if let Some(sp) = sync_policy.as_mut() {
        sp.normalize();
        if !sp.valid() {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "上报同步策略参数无效",
                None,
            );
        }
    }
    let allowed_sources = normalize_allowed_sources(requested_sources);
    let scope_refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
    let raw = mint_token();
    match state.store.create_token_with_sources(
        name,
        &raw,
        &scope_refs,
        body.client.trim(),
        via,
        &display_name,
        allowed_sources.clone(),
    ) {
        Ok(token_id) => {
            let saved_policy = if let Some(sp) = sync_policy {
                if let Err(err) = crate::policy::save_token_policy(&state.store, token_id, sp) {
                    return json_error(StatusCode::BAD_REQUEST, "invalid_input", &err, None);
                }
                let global = crate::policy::load_global_policy(&state.store)
                    .map(|(_, p)| p)
                    .unwrap_or_default();
                Some(crate::policy::token_sync_summary(&state.store, token_id, &global))
            } else {
                None
            };
            let attached = if !non_agent {
                let local_name = super::hub_name(&state).unwrap_or_else(|| "MemoBaton".to_string());
                match memobaton_core::center_agents::attach_local_token_to_agent(
                    &state.store,
                    &state.instance_id,
                    &local_name,
                    token_id,
                    requested_agent_id.as_deref(),
                ) {
                    Ok(res) => {
                        if res.is_some() {
                            super::centers::bump_center_state(&state, "agent.attach");
                        }
                        res
                    }
                    Err(e) => {
                        return json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None);
                    }
                }
            } else {
                None
            };
            audit_best_effort(&state, "owner", "token.create", name, "");
            let mut resp = json!({
                "ok": true,
                "name": name,
                "token": raw,
                "scopes": scopes,
                "allowed_sources": allowed_sources,
            });
            if let Some(sp) = saved_policy {
                resp["sync_policy"] = sp;
            }
            if let Some((aid, att_id)) = attached {
                resp["agent_id"] = json!(aid);
                resp["attachment_id"] = json!(att_id);
            }
            Json(resp).into_response()
        }
        Err(StoreError::InvalidGrant) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_grant", "请检查项目、来源与管理权限组合", None)
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("UNIQUE") {
                json_error(StatusCode::CONFLICT, "conflict", "令牌名称已存在", None)
            } else {
                json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &msg, None)
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RevokeTokenBody {
    name: String,
}

pub(super) async fn post_admin_tokens_revoke(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<RevokeTokenBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let name = body.name.trim();
    if name.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "缺少令牌名称", None);
    }
    if state.effective_require_token() {
        if let Ok(tokens) = state.store.list_tokens() {
            let active_owners: Vec<_> = tokens
                .iter()
                .filter(|t| t.revoked_at.is_none() && t.scopes.iter().any(|s| s == "owner"))
                .collect();
            if active_owners.len() == 1 && active_owners[0].name == name {
                return json_error(
                    StatusCode::CONFLICT,
                    "last_owner_token",
                    "开启令牌校验时不能吊销最后一个有效的 owner 令牌",
                    None,
                );
            }
        }
    }
    match state.store.revoke_token_id(name) {
        Ok(Some(id)) => {
            crate::oauth::forget_identity(&state, id);
            let _ = memobaton_core::center_agents::sync_local_token_revoke_to_group(&state.store, id);
            super::centers::bump_center_state(&state, "agent.revoke");
            audit_best_effort(&state, "owner", "token.revoke", name, "");
            Json(json!({ "ok": true, "name": name })).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到有效令牌", None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Default, Deserialize)]
struct PairRecorderBody {
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn post_admin_recorders_pair(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let parsed: PairRecorderBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PairRecorderBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(e) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    &format!("invalid JSON body: {e}"),
                    None,
                )
            }
        }
    };
    let name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("recorder-{}", &generate_uuid_v4()[..8]));
    let raw = mint_token();
    let scopes = vec!["transcript:write"];
    match state
        .store
        .insert_token_ex(&name, &raw, &scopes, "recorder", "pair-api", "")
    {
        Ok(_) => Json(json!({
            "ok": true,
            "name": name,
            "token": raw,
            "scopes": scopes,
        }))
        .into_response(),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("UNIQUE") {
                json_error(StatusCode::CONFLICT, "conflict", "录音设备名称已存在", None)
            } else {
                json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &msg, None)
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RequireTokenBody {
    require_token: bool,
}

pub(super) async fn post_admin_require_token(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<RequireTokenBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    if !body.require_token && state.require_token {
        return json_error(StatusCode::FORBIDDEN, "authentication_required", "当前监听或启动设置要求持续鉴权", None);
    }
    if body.require_token {
        match state.store.has_active_owner_token() {
            Ok(true) => {}
            Ok(false) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "owner_token_required",
                    "开启令牌校验前必须至少存在一个有效的 owner 令牌",
                    None,
                )
            }
            Err(e) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &e.to_string(),
                    None,
                )
            }
        }
    }
    match state
        .store
        .set_kv(KV_REQUIRE_TOKEN, if body.require_token { "true" } else { "false" })
    {
        Ok(()) => Json(json!({
            "ok": true,
            "require_token": state.effective_require_token(),
        }))
        .into_response(),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct UpdateTokenBody {
    scopes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    allowed_sources: Option<Option<Vec<String>>>,
    display_name: Option<String>,
    #[serde(default)]
    sync_policy: Option<crate::policy::TokenSyncPolicy>,
}

pub(super) async fn patch_admin_token(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(body): Json<UpdateTokenBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if body.scopes.as_ref().is_some_and(|list| {
        list.iter().any(|s| {
            matches!(
                s.trim(),
                "admin" | "agent:shared" | "memory:report" | "memory:cross_source"
            )
        })
    }) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "已移除普通 admin 与旧版共享 scope，请使用 owner 或 4 类目权限",
            None,
        );
    }
    let mut sync_policy = body.sync_policy;
    if let Some(sp) = sync_policy.as_mut() {
        sp.normalize();
        if !sp.valid() {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "上报同步策略参数无效",
                None,
            );
        }
    }
    match state.store.update_token_guarded(
        id,
        body.scopes,
        body.allowed_sources,
        body.display_name,
        state.effective_require_token(),
    ) {
        Ok(Some(token)) => {
            let sp_val = if let Some(sp) = sync_policy {
                match crate::policy::save_token_policy(&state.store, token.id, sp) {
                    Ok(saved) => serde_json::to_value(saved).ok(),
                    Err(err) => return json_error(StatusCode::BAD_REQUEST, "invalid_input", &err, None),
                }
            } else {
                None
            };
            let _ = memobaton_core::center_agents::sync_local_token_edit_to_group(
                &state.store,
                token.id,
                sp_val,
            );
            super::centers::bump_center_state(&state, "agent.update");
            let global = crate::policy::load_global_policy(&state.store)
                .map(|(_, p)| p)
                .unwrap_or_default();
            let token_id = token.id;
            let token_name = token.name.clone();
            let mut token_val = serde_json::to_value(token).unwrap_or_else(|_| json!({}));
            token_val["sync_policy"] =
                crate::policy::token_sync_summary(&state.store, token_id, &global);
            token_val["paused"] = json!(state.store.is_token_paused(token_id).unwrap_or(false));
            audit_best_effort(&state, &principal.name, "token.update", &token_name, "");
            Json(json!({ "token": token_val })).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到令牌", None),
        Err(StoreError::LastOwnerToken) => json_error(
            StatusCode::CONFLICT,
            "last_owner_token",
            "开启令牌校验时不能移除最后一个有效 owner 令牌的 owner 权限",
            None,
        ),
        Err(StoreError::InvalidGrant) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_grant", "请检查项目、来源与管理权限组合", None)
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None),
    }
}

pub(super) async fn post_admin_token_rotate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match state.store.rotate_token(id) {
        Ok(Some((token, new_token))) => {
            audit_best_effort(&state, &principal.name, "token.rotate", &token.name, "");
            Json(json!({ "token": token, "new_token": new_token })).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到有效令牌", None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn get_admin_connection_options(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let issuers = crate::oauth::issuers(&state);
    let mut group_centers = Vec::new();
    let local_public_urls = super::centers::local_public_urls(&state);
    let classify_url = |raw: &str, public_urls: &[String]| -> &'static str {
        let clean = raw.trim().trim_end_matches('/');
        if let Ok(u) = reqwest::Url::parse(clean) {
            let h = u.host_str().unwrap_or("");
            if memobaton_core::llm::is_loopback_host(h) {
                "loopback"
            } else if u.scheme() == "https" {
                if h.ends_with(".ts.net") {
                    if public_urls.iter().any(|p| p.trim_end_matches('/') == clean) {
                        "tailscale_funnel"
                    } else {
                        "tailscale_private"
                    }
                } else {
                    "public_https"
                }
            } else {
                "lan_http"
            }
        } else {
            "unknown"
        }
    };
    let local_urls: Vec<serde_json::Value> = {
        let mut urls = vec![format!("http://127.0.0.1:{}", state.port)];
        for u in state.effective_advertised_urls() {
            if !urls.contains(&u) {
                urls.push(u);
            }
        }
        urls.into_iter()
            .map(|u| json!({ "url": u, "kind": classify_url(&u, &local_public_urls) }))
            .collect()
    };
    group_centers.push(json!({
        "instance_id": state.instance_id,
        "display_name": super::hub_name(&state).unwrap_or_else(|| "MemoBaton".to_string()),
        "is_local": true,
        "online": true,
        "addresses": local_urls,
    }));
    for m in memobaton_core::centers::list_active_members(&state.store).unwrap_or_default() {
        // Never leak another center's loopback URL to Agent setup (V5).
        let peer_pub = m.public_urls;
        let peer_urls: Vec<serde_json::Value> = m
            .addresses
            .into_iter()
            .filter(|u| !m.rejected_addresses.contains(u))
            .filter(|u| classify_url(u, &peer_pub) != "loopback")
            .map(|u| {
                let kind = classify_url(&u, &peer_pub);
                json!({ "url": u, "kind": kind })
            })
            .collect();
        group_centers.push(json!({
            "member_id": m.member_id,
            "instance_id": m.instance_id,
            "display_name": m.display_name,
            "is_local": false,
            "online": m.consecutive_failures == 0 && m.last_exchange_at.is_some(),
            "last_seen_at": m.last_seen_at,
            "addresses": peer_urls,
        }));
    }
    Json(json!({
        "clients": crate::connect::supported_clients(),
        "agent_access": state.store.agent_access_enabled().unwrap_or(false),
        "mcp_http": state.plugins.is_enabled("mcp_http"),
        "mcp_stdio_bridge": state.plugins.is_enabled("mcp_http"),
        "skill_http": state.plugins.is_enabled("skill_api"),
        "oauth": !issuers.is_empty(),
        "oauth_issuers": issuers,
        "center_group_joined": memobaton_core::centers::get_group(&state.store).ok().flatten().is_some()
            && !memobaton_core::centers::is_detached_backup_copy(&state.store),
        "group_centers": group_centers,
        "scopes": [
            "project:read",
            "project:write",
            "commitments:read",
            "commitments:write",
            "activity:read",
            "activity:write",
            "profile:read",
            "profile:write",
            "transcript:read",
            "system:read",
            "review:manage",
            "delete:own"
        ],
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct ConnectionConfigBody {
    client: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    transport: Option<String>,
}

pub(super) async fn post_admin_connection_config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ConnectionConfigBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let default_url = format!("http://127.0.0.1:{}/mcp", state.port);
    let url = body
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_url);
    match crate::connect::render_client_config(&body.client, url, body.transport.as_deref()) {
        Ok(rendered) => Json(rendered).into_response(),
        Err(msg) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None),
    }
}
