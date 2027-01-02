//! HTTP route handlers for MemoBaton Core API contracts.

mod backups_sync;
pub mod centers;
mod console;
mod guided_settings;
mod health;
mod llm;
mod memories;
mod network_admin;
mod pairing_links;
mod plugins;
mod profile;
mod projects;
mod recordings;
mod resource_packs;
mod rules_admin;
mod todos;
mod tokens;
pub(crate) mod updates;
mod voice_context;
mod voiceprint;
mod web;

pub(crate) use memories::group_scene_hits;
pub(crate) use tokens::agent_preset;

use crate::tools::{
    get_skill_permissions, get_skill_tools, post_mcp, post_skill_call, post_skill_tool,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{middleware, Json, Router};
use chrono::Utc;
use memobaton_core::access::ReadPolicy;
use memobaton_core::handoff::HandoffError;
use memobaton_core::host::host_capabilities_value;
use memobaton_core::plugins::PluginActionError;
use memobaton_core::resources::{DownloadOptions, ResourceManifest};
use memobaton_core::store::{to_user_iso, Principal, StoreError};
use memobaton_core::{guided, network, ops, resources, semantic};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

const ERROR_HEADER: &str = "x-memobaton-error";
const RETRY_HEADER: &str = "x-memobaton-retry";
const ADMIN_HEADER: &str = "x-memobaton-admin";
const LEGACY_ADMIN_HEADER: &str = "x-memophin-admin";
const INSTANCE_HEADER: &str = "x-memobaton-instance-id";
const LEGACY_INSTANCE_HEADER: &str = "x-memophin-instance-id";

fn get_header_compat<'a>(headers: &'a HeaderMap, primary: &str, legacy: &str) -> Option<&'a HeaderValue> {
    headers.get(primary).or_else(|| headers.get(legacy))
}

fn has_admin_header(headers: &HeaderMap) -> bool {
    get_header_compat(headers, ADMIN_HEADER, LEGACY_ADMIN_HEADER)
        .and_then(|v| v.to_str().ok())
        == Some("1")
}

pub fn build_router(state: Arc<AppState>) -> Router {
    build_router_with_mobile(state, None)
}

pub fn build_router_with_mobile(state: Arc<AppState>, mobile_dir: Option<std::path::PathBuf>) -> Router {
    // Two 100k-character fields can exceed 2 MiB when JSON escapes surrogate pairs.
    let tool_limit = axum::extract::DefaultBodyLimit::max(3 * 1024 * 1024);
    Router::new()
        .route("/api/instance", get(instance_identity))
        .route("/api/status", get(get_status))
        .route("/api/core/status", get(get_core_status))
        .route("/api/core/runtime", get(get_core_runtime))
        .route("/api/core/low_power", post(post_low_power))
        .route("/api/admin/plugins", get(plugins::get_admin_plugins))
        .route("/api/admin/plugins/plan", post(plugins::post_admin_plugins_plan))
        .route(
            "/api/admin/plugins/{id}/config",
            get(plugins::get_admin_plugin_config).put(plugins::put_admin_plugin_config),
        )
        .route(
            "/api/admin/plugins/{id}/{action}",
            post(plugins::post_admin_plugin_action),
        )
        .route("/api/admin/semantic/reindex", post(post_admin_semantic_reindex))
        .route("/api/admin/transcription/failures", get(transcription_failures))
        .route("/api/admin/transcription/{id}/retry", post(retry_transcription))
        .route("/api/admin/settings", get(get_admin_settings).put(put_admin_settings))
        .route("/api/admin/rules/check", post(rules_admin::check_rule_update))
        .route("/api/admin/rules", get(rules_admin::get_admin_rules).put(rules_admin::put_admin_rules))
        .route("/api/admin/health", get(health::get_admin_health))
        .route("/api/admin/health/{id}/respond", post(health::post_admin_health_respond))
        .route("/api/admin/audit", get(health::get_admin_audit))
        .route("/api/admin/listening/sources", get(recordings::list_intake_sources).post(recordings::pause_intake_source))
        .route("/api/admin/listening/pause", post(recordings::post_admin_listening_pause))
        .route("/api/admin/devices", get(recordings::get_admin_devices).post(recordings::post_admin_devices))
        .route(
            "/api/admin/devices/{id}",
            patch(recordings::patch_admin_device).delete(recordings::delete_admin_device),
        )
        .route("/api/admin/voiceprint", get(voiceprint::get_admin_voiceprint))
        .route("/api/admin/voiceprint/history", post(voiceprint::post_history))
        .route("/api/admin/voiceprint/enroll", post(voiceprint::post_admin_voiceprint_enroll))
        .route("/api/admin/voiceprint/forget", post(voiceprint::post_admin_voiceprint_forget))
        .route("/api/admin/voiceprint/pending", get(voiceprint::get_admin_voiceprint_pending))
        .route("/api/admin/voiceprint/profiles/{id}/audio", get(voiceprint::get_profile_voice_audio))
        .route("/api/admin/voiceprint/pending/{id}/audio", get(voiceprint::get_pending_voice_audio))
        .route("/api/admin/voiceprint/pending/{id}", post(voiceprint::post_admin_voiceprint_pending_resolve))
        .route(
            "/api/admin/guided-settings",
            get(guided_settings::get_admin_guided_settings).put(guided_settings::put_admin_guided_settings),
        )
        .route(
            "/api/admin/todo-sources",
            get(todos::get_sources).put(todos::put_source),
        )
        .route("/api/admin/watchlist", get(guided_settings::get_admin_watchlist))
        .route(
            "/api/admin/watchlist/{id}/dismiss",
            post(guided_settings::post_admin_watchlist_dismiss),
        )
        .route("/api/admin/network/status", get(network_admin::get_admin_network_status))
        .route(
            "/api/admin/network/advertised",
            post(network_admin::post_admin_network_advertised),
        )
        .route("/api/admin/network/funnel", post(network_admin::post_admin_network_funnel))
        .route("/api/admin/network/lan-access", post(network_admin::post_admin_network_lan_access))
        .route("/api/centers/invite/preview", post(centers::post_center_invite_preview))
        .route("/api/centers/invite/claim", post(centers::post_center_invite_claim))
        .route("/api/centers/exchange", post(centers::post_center_exchange))
        .route("/api/centers/organize/coord", post(centers::post_center_organize_coord))
        .route("/api/centers/media/fetch", post(centers::post_center_media_fetch))
        .route("/api/centers/media/receive", post(centers::post_center_media_receive))
        .route("/api/centers/asr/process", post(centers::post_center_asr_process))
        .route("/api/centers/capture/control", post(centers::post_center_capture_control))
        .route("/api/admin/centers", get(centers::get_admin_centers))
        .route("/api/admin/centers/invites", post(centers::post_admin_center_invites))
        .route("/api/admin/centers/invites/{id}", delete(centers::delete_admin_center_invite))
        .route("/api/admin/centers/join/preview", post(centers::post_admin_center_join_preview))
        .route("/api/admin/centers/join", post(centers::post_admin_center_join))
        .route("/api/admin/centers/sync", post(centers::post_admin_center_sync))
        .route("/api/admin/centers/wake", post(centers::post_admin_center_wake))
        .route(
            "/api/admin/centers/sync-settings",
            get(centers::get_admin_center_sync_settings).put(centers::put_admin_center_sync_settings),
        )
        .route("/api/admin/centers/config/restore", post(centers::post_admin_center_config_restore))
        .route(
            "/api/admin/centers/asr-delegate",
            get(centers::get_admin_asr_delegate).put(centers::put_admin_asr_delegate),
        )
        .route(
            "/api/admin/centers/capture-control-policy",
            get(centers::get_admin_capture_control_policy).put(centers::put_admin_capture_control_policy),
        )
        .route("/api/admin/centers/media/copy", post(centers::post_admin_center_media_copy))
        .route(
            "/api/admin/centers/members/{member_id}/capture-control",
            post(centers::post_admin_center_capture_control),
        )
        .route(
            "/api/admin/centers/members/{member_id}/addresses",
            post(centers::post_admin_center_member_addresses),
        )
        .route("/api/admin/centers/members/{member_id}", delete(centers::delete_admin_center_member))
        .route("/api/admin/centers/agents", get(centers::get_admin_center_agents))
        .route(
            "/api/admin/centers/agents/{agent_id}",
            patch(centers::patch_admin_center_agent).delete(centers::delete_admin_center_agent),
        )
        .route(
            "/api/admin/centers/agents/{agent_id}/attachments/{attachment_id}",
            delete(centers::delete_admin_center_agent_attachment),
        )
        .route("/api/admin/desktop/setup", post(centers::post_admin_desktop_setup))
        .route("/api/recordings/endpoints", get(centers::get_recording_endpoints))
        .route("/api/admin/features/prepare", post(post_admin_features_prepare))
        .route("/api/admin/tokens", get(tokens::get_admin_tokens).post(tokens::post_admin_tokens))
        .route("/api/admin/tokens/{id}", patch(tokens::patch_admin_token))
        .route("/api/admin/tokens/{id}/rotate", post(tokens::post_admin_token_rotate))
        .route("/api/admin/tokens/revoke", post(tokens::post_admin_tokens_revoke))
        .route("/api/admin/connections/options", get(tokens::get_admin_connection_options))
        .route("/api/admin/connections/config", post(tokens::post_admin_connection_config))
        .route("/api/admin/recorders/pair", post(tokens::post_admin_recorders_pair))
        .route(
            "/api/admin/pairing-links",
            get(pairing_links::get_admin_pairing_links).post(pairing_links::post_admin_pairing_links),
        )
        .route("/api/admin/pairing-links/{id}", delete(pairing_links::delete_admin_pairing_link))
        .route("/api/pair/preview", get(pairing_links::get_pair_preview))
        .route("/api/pair/claim", post(pairing_links::post_pair_claim))
        .route(
            "/api/admin/console-launch-ticket",
            post(console::post_admin_console_launch_ticket),
        )
        .route("/api/auth/console-launch", post(console::post_auth_console_launch))
        .route(
            "/api/admin/remote-console-ticket",
            post(console::post_admin_remote_console_ticket),
        )
        .route(
            "/api/auth/remote-console-launch",
            post(console::post_auth_remote_console_launch),
        )
        .route("/api/admin/resources", get(resource_packs::get_admin_resources))
        .route("/api/admin/resources/catalog", get(resource_packs::get_admin_resources_catalog))
        .route("/api/admin/resources/jobs", get(resource_packs::get_admin_resources_jobs))
        .route("/api/admin/resources/check", post(resource_packs::post_admin_resources_check))
        .route(
            "/api/admin/resources/install",
            post(resource_packs::post_admin_resources_install)
                .layer(axum::extract::DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/admin/resources/download",
            post(resource_packs::post_admin_resources_download),
        )
        .route(
            "/api/admin/resources/{id}/rollback",
            post(resource_packs::post_admin_resources_rollback),
        )
        .route(
            "/api/admin/resources/{id}/{version}",
            delete(resource_packs::delete_admin_resources_version),
        )
        .route(
            "/api/admin/access/require_token",
            post(tokens::post_admin_require_token),
        )
        .route("/api/admin/hub-name", post(post_hub_name))
        .route("/api/admin/llm", get(llm::get_admin_llm).post(llm::post_admin_llm))
        .route("/api/admin/llm/disable", post(llm::post_admin_llm_disable))
        .route("/api/admin/cloud-speech/models", post(recordings::cloud_models))
        .route("/api/admin/cloud-speech/test", post(recordings::test_cloud_speech))
        .route("/api/admin/llm/models", post(llm::post_admin_llm_models))
        .route("/api/admin/llm/test", post(llm::post_admin_llm_test))
        .route("/api/admin/organize", get(llm::get_admin_organize).post(llm::post_admin_organize))
        .route("/api/admin/organize/review", post(voice_context::post_admin_organize_review))
        .route(
            "/api/admin/people",
            get(voice_context::get_admin_people).put(voice_context::put_admin_people),
        )
        .route(
            "/api/admin/people/{id}",
            delete(voice_context::delete_admin_person),
        )
        .route(
            "/api/admin/glossary",
            get(voice_context::get_admin_glossary).put(voice_context::put_admin_glossary),
        )
        .route(
            "/api/admin/glossary/{id}",
            delete(voice_context::delete_admin_glossary),
        )
        .route("/api/admin/ask", post(llm::post_admin_ask))
        .route("/api/admin/backups", get(backups_sync::get_admin_backups))
        .route("/api/admin/backups/create", post(backups_sync::post_admin_backups_create))
        .route("/api/admin/backups/verify", post(backups_sync::post_admin_backups_verify))
        .route("/api/admin/updates/status", get(updates::get_admin_updates_status))
        .route("/api/admin/updates/check", post(updates::post_admin_updates_check))
        .route("/api/admin/updates/install", post(updates::post_admin_updates_install))
        .route("/api/projects", get(projects::get_projects).post(projects::post_projects))
        .route("/api/projects/resolve", post(projects::post_projects_resolve))
        .route("/api/projects/merge", post(projects::post_projects_merge))
        .route("/api/projects/merges/{id}/undo", post(projects::post_projects_merge_undo))
        .route("/api/projects/{id}", get(projects::get_project_detail).patch(projects::patch_project))
        .route("/api/projects/{id}/bindings", post(projects::post_project_binding))
        .route("/api/projects/{id}/bindings/{binding_id}", delete(projects::delete_project_binding))
        .route("/api/projects/{id}/turns", get(projects::get_project_turns))
        .route("/api/projects/{id}/sessions", get(projects::get_project_sessions_route))
        .route("/api/projects/{id}/organize", post(projects::post_project_organize))
        .route("/api/todos", get(todos::get_todos).post(todos::post_todos))
        .route("/api/todos/suggestions", post(todos::review_todo_suggestion))
        .route("/api/todos/{id}", patch(todos::patch_todo))
        .route("/api/recordings/status", get(recordings::get_recordings_status))
        .route("/api/recordings/voice-sample/profiles", get(voiceprint::get_sample_profiles))
        .route("/api/recordings/voice-sample", get(recordings::get_voice_sample_text).post(recordings::post_voice_sample))
        .route("/api/recordings/prepare", post(recordings::post_recordings_prepare))
        .route("/api/recordings", post(recordings::post_recordings))
        .route("/api/recordings/{id}", delete(recordings::delete_recording))
        .route("/api/recordings/{id}/audio", get(recordings::get_recording_audio))
        .route(
            "/api/recordings/{id}/retranscribe",
            post(recordings::post_recording_retranscribe),
        )
        .route("/api/segments", get(memories::get_segments))
        .route("/api/segments/{id}", patch(memories::patch_segment))
        .route("/api/segments/{id}/audio", get(recordings::get_segment_audio))
        .route("/api/memories", get(memories::get_memories))
        .route("/api/memories/search", get(memories::get_memories_search))
        .route("/api/memories/recent-focus", get(voice_context::get_recent_focus))
        .route("/api/commitments/reviews", get(voice_context::get_commitment_reviews))
        .route("/api/profile", get(profile::get_profile))
        .route("/api/profile/facts", post(profile::post_profile_fact))
        .route("/api/profile/facts/{id}", delete(profile::delete_profile_fact))
        .route("/api/admin/profile/synthesize", post(profile::post_admin_profile_synthesize))
        .route("/api/admin/conversations/delete", post(memories::post_admin_conversations_delete))
        .route(
            "/api/memories/{id}",
            get(memories::get_memory_detail).patch(memories::patch_memory).delete(memories::delete_memory),
        )
        .route("/api/memories/{id}/restore", post(memories::post_memory_restore))
        .route("/api/memories/{id}/share", post(memories::share_scene))
        .route("/api/memories/{id}/voice-review", get(memories::voice_review_state).post(memories::review_voice_summary))
        .route("/api/memories/{id}/history", get(memories::get_memory_history))
        .route("/api/memories/{id}/revert", post(memories::post_memory_revert))
        .route("/mcp", post(post_mcp).layer(tool_limit.clone()))
        .route("/.well-known/oauth-protected-resource/mcp", get(crate::oauth::protected))
        .route("/.well-known/oauth-protected-resource", get(crate::oauth::protected))
        .route("/.well-known/oauth-authorization-server", get(crate::oauth::metadata))
        .route("/api/admin/oauth/clients", get(get_admin_oauth_clients).post(crate::oauth::register))
        .route("/api/admin/oauth/clients/{id}", delete(delete_admin_oauth_client))
        .route("/api/admin/oauth/consent/{handle}", get(crate::oauth::dynamic::lookup).post(crate::oauth::dynamic::decide))
        .route("/oauth/register", post(crate::oauth::dynamic::register).layer(axum::extract::DefaultBodyLimit::max(32 * 1024)))
        .route("/oauth/authorize", get(crate::oauth::consent).post(crate::oauth::approve))
        .route("/oauth/token", post(crate::oauth::exchange))
        .route("/api/context/{tool_name}", post(crate::tools::context_call).layer(tool_limit.clone()))
        .route("/api/admin/agents/access", get(get_agent_access).post(save_agent_access))
        .route("/api/admin/agents/activity", get(crate::activity::status))
        .route("/api/admin/agents/policy", get(get_policy).post(save_policy))
        .route("/api/skill/tools", get(get_skill_tools))
        .route("/api/skill/permissions", get(get_skill_permissions))
        .route("/api/skill/tools/{tool_name}", post(post_skill_tool).layer(tool_limit.clone()))
        .route("/api/skill/call", post(post_skill_call).layer(tool_limit.clone()))
        .fallback(move |state, req| web::static_web_fallback(state, req, mobile_dir))
        .layer(middleware::from_fn_with_state(state.clone(), request_boundary))
        .with_state(state)
}

const HUB_NAME: &str = "hub.display_name";

pub(crate) fn hub_name(state: &AppState) -> Option<String> {
    state.store.get_kv(HUB_NAME).ok().flatten()
}

async fn post_hub_name(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let name = body["name"].as_str().unwrap_or_default().trim();
    if name.is_empty() || name.encode_utf16().count() > 64 || name.chars().any(char::is_control) {
        return json_error(StatusCode::BAD_REQUEST, "invalid_hub_name", "中心名称无效", None);
    }
    match state.store.set_kv(HUB_NAME, name) {
        Ok(()) => {
            centers::bump_center_state(&state, "hub_name");
            Json(json!({"hub_name": name})).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "无法保存中心名称", None),
    }
}

// Preflight for the native recorder. Never expose capabilities, counts or credentials here.
async fn instance_identity(State(state): State<Arc<AppState>>) -> Response {
    if state.instance_id.is_empty() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    ([("cache-control", "no-store")], Json(json!({"instance_id": state.instance_id}))).into_response()
}

async fn request_boundary(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let deny = || json_error(StatusCode::FORBIDDEN, "origin_denied", "请求来源未获允许", None);
    for key in [
        "host",
        "origin",
        "authorization",
        "x-memobaton-recorder",
        INSTANCE_HEADER,
        LEGACY_INSTANCE_HEADER,
    ] {
        if headers.get_all(key).iter().count() > 1 {
            return deny();
        }
    }
    let eff_require_token = state.effective_require_token();
    let host = headers.get("host").and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().authority().map(|a| a.as_str()));
    if let Some(host) = host {
        let Ok(authority) = host.parse::<axum::http::uri::Authority>() else { return deny() };
        let req_host = authority.host().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let advertised_hosts = if eff_require_token {
            network::advertised_hostnames(&state.effective_advertised_urls())
        } else {
            Vec::new()
        };
        let host_allowed_by_advertised = advertised_hosts.iter().any(|h| h == &req_host);
        if host.contains('@')
            || (memobaton_core::llm::is_loopback_host(&state.host_bind)
                && !memobaton_core::llm::is_loopback_host(authority.host())
                && !host_allowed_by_advertised)
        {
            return deny();
        }
        if let Some(origin) = headers.get("origin") {
            let Ok(origin) = origin.to_str() else { return deny() };
            if !origin.eq_ignore_ascii_case(&format!("http://{host}"))
                && !(eff_require_token && origin.eq_ignore_ascii_case(&format!("https://{host}")))
            {
                return deny();
            }
        }
    } else if headers.contains_key("origin") || headers.contains_key("host")
        || req.extensions().get::<ConnectInfo<std::net::SocketAddr>>().is_some() {
        return deny();
    }
    if let Some(expected) = get_header_compat(headers, INSTANCE_HEADER, LEGACY_INSTANCE_HEADER) {
        if state.instance_id.is_empty() || expected.as_bytes() != state.instance_id.as_bytes() {
            return json_error(StatusCode::CONFLICT, "instance_mismatch", "目标实例已变化，请重新连接", None);
        }
    }
    let path = req.uri().path();
    let consent_page = path == "/oauth-consent";
    let top_level_document_navigation = req.method() == axum::http::Method::GET
        && headers.get("sec-fetch-mode").is_some_and(|v| v == "navigate")
        && headers.get("sec-fetch-dest").is_some_and(|v| v == "document");
    let spa_entry_page = matches!(
        path,
        "/" | "/index.html" | "/mobile" | "/mobile/" | "/mobile/index.html"
    );
    // Top-level browser navigations to the SPA shell (e.g. clicking a target-hub
    // Agent setup link from another center) and OAuth consent pages carry
    // cross-site/same-site Sec-Fetch-Site headers. Keep the exception strictly
    // off all /api/*, /mcp, writes, subresources, and cross-origin fetches.
    let allowed_navigation = (req.method() == axum::http::Method::GET && path == "/oauth/authorize")
        || (top_level_document_navigation && (consent_page || spa_entry_page));
    if (!allowed_navigation && headers.get("sec-fetch-site").is_some_and(|v| v != "same-origin" && v != "none"))
        || (!eff_require_token && ["forwarded", "x-forwarded-for", "x-real-ip", "x-forwarded-host"].iter().any(|k| headers.contains_key(*k))) {
        return deny();
    }
    // Transport endpoints also accept owner/device credentials or no
    // bearer at all. Keep OAuth client inventory and revocation available.
    let agent_endpoint = path == "/mcp" || path.starts_with("/api/skill/")
        || path.starts_with("/.well-known/oauth-") || path.starts_with("/oauth/")
        || consent_page || path.starts_with("/api/admin/oauth/consent/")
        || path == "/api/admin/connections/config"
        || (req.method() == axum::http::Method::POST && path == "/api/admin/oauth/clients");
    if agent_endpoint && !state.store.agent_access_enabled().unwrap_or(false) {
        return json_error(StatusCode::FORBIDDEN, "agent_access_disabled", "Agent 接入已关闭", None);
    }
    let mut response = next.run(req).await;
    if consent_page {
        let headers = response.headers_mut();
        headers.insert("content-security-policy", HeaderValue::from_static("frame-ancestors 'none'; base-uri 'none'; form-action 'self'"));
        headers.insert("referrer-policy", HeaderValue::from_static("same-origin"));
        headers.insert("cache-control", HeaderValue::from_static("no-store"));
    }
    response
}

fn json_error(status: StatusCode, code: &str, message: &str, error_header: Option<&str>) -> Response {
    let retry = status.is_server_error() && !matches!(code, "recording_paused" | "recording_disabled");
    let body = json!({
        "error": message,
        "code": code,
        "retry": retry,
    });
    let mut resp = (status, Json(body)).into_response();
    let hdr = error_header.unwrap_or(code);
    if let Ok(val) = HeaderValue::from_str(hdr) {
        resp.headers_mut().insert(ERROR_HEADER, val);
    }
    if !retry && status.is_client_error() {
        resp.headers_mut()
            .insert(RETRY_HEADER, HeaderValue::from_static("no"));
    }
    resp
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get("authorization")?.to_str().ok()?;
    let (scheme, value) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = value.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn has_auth_header(headers: &HeaderMap) -> bool {
    headers.contains_key("authorization")
}

/// Resolve an optional principal for read endpoints.
/// When `require_token` is true (or Authorization header is present), a valid token with read scope is required.
fn resolve_read_auth(
    state: &AppState,
    headers: &HeaderMap,
    allow_anonymous: bool,
) -> Result<Option<Principal>, Response> {
    if has_auth_header(headers) {
        let Some(token) = extract_bearer(headers) else {
            return Err(json_error(
                StatusCode::UNAUTHORIZED,
                "token_required",
                "需要有效的 Bearer 令牌",
                None,
            ));
        };
        let principal = state
            .store
            .verify_token(token)
            .map_err(|e| json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None))?
            .ok_or_else(|| {
                json_error(
                    StatusCode::UNAUTHORIZED,
                    "token_required",
                    "令牌无效或已吊销",
                    None,
                )
            })?;
        if !principal.can_read_memories()
            && !principal.can_read_transcripts()
            && !principal.can_read_commitments()
            && !principal.can_read_system()
        {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "令牌没有读取权限",
                None,
            ));
        }
        return Ok(Some(principal));
    }

    if state.effective_require_token() && !allow_anonymous {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要 Bearer 令牌",
            None,
        ));
    }
    Ok(None)
}

/// Resolve owner auth for admin routes.
/// On write (`require_admin_header=true`), `X-MemoBaton-Admin: 1` (or legacy `X-Memophin-Admin: 1`) is always required.
pub(crate) fn resolve_owner_auth(
    state: &AppState,
    headers: &HeaderMap,
    require_admin_header: bool,
) -> Result<Option<Principal>, Response> {
    let principal = if has_auth_header(headers) {
        let Some(token) = extract_bearer(headers) else {
            return Err(json_error(
                StatusCode::UNAUTHORIZED,
                "token_required",
                "需要有效的 Bearer 令牌",
                None,
            ));
        };
        let found = state
            .store
            .verify_token(token)
            .map_err(|e| json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None))?
            .ok_or_else(|| {
                json_error(
                    StatusCode::UNAUTHORIZED,
                    "token_required",
                    "令牌无效或已吊销",
                    None,
                )
            })?;
        if !found.is_owner() {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "此操作需要 owner 权限",
                None,
            ));
        }
        Some(found)
    } else if state.effective_require_token() {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要 owner 令牌",
            None,
        ));
    } else {
        None
    };

    if require_admin_header && !has_admin_header(headers) {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "csrf_header_missing",
            "缺少 X-MemoBaton-Admin: 1 请求头",
            None,
        ));
    }

    Ok(principal)
}

fn build_runtime_json(state: &AppState, policy: &ReadPolicy) -> Value {
    let plugins = state.plugins.report();
    let dyn_host = state.dynamic_host_capabilities();
    let host_val = host_capabilities_value(&dyn_host);
    let counts = state.store.counts_for_policy(policy).ok();
    let schema_version = state.store.schema_version().unwrap_or(0);
    let req_tok = state.effective_require_token();
    let llm_ready = state.is_llm_configured();
    let advertised = state.effective_advertised_urls();
    json!({
        "kind": "memobaton-core",
        "ready": true,
        "transport": "axum-http",
        "runtime": "rust",
        "instance_id": state.instance_id,
        "version": state.version,
        "core_version": state.version,
        "release_version": memobaton_core::RELEASE_VERSION,
        "web_build": updates::current_web_build(state, "web"),
        "mobile_build": updates::current_web_build(state, "mobile"),
        "update_capabilities": updates::update_capabilities_json(state),
        "schema_version": schema_version,
        "read_only_db": state.store.read_only,
        "loopback_url": format!("http://127.0.0.1:{}", state.port),
        "advertised_urls": advertised,
        "external_access": state.external_access,
        "require_token": req_tok,
        "model_configured": {
            "ask": llm_ready,
            "organize": llm_ready,
            "summary": llm_ready,
        },
        "port": state.port,
        "counts": counts,
        "host": host_val,
        "host_capabilities": host_val,
        "selected": plugins.selected,
        "selected_features": plugins.selected,
        "background_tasks": plugins.background_tasks,
        "paused_tasks": plugins.paused_tasks,
        "low_power": plugins.low_power,
        "access": {
            "require_token": req_tok,
            "capture_http": state.plugins.is_enabled("capture_http"),
            "mcp_http": state.plugins.is_enabled("mcp_http"),
            "skill_api": state.plugins.is_enabled("skill_api"),
        }
    })
}

pub(crate) fn build_status_json(state: &AppState, policy: &ReadPolicy) -> Value {
    let plugins = state.plugins.report();
    let counts = state.store.counts_for_policy(policy).ok();
    let req_tok = state.effective_require_token();
    let llm_ready = state.is_llm_configured();
    let dyn_host = state.dynamic_host_capabilities();
    let mut host_val = host_capabilities_value(&dyn_host);
    if let Some(obj) = host_val.as_object_mut() {
        obj.insert("loopback_url".to_string(), json!(format!("http://127.0.0.1:{}", state.port)));
        obj.insert("advertised_urls".to_string(), json!(state.effective_advertised_urls()));
        obj.insert("external_access".to_string(), json!(state.external_access));
        obj.insert("low_power".to_string(), json!(plugins.low_power));
        obj.insert("paused_tasks".to_string(), json!(plugins.paused_tasks));
    }
    let now = Utc::now();
    json!({
        "version": state.version,
        "core_version": state.version,
        "release_version": memobaton_core::RELEASE_VERSION,
        "web_build": updates::current_web_build(state, "web"),
        "mobile_build": updates::current_web_build(state, "mobile"),
        "update_capabilities": updates::update_capabilities_json(state),
        "runtime": "rust",
        "hub_name": hub_name(state),
        "instance_id": state.instance_id,
        "ok": true,
        "now": to_user_iso(now),
        "selected": plugins.selected,
        "serve": {
            "running": true,
            "version": state.version,
            "listen": format!("{}:{}", state.host_bind, state.port),
        },
        "counts": counts,
        "host": host_val,
        "host_capabilities": host_val,
        "advertised_urls": state.effective_advertised_urls(),
        "external_access": state.external_access,
        "model_configured": {
            "ask": llm_ready,
            "organize": llm_ready,
            "summary": llm_ready,
        },
        "access": {
            "require_token": req_tok,
            "capture_http": state.plugins.is_enabled("capture_http"),
            "mcp_http": state.plugins.is_enabled("mcp_http"),
            "skill_api": state.plugins.is_enabled("skill_api"),
        },
        "low_power": plugins.low_power,
        "background_tasks": plugins.background_tasks,
        "paused_tasks": plugins.paused_tasks,
        "network_enabled": state.plugins.is_enabled("capture_http"),
        "schema_version": state.store.schema_version().unwrap_or(0),
        "read_only_db": state.store.read_only,
        "require_token": req_tok,
    })
}

async fn get_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    Json(build_status_json(&state, &policy)).into_response()
}

async fn get_core_runtime(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    Json(build_runtime_json(&state, &policy)).into_response()
}

async fn get_core_status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    let req_tok = state.effective_require_token();
    let llm_ready = state.is_llm_configured();
    Json(json!({
        "instance_id": state.instance_id,
        "require_token": req_tok,
        "external_access": state.external_access,
        "advertised_urls": state.effective_advertised_urls(),
        "model_configured": {
            "ask": llm_ready,
            "organize": llm_ready,
            "summary": llm_ready,
        },
        "status": build_status_json(&state, &policy),
        "runtime": build_runtime_json(&state, &policy),
        "plugins": state.plugins.manifests(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
struct LowPowerBody {
    low_power: Option<bool>,
    enabled: Option<bool>,
}

async fn post_low_power(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LowPowerBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let Some(enabled) = body.low_power.or(body.enabled) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "expected boolean field `low_power` or `enabled`",
            None,
        );
    };
    match state.plugins.set_low_power(enabled) {
        Ok(status) => {
            if !enabled && state.plugins.is_enabled("transcription") {
                *state.recording_prepare_last.lock().unwrap() = None;
                maybe_trigger_implicit_recording_prepare(&state);
            }
            Json(status).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

async fn get_admin_settings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(settings_snapshot(&state)).into_response()
}

pub(crate) fn settings_snapshot(state: &AppState) -> Value {
    let report = state.plugins.report();
    let listening = ops::get_listening_status(&state.store).ok();
    let semantic_cfg = state
        .plugins
        .get_plugin_config("semantic")
        .unwrap_or_else(|_| json!({}));
    let dyn_host = state.dynamic_host_capabilities();
    json!({
        "version": state.version,
        "core_version": state.version,
        "release_version": memobaton_core::RELEASE_VERSION,
        "web_build": updates::current_web_build(state, "web"),
        "mobile_build": updates::current_web_build(state, "mobile"),
        "update_capabilities": updates::update_capabilities_json(state),
        "runtime": "rust",
        "settings_version": 1,
        "low_power": report.low_power,
        "organize_settle_secs": state.organizer.settle_secs(),
        "listening": listening,
        "semantic": semantic_cfg,
        "host": host_capabilities_value(&dyn_host),
        "plugins": {
            "host": host_capabilities_value(&dyn_host),
            "components": report.components,
            "selected": report.selected,
            "enabled": report.enabled,
            "disabled": report.disabled,
        },
        "access": {
            "require_token": state.effective_require_token(),
            "capture_http": state.plugins.is_enabled("capture_http"),
            "mcp_http": state.plugins.is_enabled("mcp_http"),
            "skill_api": state.plugins.is_enabled("skill_api"),
        },
        "llm": state.organizer.llm_status_snapshot(),
    })
}

async fn get_agent_access(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) { return resp; }
    match state.store.agent_access_enabled() {
        Ok(enabled) => Json(json!({ "enabled": enabled })).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct AgentAccess {
    enabled: bool,
}

async fn save_agent_access(
    State(state): State<Arc<AppState>>, headers: HeaderMap, Json(access): Json<AgentAccess>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) { return resp; }
    match state.store.set_kv(memobaton_core::store::KV_AGENT_ACCESS, &access.enabled.to_string()) {
        Ok(()) => Json(access).into_response(),
        Err(StoreError::ReadOnly) => json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn get_policy(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) { return resp; }
    match state.store.get_kv(crate::policy::KEY) {
        Ok(None) => Json(crate::policy::Policy::default()).into_response(),
        Ok(Some(v)) => match serde_json::from_str::<crate::policy::Policy>(&v) {
            Ok(policy) => Json(policy).into_response(),
            Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn save_policy(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(policy): Json<crate::policy::Policy>) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) { return resp; }
    if !policy.valid() { return json_error(StatusCode::BAD_REQUEST, "invalid_input", "无效的同步策略", None); }
    match state.store.set_kv(crate::policy::KEY, &json!(policy).to_string()) {
        Ok(()) => Json(policy).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn transcription_failures(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) { return resp; }
    match state.store.failed_transcriptions() {
        Ok(items) => Json(json!({"items":items})).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn retry_transcription(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    if id <= 0 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "录音编号无效",
            None,
        );
    }
    match state.store.retry_transcription(id) {
        Ok(queued) => {
            if queued {
                state.plugins.notify_transcription_queue();
            }
            Json(json!({"queued":queued})).into_response()
        }
        Err(StoreError::Sqlite(m)) if m.starts_with("conflict:") => {
            json_error(StatusCode::CONFLICT, "segment_protected", &m, None)
        }
        Err(StoreError::ReadOnly) => StatusCode::CONFLICT.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Shared auth, audit, and error helpers for Wave 2 routes
// ---------------------------------------------------------------------------

fn local_anonymous_owner() -> Principal {
    Principal {
        id: 0,
        name: "local-anonymous".to_string(),
        scopes: vec!["owner".to_string()],
        client: "desktop-console".to_string(),
        allowed_sources: None,
    }
}

fn resolve_actor_principal(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Principal, Response> {
    if let Some(p) = resolve_read_auth(state, headers, false)? {
        Ok(p)
    } else {
        Ok(local_anonymous_owner())
    }
}

fn resolve_owner_principal(
    state: &AppState,
    headers: &HeaderMap,
    require_admin_header: bool,
) -> Result<Principal, Response> {
    if let Some(p) = resolve_owner_auth(state, headers, require_admin_header)? {
        Ok(p)
    } else {
        Ok(local_anonymous_owner())
    }
}

fn require_admin_header_only(headers: &HeaderMap) -> Result<(), Response> {
    if !has_admin_header(headers) {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "csrf_header_missing",
            "缺少 X-MemoBaton-Admin: 1 请求头",
            None,
        ));
    }
    Ok(())
}

pub(crate) fn audit_best_effort(state: &AppState, actor: &str, action: &str, target: &str, detail: &str) {
    if !state.store.read_only {
        let _ = ops::append_audit_log(&state.store, actor, action, target, detail);
    }
}

fn map_handoff_error(err: HandoffError) -> Response {
    match err {
        HandoffError::Invalid(msg) => json_error(StatusCode::BAD_REQUEST, "invalid_input", msg, None),
        HandoffError::Forbidden => json_error(StatusCode::FORBIDDEN, "permission_denied", "无权访问", None),
        HandoffError::Conflict => json_error(StatusCode::CONFLICT, "conflict", "消息内容或记录版本冲突", None),
        HandoffError::Storage(e) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "storage_error", &e.to_string(), None)
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct SemanticReindexBody {
    max_batch: Option<usize>,
}

async fn post_admin_semantic_reindex(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    if !state.plugins.is_enabled("semantic") {
        return json_error(
            StatusCode::CONFLICT,
            "plugin_disabled",
            "语义向量插件未启用",
            None,
        );
    }
    let parsed: SemanticReindexBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        SemanticReindexBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(e) => {
                return json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None);
            }
        }
    };
    let max_batch = parsed.max_batch.unwrap_or(semantic::DEFAULT_BATCH_SIZE).clamp(1, 500);
    match state.semantic.index_pending(&state.store, max_batch) {
        Ok(report) => Json(report).into_response(),
        Err(msg) => json_error(StatusCode::BAD_REQUEST, "semantic_error", &msg, None),
    }
}

#[derive(Debug, Default, Deserialize)]
struct UpdateSettingsBody {
    organize_settle_secs: Option<u64>,
    low_power: Option<bool>,
    listening_paused: Option<bool>,
    listening_paused_reason: Option<String>,
    semantic: Option<Value>,
}

async fn put_admin_settings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpdateSettingsBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Some(secs) = body.organize_settle_secs {
        if secs > 3600 {
            return json_error(StatusCode::BAD_REQUEST, "invalid_input", "organize_settle_secs 超出范围", None);
        }
        state.organizer.set_settle_secs(secs);
    }
    if let Some(lp) = body.low_power {
        if let Err(e) = state.plugins.set_low_power(lp) {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None);
        }
        if !lp && state.plugins.is_enabled("transcription") {
            *state.recording_prepare_last.lock().unwrap() = None;
            maybe_trigger_implicit_recording_prepare(&state);
        }
    }
    if let Some(paused) = body.listening_paused {
        let reason = body
            .listening_paused_reason
            .as_deref()
            .filter(|s| !s.trim().is_empty());
        if let Err(e) = ops::set_listening_paused(&state.store, paused, reason) {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None);
        }
        audit_best_effort(
            &state,
            &principal.name,
            if paused { "listening.pause" } else { "listening.resume" },
            "recording",
            reason.unwrap_or(""),
        );
    }
    if let Some(sem_cfg) = body.semantic {
        if let Err(e) = state.plugins.set_plugin_config("semantic", sem_cfg) {
            return match e {
                PluginActionError::Invalid(m) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &m, None),
                other => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &other.to_string(), None),
            };
        }
    }
    Json(settings_snapshot(&state)).into_response()
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

async fn get_admin_oauth_clients(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if crate::oauth::issuers(&state).is_empty() && state.store.agent_access_enabled().unwrap_or(true) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(crate::oauth::clients(&state)).into_response()
}

async fn delete_admin_oauth_client(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if crate::oauth::issuers(&state).is_empty() && state.store.agent_access_enabled().unwrap_or(true) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let revoked = crate::oauth::delete_client(&state, &id);
    if revoked {
        audit_best_effort(&state, &principal.name, "oauth_client.delete", &id, "");
    }
    Json(json!({ "ok": revoked, "revoked": revoked })).into_response()
}

fn builtin_dir_has_any_file(data_dir: &std::path::Path, spec: &guided::BuiltinModelSpec) -> bool {
    let dir = data_dir.join(spec.rel_dir);
    spec.files.iter().any(|f| dir.join(f.local_name).is_file())
}

fn trial_load_builtin_model(
    data_dir: &std::path::Path,
    spec: &guided::BuiltinModelSpec,
    model_dir: &std::path::Path,
    kind: &str,
) -> Result<(), String> {
    match kind {
        "asr" => {
            let provider = memobaton_core::sherpa::SherpaFfiAsrProvider::new(
                Some(model_dir.to_path_buf()),
                Some(data_dir.to_path_buf()),
            );
            memobaton_core::asr::AsrProvider::load(&provider)
                .map_err(|e| format!("转写模型试载失败 ({:?}): {}", e.code, e.message))?;
            memobaton_core::asr::AsrProvider::unload(&provider);
            Ok(())
        }
        "segmentation" => memobaton_core::voiceprint_ffi::trial_load_segmentation(
            data_dir,&model_dir.join(spec.files[0].local_name)),
        "voiceprint" => {
            let model_file = model_dir.join(spec.files[0].local_name);
            let dim = memobaton_core::voiceprint_ffi::trial_load_voiceprint_file(
                Some(data_dir),
                &model_file,
            )?;
            if dim == 0 {
                return Err("声纹模型试载返回 0 维特征".to_string());
            }
            Ok(())
        }
        "semantic" => {
            let ort_lib = memobaton_core::sherpa::find_onnxruntime_library_with_data_dir(Some(data_dir))
                .ok_or_else(|| "未找到 libonnxruntime 动态库".to_string())?;
            let model_file = model_dir.join("model_quantized.onnx");
            let vocab_file = model_dir.join("vocab.txt");
            let dim = memobaton_core::onnx_embed::trial_load_onnx_embedder(
                &ort_lib,
                &model_file,
                &vocab_file,
                "bge-small-zh-v1.5",
            )?;
            if dim == 0 {
                return Err("语义模型试载返回 0 维向量".to_string());
            }
            Ok(())
        }
        _ => Err(format!("未知模型类型: {kind}")),
    }
}

fn missing_runtime_job(
    state: &AppState,
    feature: &str,
    resource_id: &str,
    total_bytes: u64,
    message: &str,
) -> guided::ResourceJob {
    let job = state.jobs.create(feature, resource_id, "failed", total_bytes, message);
    state.jobs.update(&job.id, "failed", 0, total_bytes, message, Some("missing_dependency".into()));
    state.jobs.get(&job.id).unwrap_or(job)
}

fn spawn_builtin_model_job(
    state: Arc<AppState>,
    feature: &'static str,
    spec: &'static guided::BuiltinModelSpec,
    kind: &'static str,
) -> guided::ResourceJob {
    start_model_transfer(state, feature, spec, kind, None)
}

async fn until_semantic_pause<F: std::future::Future>(
    pause: Option<tokio::sync::futures::OwnedNotified>,
    transfer: F,
) -> Option<F::Output> {
    let Some(pause) = pause else {
        return Some(transfer.await);
    };
    tokio::select! {
        biased;
        _ = pause => None,
        result = transfer => Some(result),
    }
}

#[cfg(test)]
mod semantic_transfer_tests;

fn start_model_transfer(
    state: Arc<AppState>,
    feature: &'static str,
    spec: &'static guided::BuiltinModelSpec,
    kind: &'static str,
    startup_pause: Option<tokio::sync::futures::OwnedNotified>,
) -> guided::ResourceJob {
    if !guided::auto_model_download_disabled() {
        if let Some(existing) = state.jobs.find_active_by_resource(spec.id) {
            return existing;
        }
    }
    let data_dir = state
        .store
        .db_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    if !guided::auto_model_download_disabled() || !builtin_dir_has_any_file(&data_dir, spec) {
        if let Err(message) = guided::check_model_runtime(&data_dir, kind) {
            return missing_runtime_job(&state, feature, spec.id, spec.total_bytes, message);
        }
    }

    // Check existing built-in files with strict SHA-256 + exact size before skipping.
    let existing_integrity = guided::verify_builtin_model_integrity(&data_dir, spec);
    if existing_integrity.is_ok() {
        let model_dir = data_dir.join(spec.rel_dir);
        let trial_res = trial_load_builtin_model(&data_dir, spec, &model_dir, kind);
        if let Err(err) = trial_res {
            // Re-downloading identical bytes cannot repair a missing runtime.
            let job = state.jobs.create(feature, spec.id, "failed", spec.total_bytes, "本地模型试载失败");
            state.jobs.update(&job.id, "failed", 0, spec.total_bytes, "本地模型试载失败", Some(err));
            return state.jobs.get(&job.id).unwrap_or(job);
        } else {
            if kind == "asr" || kind == "voiceprint" {
                state.plugins.reconcile_workers();
            }
            return state.jobs.create(
                feature,
                spec.id,
                "skipped",
                spec.total_bytes,
                "本地模型已通过 SHA-256 校验与实际加载验证，直接复用",
            );
        }
    }

    if guided::auto_model_download_disabled() {
        if let Err(err) = existing_integrity {
            if builtin_dir_has_any_file(&data_dir, spec) {
                let job = state.jobs.create(
                    feature,
                    spec.id,
                    "failed",
                    spec.total_bytes,
                    "本地模型校验失败且处于离线模式，未标记就绪（基础功能仍可用）",
                );
                state.jobs.update(
                    &job.id,
                    "failed",
                    0,
                    spec.total_bytes,
                    "本地模型校验失败且处于离线模式，未标记就绪（基础功能仍可用）",
                    Some(err),
                );
                return state.jobs.get(&job.id).unwrap_or(job);
            }
        }
        return state.jobs.create(
            feature,
            spec.id,
            "failed",
            spec.total_bytes,
            "已启用离线模式（MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD），跳过联网下载；可随时手动重试或导入本地模型",
        );
    }
    let (job, created) = state.jobs.queue_once(
        feature,
        spec.id,
        spec.total_bytes,
        "已加入自动下载与校验队列（hf-mirror.com 优先，回退 huggingface.co）",
    );
    if !created {
        return job;
    }
    let jid = job.id.clone();
    tokio::spawn(async move {
        state.jobs.update(
            &jid,
            "running",
            0,
            spec.total_bytes,
            "正在后台下载推荐模型到暂存目录（不阻塞当前功能）",
            None,
        );
        let jobs_cb = Arc::clone(&state.jobs);
        let jid_cb = jid.clone();
        let transfer = guided::download_builtin_model_to_staging(
            &data_dir,
            spec,
            |done, total| {
                jobs_cb.update(
                    &jid_cb,
                    "running",
                    done,
                    total,
                    "正在后台下载并校验推荐模型",
                    None,
                );
            },
        );
        // Dropping this future removes the isolated staging directory.
        let downloaded = tokio::select! {
            biased;
            _ = state.plugins.wait_for_speech_pause(), if feature == "recording" => {
                state.jobs.update(&jid, "skipped", 0, spec.total_bytes, "语音识别已停用或暂停，下载已停止", None);
                return;
            }
            result = until_semantic_pause(startup_pause, transfer) => result,
        };
        let Some(downloaded) = downloaded else {
            state.jobs.update(&jid, "skipped", 0, spec.total_bytes, "语义检索已停用或暂停，自动下载已停止", None);
            return;
        };
        let staging_dir = match downloaded {
            Ok(dir) => dir,
            Err(err) => {
                state.jobs.update(
                    &jid,
                    "failed",
                    0,
                    spec.total_bytes,
                    "模型下载或完整性校验失败（保留已有可用模型，不影响基础功能）",
                    Some(err),
                );
                return;
            }
        };

        if feature == "recording" &&
            (!state.plugins.is_enabled("transcription") || state.plugins.is_low_power())
        {
            guided::cleanup_staging_dir(&staging_dir);
            state.jobs.update(&jid, "skipped", 0, spec.total_bytes, "语音识别已停用或暂停，未加载模型", None);
            return;
        }

        // Mandatory real trial load inside staging BEFORE promotion or reporting succeeded!
        state.jobs.update(
            &jid,
            "running",
            spec.total_bytes,
            spec.total_bytes,
            "校验完成，正在实际加载验证模型…",
            None,
        );
        let data_for_load = data_dir.clone();
        let staging_for_load = staging_dir.clone();
        let trial_res = tokio::task::spawn_blocking(move || {
            trial_load_builtin_model(&data_for_load, spec, &staging_for_load, kind)
        })
        .await
        .map_err(|e| format!("模型试载线程异常: {e}"))
        .and_then(|r| r);

        if let Err(err) = trial_res {
            guided::cleanup_staging_dir(&staging_dir);
            state.jobs.update(
                &jid,
                "failed",
                0,
                spec.total_bytes,
                "模型校验通过但实际加载验证失败，未替换现有可用模型",
                Some(err),
            );
            return;
        }

        if let Err(err) = guided::promote_staged_builtin_model(&data_dir, spec, &staging_dir) {
            guided::cleanup_staging_dir(&staging_dir);
            state.jobs.update(
                &jid,
                "failed",
                0,
                spec.total_bytes,
                "模型原子切换失败，已回滚保留原版本",
                Some(err),
            );
            return;
        }

        match kind {
            "asr" => {
                state.plugins.model_changed(kind);
                state.jobs.update(
                    &jid,
                    "succeeded",
                    spec.total_bytes,
                    spec.total_bytes,
                    "转写模型已通过校验与实载验证并激活，待转写队列将自动开始处理",
                    None,
                );
            }
            "voiceprint" => {
                state.plugins.model_changed(kind);
                state.jobs.update(
                    &jid,
                    "succeeded",
                    spec.total_bytes,
                    spec.total_bytes,
                    "声纹模型已通过校验与实载验证并激活",
                    None,
                );
                prepare_segmentation(&state);
            }
            "segmentation" => {
                state.jobs.update(&jid,"succeeded",spec.total_bytes,spec.total_bytes,"说话人分离模型已校验并通过加载验证",None);
            }
            "semantic" => {
                match state.plugins.activate_downloaded_semantic() {
                    Ok(true) => {}
                    Ok(false) => {
                        state.jobs.update(&jid, "skipped", spec.total_bytes, spec.total_bytes,
                            "语义模型已安装，当前配置已停用、暂停或选用其他提供方", None);
                        return;
                    }
                    Err(err) => {
                        state.jobs.update(&jid, "failed", spec.total_bytes, spec.total_bytes,
                            "语义模型已安装但激活重载失败", Some(err));
                        return;
                    }
                }
                state.semantic.spawn_background_index(Arc::clone(&state.store), 32);
                state.jobs.update(
                    &jid,
                    "succeeded",
                    spec.total_bytes,
                    spec.total_bytes,
                    "本地语义向量模型已通过校验与实载验证并开始建立索引",
                    None,
                );
            }
            _ => {}
        }
    });
    job
}

pub fn spawn_builtin_semantic_job(state: Arc<AppState>) -> guided::ResourceJob {
    // Only the startup job follows automatic download policy. An explicit
    // prepare may still install a model without activating it in low power.
    let pause = state.plugins.semantic_download_pause();
    start_model_transfer(state, "semantic", &guided::BUILTIN_SEMANTIC_SPEC, "semantic", Some(pause))
}

#[derive(Default)]
struct RecordingPrepareSummary {
    missing_dependency: bool,
    transcription_enabled: bool,
    voiceprint_enabled: bool,
    asr_ready: bool,
    voiceprint_ready: bool,
    preparing: bool,
    jobs: Vec<guided::ResourceJob>,
}

fn builtin_model_ready_if_present(
    state: &AppState,
    data_dir: &std::path::Path,
    spec: &guided::BuiltinModelSpec,
    provider_available: bool,
) -> bool {
    if !provider_available {
        return false;
    }
    let has_active_pack = memobaton_core::resources::list_resources(&state.store)
        .ok()
        .is_some_and(|r| {
            r.packs.iter().any(|p| {
                p.status == "active"
                    && match spec.id {
                        guided::BUILTIN_ASR_MODEL_ID => p.kind == "asr" || p.kind == "sherpa",
                        guided::BUILTIN_VOICEPRINT_MODEL_ID => p.kind == "voiceprint",
                        _ => false,
                    }
            })
        });
    if has_active_pack {
        return true;
    }
    if builtin_dir_has_any_file(data_dir, spec) {
        return guided::verify_builtin_model_integrity(data_dir, spec).is_ok();
    }
    true
}

// The combined neural runtime needs both weights for its pre-activation
// trial. Schedule only after the embedding model becomes available.
fn prepare_segmentation(state:&Arc<AppState>)->Option<guided::ResourceJob>{
    if !state.plugins.is_enabled("transcription") || state.plugins.is_low_power()
        || std::env::var_os("MEMOBATON_SEGMENTATION_MODEL").is_some() {return None;}
    let spec=&guided::BUILTIN_SEGMENTATION_SPEC;
    let dir=state.store.db_path.parent()?;
    if guided::verify_builtin_model_integrity(dir,spec).is_ok() {return None;}
    Some(spawn_builtin_model_job(Arc::clone(state),"recording",spec,"segmentation"))
}

fn prepare_recording_pipeline(
    state: &Arc<AppState>,
    respect_explicit_opt_out: bool,
    manifest: Option<ResourceManifest>,
    url: Option<String>,
) -> Result<RecordingPrepareSummary, Response> {
    if state.store.read_only {
        return Err(json_error(
            StatusCode::CONFLICT,
            "read_only_db",
            "database is read-only",
            None,
        ));
    }
    let enabled = state
        .plugins
        .prepare_speech_recognition(respect_explicit_opt_out)
        .map_err(|e| {
            json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            )
        })?;
    if !enabled || state.plugins.is_low_power() {
        return Ok(RecordingPrepareSummary {
            transcription_enabled: enabled,
            voiceprint_enabled: enabled,
            ..Default::default()
        });
    }
    let data_dir = state
        .store
        .db_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let asr_ready = builtin_model_ready_if_present(
        state,
        &data_dir,
        &guided::BUILTIN_ASR_SPEC,
        state.plugins.asr_provider().is_available(),
    );
    let vp_ready = builtin_model_ready_if_present(
        state,
        &data_dir,
        &guided::BUILTIN_VOICEPRINT_SPEC,
        state.voiceprint.is_available(),
    );

    let mut jobs = Vec::new();
    let mut preparing = false;

    if state.plugins.is_enabled("transcription") {
        if asr_ready {
            jobs.push(state.jobs.create(
                "recording",
                "asr.local",
                "skipped",
                0,
                "检测到已校验可用的本地转写模型，直接复用，无需下载",
            ));
        } else if let (Some(manifest), Some(url)) = (manifest, url) {
            if let Err(message) = guided::check_model_runtime(&data_dir, "asr") {
                return Err(json_error(StatusCode::CONFLICT, "missing_dependency", message, None));
            }
            let (job, created) = state.jobs.queue_once(
                "recording",
                &manifest.id,
                manifest.size_bytes,
                "已加入后台下载与校验队列",
            );
            if created {
                let jid = job.id.clone();
                let st = Arc::clone(state);
                tokio::spawn(async move {
                    st.jobs.update(
                        &jid,
                        "running",
                        0,
                        manifest.size_bytes,
                        "正在下载并校验资源包",
                        None,
                    );
                    let opts = DownloadOptions::default();
                    let transfer = resources::download_and_install_resource_pack(
                        &st.store,
                        &manifest,
                        &url,
                        &opts,
                        resources::default_trial_load,
                    );
                    let outcome = tokio::select! {
                        biased;
                        _ = st.plugins.wait_for_speech_pause() => {
                            st.jobs.update(&jid, "skipped", 0, manifest.size_bytes, "语音识别已停用或暂停，下载已停止", None);
                            return;
                        }
                        result = transfer => result,
                    };
                    match outcome {
                        Ok(res) => {
                            st.plugins.model_changed(&res.kind);
                            st.jobs.update(
                                &jid,
                                "succeeded",
                                res.total_bytes,
                                res.total_bytes,
                                "模型已安装并生效",
                                None,
                            );
                        }
                        Err(err) => {
                            st.jobs.update(
                                &jid,
                                "failed",
                                0,
                                manifest.size_bytes,
                                "下载或校验失败",
                                Some(err.to_string()),
                            );
                        }
                    }
                });
            }
            preparing = true;
            jobs.push(job);
        } else {
            let job = spawn_builtin_model_job(
                Arc::clone(state),
                "recording",
                &guided::BUILTIN_ASR_SPEC,
                "asr",
            );
            if matches!(job.status.as_str(), "queued" | "running") {
                preparing = true;
            }
            jobs.push(job);
        }
    }

    if state.plugins.is_enabled("voiceprint") {
        if vp_ready {
            if let Some(job)=prepare_segmentation(state) {
                preparing |= matches!(job.status.as_str(),"queued"|"running");
                jobs.push(job);
            }
            jobs.push(state.jobs.create(
                "recording",
                "voiceprint.local",
                "skipped",
                0,
                "检测到已校验可用的本地声纹模型，直接复用，无需下载",
            ));
        } else {
            let job = spawn_builtin_model_job(
                Arc::clone(state),
                "recording",
                &guided::BUILTIN_VOICEPRINT_SPEC,
                "voiceprint",
            );
            if matches!(job.status.as_str(), "queued" | "running") {
                preparing = true;
            }
            jobs.push(job);
        }
    }

    state.plugins.reconcile_workers();
    let enabled = state.plugins.is_enabled("transcription");
    Ok(RecordingPrepareSummary {
        missing_dependency: jobs.iter().any(|j| j.error.as_deref() == Some("missing_dependency")),
        transcription_enabled: enabled,
        voiceprint_enabled: enabled,
        asr_ready: enabled && asr_ready,
        voiceprint_ready: enabled && vp_ready,
        preparing: enabled && preparing,
        jobs,
    })
}

fn maybe_trigger_implicit_recording_prepare(state: &Arc<AppState>) {
    if state.store.read_only
        || state
            .plugins
            .is_explicitly_disabled_or_uninstalled("transcription")
    {
        return;
    }
    if state.plugins.is_low_power() {
        // Persist first-use intent but defer model work until low power ends.
        let _ = state.plugins.prepare_speech_recognition(true);
        return;
    }
    if state.plugins.is_enabled("transcription")
        && state.plugins.asr_provider().is_available()
        && state.voiceprint.is_available()
    {
        return;
    }
    let now = std::time::Instant::now();
    {
        let mut last = state.recording_prepare_last.lock().unwrap();
        if last.is_some_and(|prev| now.duration_since(prev) < std::time::Duration::from_secs(60)) {
            return;
        }
        *last = Some(now);
    }
    let st = Arc::clone(state);
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::spawn(async move {
            let _ = prepare_recording_pipeline(&st, true, None, None);
        });
    }
}

#[derive(Debug, Deserialize)]
struct PrepareFeatureBody {
    feature: String, // "recording" | "semantic" | "organize"
    #[serde(default)]
    manifest: Option<ResourceManifest>,
    #[serde(default)]
    url: Option<String>,
}

async fn post_admin_features_prepare(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<PrepareFeatureBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".to_string()),
        Err(resp) => return resp,
    };
    let feature = body.feature.trim().to_ascii_lowercase();
    match feature.as_str() {
        "recording" => {
            let summary = match prepare_recording_pipeline(&state, false, body.manifest, body.url) {
                Ok(summary) => summary,
                Err(resp) => return resp,
            };
            let ready = summary.asr_ready && summary.voiceprint_ready && !summary.missing_dependency;
            let next_step = if state.plugins.is_low_power() {
                "low_power_paused"
            } else if ready {
                "ready"
            } else if summary.preparing {
                "preparing_models"
            } else {
                "retry"
            };
            let catalog = guided::build_model_catalog(&state.store, Some("zh"));
            audit_best_effort(&state, &actor, "feature.prepare", "recording", "");
            Json(json!({
                "ok": true,
                "feature": "recording",
                "ready": ready,
                "transcription_enabled": summary.transcription_enabled,
                "voiceprint_enabled": summary.voiceprint_enabled,
                "asr_ready": summary.asr_ready,
                "voiceprint_ready": summary.voiceprint_ready,
                "preparing": summary.preparing,
                "jobs": summary.jobs,
                "missing_dependency": summary.missing_dependency,
                "catalog": catalog,
                "next_step": next_step,
            }))
            .into_response()
        }
        "semantic" => {
            if !state.plugins.is_enabled("semantic") || !state.semantic.is_enabled() {
                let _ = state.plugins.enable("semantic");
            }
            let data_dir = state.store.db_path.parent();
            let st_now = state.semantic.status(&state.store);
            let mut ready = st_now.installed;
            if ready && st_now.provider == "local_onnx" {
                if let Some(d) = data_dir {
                    if builtin_dir_has_any_file(d, &guided::BUILTIN_SEMANTIC_SPEC)
                        && guided::verify_builtin_model_integrity(d, &guided::BUILTIN_SEMANTIC_SPEC)
                            .is_err()
                    {
                        ready = false;
                    }
                }
            }
            let mut bound_model: Option<String> = None;
            if !ready {
                let builtin_ok = data_dir
                    .is_some_and(|d| {
                        guided::verify_builtin_model_integrity(d, &guided::BUILTIN_SEMANTIC_SPEC)
                            .is_ok()
                    });
                if builtin_ok
                    && memobaton_core::sherpa::find_onnxruntime_library_with_data_dir(data_dir)
                        .is_some()
                {
                    if state.semantic.reload_from_store(&state.store).is_ok()
                        && state.semantic.status(&state.store).installed
                    {
                        ready = true;
                        bound_model = Some("bge-small-zh-v1.5".to_string());
                    }
                }
            }
            if !ready {
                if let Some(model) = memobaton_core::semantic::SemanticEngine::probe_local_ollama_embedding_model().await {
                    let cfg = memobaton_core::semantic::EmbeddingConfig {
                        enabled: true,
                        provider: "ollama".to_string(),
                        base_url: "http://127.0.0.1:11434/v1".to_string(),
                        model: model.clone(),
                        min_score: state.semantic.min_score(),
                        cloud_consent: false,
                        api_key: String::new(),
                    };
                    if memobaton_core::semantic::save_embedding_config(
                        &state.store,
                        &cfg,
                        memobaton_core::semantic::ApiKeyUpdate::Clear,
                    )
                    .is_ok()
                        && state.semantic.reload_from_store(&state.store).is_ok()
                    {
                        ready = true;
                        bound_model = Some(model);
                    }
                }
            }
            let (job, next_step) = if ready {
                state.semantic.spawn_background_index(Arc::clone(&state.store), 32);
                (
                    state.jobs.create(
                        "semantic",
                        bound_model.as_deref().unwrap_or("semantic.local"),
                        "succeeded",
                        0,
                        "本地向量检索已就绪并开始后台建立索引",
                    ),
                    "ready",
                )
            } else {
                let job = spawn_builtin_model_job(
                    Arc::clone(&state),
                    "semantic",
                    &guided::BUILTIN_SEMANTIC_SPEC,
                    "semantic",
                );
                let step = if job.error.as_deref() == Some("missing_dependency") {
                    "install_local_embedding"
                } else if job.status == "failed" {
                    "retry"
                } else {
                    "preparing_models"
                };
                (job, step)
            };
            audit_best_effort(&state, &actor, "feature.prepare", "semantic", "");
            Json(json!({
                "ok": true,
                "feature": "semantic",
                "ready": ready,
                "bound_ollama_model": bound_model,
                "missing_dependency": job.error.as_deref() == Some("missing_dependency"),
                "jobs": [job],
                "next_step": next_step,
            }))
            .into_response()
        }
        "organize" => {
            let llm_ready = state.is_llm_configured();
            let settings = guided::load_guided_settings(&state.store);
            audit_best_effort(&state, &actor, "feature.prepare", "organize", "");
            Json(json!({
                "ok": true,
                "feature": "organize",
                "ready": llm_ready,
                "auto_organize": settings.auto_organize,
                "jobs": [],
                "next_step": if llm_ready { "ready" } else { "configure_llm" },
            }))
            .into_response()
        }
        _ => json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "不支持的 feature，仅支持 recording / semantic / organize",
            None,
        ),
    }
}
