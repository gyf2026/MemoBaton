//! Admin HTTP API for checking updates and installing independent web/mobile bundles
//! or forwarding desktop host upgrades over the loopback-only control channel.

use super::{json_error, resolve_owner_auth};
use crate::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::ops::append_audit_log;
use memobaton_core::updates::{
    asset_download_url, compare_semver, effective_manifest_url, effective_public_key,
    install_web_bundle, is_official_release_redirect, is_web_updates_writable, resolve_web_roots,
    updates_configured, verify_envelope_bytes, UpdateManifest, UpdateTarget, MAX_MANIFEST_BYTES,
    MAX_WEB_BUNDLE_BYTES,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
pub struct ServerUpdateState {
    pub status: String,
    pub error: Option<String>,
    pub checked_at: Option<String>,
    pub manifest: Option<UpdateManifest>,
    pub last_installed_build: Option<String>,
    pub last_installed_component: Option<String>,
}

impl ServerUpdateState {
    pub fn new() -> Self {
        Self {
            status: "idle".to_string(),
            error: None,
            checked_at: None,
            manifest: None,
            last_installed_build: None,
            last_installed_component: None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct InstallUpdateBody {
    target: String,
}

fn desktop_host_managed(state: &AppState) -> bool {
    state.desktop_control_url.is_some() && state.desktop_control_token_file.is_some()
}

fn deployment_mode(state: &AppState) -> &'static str {
    if desktop_host_managed(state) {
        "desktop_managed"
    } else if cfg!(target_os = "android") {
        "android_host"
    } else if std::path::Path::new("/.dockerenv").exists() {
        "docker"
    } else {
        "standalone"
    }
}

pub(crate) fn current_web_build(state: &AppState, component: &str) -> Option<String> {
    let builtin = if component == "mobile" {
        state.mobile_dir.as_deref()
    } else {
        state.web_dir.as_deref()
    };
    resolve_web_roots(
        &state.data_dir,
        component,
        builtin,
        memobaton_core::RELEASE_VERSION,
    )
    .active_build
}

pub(crate) fn update_capabilities_json(state: &AppState) -> Value {
    let writable = is_web_updates_writable(&state.data_dir);
    json!({
        "configured": updates_configured(),
        "web_writable": writable && state.web_dir.is_some(),
        "mobile_writable": writable && state.mobile_dir.is_some(),
        "desktop_host_managed": desktop_host_managed(state),
        "deployment_mode": deployment_mode(state),
    })
}

fn target_summary(
    id: &str,
    target: &UpdateTarget,
    can_install: bool,
    current_build: Option<&str>,
    verified_download_bytes: Option<u64>,
    verified_using_delta: bool,
) -> Value {
    // Only report delta download size when the host actually verified local runtime DLLs.
    let download_bytes = verified_download_bytes.unwrap_or(target.size_bytes);
    json!({
        "target": id,
        "version": target.version,
        "host_release": target.host_release,
        "build": target.build,
        "current_build": current_build,
        "file": target.file,
        "size_bytes": target.size_bytes,
        "download_bytes": download_bytes,
        "requires_restart": target.requires_restart,
        "can_install": can_install,
        "has_delta": verified_using_delta,
    })
}

fn desktop_target_key() -> &'static str {
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "macos-arm64"
        } else {
            "macos-x64"
        }
    } else if cfg!(target_os = "windows") {
        "windows-x64"
    } else {
        "linux-x86_64"
    }
}

fn build_recommendations(
    state: &AppState,
    manifest: &UpdateManifest,
    desktop_status: Option<&Value>,
) -> (Vec<Value>, Option<Value>) {
    let current = memobaton_core::RELEASE_VERSION;
    let host_newer = compare_semver(&manifest.release_version, current) == Some(Ordering::Greater);
    let managed = desktop_host_managed(state);
    let writable = is_web_updates_writable(&state.data_dir);
    let mut actions = Vec::new();

    if host_newer {
        if managed {
            let key = desktop_target_key();
            if let Some(target) = manifest.targets.get(key) {
                let using_delta = desktop_status
                    .and_then(|d| d.get("using_delta").and_then(Value::as_bool))
                    .unwrap_or(false);
                let dl_bytes = desktop_status
                    .filter(|_| using_delta)
                    .and_then(|d| d.get("download_bytes").and_then(Value::as_u64));
                actions.push(target_summary("desktop", target, true, None, dl_bytes, using_delta));
                return (actions, None);
            }
        }
        let host_info = json!({
            "version": manifest.release_version,
            "tag": manifest.tag,
            "can_install": false,
            "mode": deployment_mode(state),
            "requires_restart": true,
        });
        // Still allow matching web/mobile updates if the manifest ships them for the current host release.
        for comp in ["web", "mobile"] {
            if let Some(t) = manifest.targets.get(comp) {
                let cur_build = current_web_build(state, comp);
                if t.host_release.as_deref() == Some(current)
                    && t.build.as_deref() != cur_build.as_deref()
                    && cur_build.as_deref() != Some("dev")
                {
                    actions.push(target_summary(comp, t, writable, cur_build.as_deref(), None, false));
                }
            }
        }
        return (actions, Some(host_info));
    }

    for comp in ["web", "mobile"] {
        let has_dir = if comp == "mobile" {
            state.mobile_dir.is_some()
        } else {
            state.web_dir.is_some()
        };
        if !has_dir {
            continue;
        }
        if let Some(t) = manifest.targets.get(comp) {
            let cur_build = current_web_build(state, comp);
            let build_changed = t.build.as_deref().is_some()
                && t.build.as_deref() != cur_build.as_deref();
            if t.host_release.as_deref() == Some(current) && build_changed {
                actions.push(target_summary(comp, t, writable, cur_build.as_deref(), None, false));
            }
        }
    }

    (actions, None)
}

async fn read_control_token(path: Option<&std::path::Path>) -> Option<String> {
    let raw = tokio::fs::read_to_string(path?).await.ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(super) async fn call_control_json(
    base: &str,
    token_file: &std::path::Path,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let token = read_control_token(Some(token_file))
        .await
        .ok_or_else(|| "宿主控制凭据不可用".to_string())?;
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client.request(method, &url).bearer_auth(token);
    if let Some(json_body) = body {
        req = req.json(json_body);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("无法联系宿主控制服务: {e}"))?;
    let status = resp.status();
    let body = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        let msg = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("宿主拒绝了控制请求");
        return Err(msg.to_string());
    }
    Ok(body)
}

pub(super) async fn call_desktop_control_json(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let base = state
        .desktop_control_url
        .as_deref()
        .ok_or_else(|| "当前中心未由桌面宿主托管".to_string())?;
    let token_file = state
        .desktop_control_token_file
        .as_deref()
        .ok_or_else(|| "桌面宿主控制凭据不可用".to_string())?;
    call_control_json(base, token_file, method, path, body).await
}

pub(super) async fn call_capture_control_json(
    state: &AppState,
    method: reqwest::Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let base = state
        .capture_control_url
        .as_deref()
        .ok_or_else(|| "当前中心未连接本机录音宿主".to_string())?;
    let token_file = state
        .capture_control_token_file
        .as_deref()
        .ok_or_else(|| "录音宿主控制凭据不可用".to_string())?;
    call_control_json(base, token_file, method, path, body).await
}

async fn fetch_bytes_checked(url: reqwest::Url, max_bytes: usize) -> Result<Vec<u8>, String> {
    let client = reqwest::Client::builder()
        .referer(false)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() <= 3 && is_official_release_redirect(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("创建下载客户端失败: {e}"))?;
    let mut resp = client
        .get(url)
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .map_err(|e| format!("下载失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("下载返回 HTTP {}", resp.status().as_u16()));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("读取响应失败: {e}"))? {
        if out.len() + chunk.len() > max_bytes {
            return Err("下载文件超出大小限制".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn extract_desktop_manifest(ds: &Value) -> Option<UpdateManifest> {
    ds.get("manifest")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
}

fn strip_desktop_manifest(ds: &Value) -> Value {
    let mut out = ds.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.remove("manifest");
    }
    out
}

fn desktop_active_status(ds: &Value) -> Option<&str> {
    ds.get("status").and_then(Value::as_str).filter(|s| {
        matches!(
            *s,
            "downloading" | "waiting_recording_stop" | "restarting" | "error"
        )
    })
}

fn resolve_recommendations(
    state: &AppState,
    manifest: Option<&UpdateManifest>,
    desktop_status: Option<&Value>,
) -> (Vec<Value>, Option<Value>, Option<String>, Option<String>) {
    if let Some(m) = manifest {
        let (available, host_update_available) =
            build_recommendations(state, m, desktop_status);
        return (
            available,
            host_update_available,
            Some(m.release_version.clone()),
            Some(m.tag.clone()),
        );
    }
    if desktop_host_managed(state) {
        if let Some(ds) = desktop_status {
            if ds.get("status").and_then(Value::as_str) == Some("available") {
                let avail_ver = ds
                    .get("available_version")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let avail_tag = ds
                    .get("available_tag")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let size_bytes = ds.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                let dl_bytes = ds
                    .get("download_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(size_bytes);
                let using_delta = ds
                    .get("using_delta")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let candidate = json!({
                    "target": "desktop",
                    "version": avail_ver,
                    "file": "",
                    "size_bytes": size_bytes,
                    "download_bytes": dl_bytes,
                    "requires_restart": true,
                    "can_install": true,
                    "has_delta": using_delta,
                });
                let latest_ver = (!avail_ver.is_empty()).then(|| avail_ver.to_string());
                let latest_tag = (!avail_tag.is_empty()).then(|| avail_tag.to_string());
                return (vec![candidate], None, latest_ver, latest_tag);
            }
        }
    }
    (Vec::new(), None, None, None)
}

pub(super) async fn get_admin_updates_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }

    let desktop_status: Option<Value> = if desktop_host_managed(&state) {
        call_desktop_control_json(&state, reqwest::Method::GET, "/control/update/status", None)
            .await
            .ok()
    } else {
        None
    };
    let desktop_manifest = desktop_status.as_ref().and_then(extract_desktop_manifest);

    let (status_val, error_val, checked_at, manifest_opt, last_installed_build, last_installed_component) = {
        let mut guard = state.update_state.lock().await;
        if let Some(dm) = desktop_manifest.as_ref() {
            if guard.manifest.as_ref() != Some(dm) {
                guard.manifest = Some(dm.clone());
            }
        }
        (
            guard.status.clone(),
            guard.error.clone(),
            guard.checked_at.clone(),
            guard.manifest.clone(),
            guard.last_installed_build.clone(),
            guard.last_installed_component.clone(),
        )
    };

    let effective_manifest = desktop_manifest.or(manifest_opt);
    let (available, host_update_available, latest_version, latest_tag) =
        resolve_recommendations(&state, effective_manifest.as_ref(), desktop_status.as_ref());

    Json(json!({
        "ok": true,
        "status": desktop_status
            .as_ref()
            .and_then(desktop_active_status)
            .unwrap_or(&status_val),
        "error": error_val,
        "release_version": memobaton_core::RELEASE_VERSION,
        "core_version": state.version,
        "web_build": current_web_build(&state, "web"),
        "mobile_build": current_web_build(&state, "mobile"),
        "checked_at": checked_at,
        "latest_version": latest_version,
        "latest_tag": latest_tag,
        "available": available,
        "host_update_available": host_update_available,
        "capabilities": update_capabilities_json(&state),
        "last_installed_build": last_installed_build,
        "last_installed_component": last_installed_component,
        "desktop_update": desktop_status.as_ref().map(strip_desktop_manifest),
    }))
    .into_response()
}

pub(super) async fn post_admin_updates_check(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }

    // In desktop-managed mode, let the desktop host check once and reuse its verified manifest.
    if desktop_host_managed(&state) {
        match call_desktop_control_json(&state, reqwest::Method::POST, "/control/update/check", None).await {
            Ok(ds) => {
                let checked_at = chrono::Utc::now().to_rfc3339();
                let manifest = extract_desktop_manifest(&ds);
                let active = desktop_active_status(&ds).filter(|s| *s != "error");
                {
                    let mut guard = state.update_state.lock().await;
                    if manifest.is_some() {
                        guard.manifest = manifest.clone();
                    }
                    if active.is_none() {
                        guard.status = "idle".to_string();
                        guard.error = None;
                        guard.checked_at = Some(checked_at.clone());
                    }
                }
                let stripped = strip_desktop_manifest(&ds);
                if let Some(active_status) = active {
                    return Json(json!({
                        "ok": true,
                        "status": active_status,
                        "release_version": memobaton_core::RELEASE_VERSION,
                        "core_version": state.version,
                        "web_build": current_web_build(&state, "web"),
                        "mobile_build": current_web_build(&state, "mobile"),
                        "latest_version": ds.get("available_version"),
                        "latest_tag": ds.get("available_tag"),
                        "available": [],
                        "host_update_available": Value::Null,
                        "capabilities": update_capabilities_json(&state),
                        "desktop_update": stripped,
                    }))
                    .into_response();
                }
                let (available, host_update_available, latest_version, latest_tag) =
                    resolve_recommendations(&state, manifest.as_ref(), Some(&ds));
                return Json(json!({
                    "ok": true,
                    "status": "idle",
                    "release_version": memobaton_core::RELEASE_VERSION,
                    "core_version": state.version,
                    "web_build": current_web_build(&state, "web"),
                    "mobile_build": current_web_build(&state, "mobile"),
                    "checked_at": checked_at,
                    "latest_version": latest_version,
                    "latest_tag": latest_tag,
                    "available": available,
                    "host_update_available": host_update_available,
                    "capabilities": update_capabilities_json(&state),
                    "desktop_update": stripped,
                }))
                .into_response();
            }
            Err(err) => {
                let mut guard = state.update_state.lock().await;
                guard.status = "error".to_string();
                guard.error = Some(err.clone());
                return json_error(StatusCode::BAD_GATEWAY, "update_check_failed", &err, None);
            }
        }
    }

    let desktop_status: Option<Value> = None;

    let Some(manifest_url) = effective_manifest_url() else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "updates_unconfigured",
            "更新清单地址无效或未配置",
            None,
        );
    };
    let Some(public_key) = effective_public_key() else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "updates_unconfigured",
            "未配置更新清单签名公钥（MEMOBATON_UPDATE_PUBLIC_KEY）",
            None,
        );
    };

    {
        let mut guard = state.update_state.lock().await;
        guard.status = "checking".to_string();
        guard.error = None;
    }

    let raw = match fetch_bytes_checked(manifest_url, MAX_MANIFEST_BYTES).await {
        Ok(b) => b,
        Err(err) => {
            let mut guard = state.update_state.lock().await;
            guard.status = "error".to_string();
            guard.error = Some(err.clone());
            return json_error(StatusCode::BAD_GATEWAY, "update_check_failed", &err, None);
        }
    };

    let manifest = match verify_envelope_bytes(&raw, &public_key) {
        Ok(m) => m,
        Err(err) => {
            let mut guard = state.update_state.lock().await;
            guard.status = "error".to_string();
            guard.error = Some(err.clone());
            return json_error(StatusCode::BAD_GATEWAY, "update_verify_failed", &err, None);
        }
    };

    let (available, host_update_available) =
        build_recommendations(&state, &manifest, desktop_status.as_ref());
    let checked_at = chrono::Utc::now().to_rfc3339();
    {
        let mut guard = state.update_state.lock().await;
        guard.status = "idle".to_string();
        guard.error = None;
        guard.checked_at = Some(checked_at.clone());
        guard.manifest = Some(manifest.clone());
    }

    Json(json!({
        "ok": true,
        "status": "idle",
        "release_version": memobaton_core::RELEASE_VERSION,
        "core_version": state.version,
        "web_build": current_web_build(&state, "web"),
        "mobile_build": current_web_build(&state, "mobile"),
        "checked_at": checked_at,
        "latest_version": manifest.release_version,
        "latest_tag": manifest.tag,
        "available": available,
        "host_update_available": host_update_available,
        "capabilities": update_capabilities_json(&state),
    }))
    .into_response()
}

pub(super) async fn post_admin_updates_install(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<InstallUpdateBody>,
) -> Response {
    let principal = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let actor = principal
        .as_ref()
        .map(|p| p.name.as_str())
        .unwrap_or("owner");

    let target_kind = body.target.trim().to_ascii_lowercase();
    if !matches!(target_kind.as_str(), "web" | "mobile" | "desktop") {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_update_target",
            "不支持的更新目标",
            None,
        );
    }

    if target_kind == "desktop" {
        if !desktop_host_managed(&state) {
            return json_error(
                StatusCode::BAD_REQUEST,
                "unsupported_update_target",
                "当前中心未由桌面宿主托管，请按部署方式手动升级",
                None,
            );
        }
        match call_desktop_control_json(&state, reqwest::Method::POST, "/control/update/install", None).await {
            Ok(res) => {
                let _ = append_audit_log(&state.store, actor, "update.desktop.trigger", "desktop", "ok");
                let status = res
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("restarting");
                return Json(json!({
                    "ok": true,
                    "target": "desktop",
                    "status": status,
                    "requires_restart": true,
                    "detail": res,
                }))
                .into_response();
            }
            Err(err) => {
                return json_error(StatusCode::BAD_GATEWAY, "desktop_update_failed", &err, None);
            }
        }
    }

    // Independent web / mobile update (no Core restart, no DB migration).
    if !is_web_updates_writable(&state.data_dir) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "web_dir_readonly",
            "当前中心数据目录不可写，无法安装独立网页包",
            None,
        );
    }
    let has_dir = if target_kind == "mobile" {
        state.mobile_dir.is_some()
    } else {
        state.web_dir.is_some()
    };
    if !has_dir {
        return json_error(
            StatusCode::BAD_REQUEST,
            "web_ui_missing",
            "当前中心未启用对应网页目录",
            None,
        );
    }

    let (tag, target) = {
        let guard = state.update_state.lock().await;
        let Some(manifest) = guard.manifest.as_ref() else {
            return json_error(
                StatusCode::BAD_REQUEST,
                "check_required",
                "请先检查更新",
                None,
            );
        };
        let Some(t) = manifest.targets.get(&target_kind) else {
            return json_error(
                StatusCode::NOT_FOUND,
                "update_not_found",
                "当前清单不包含该网页更新包",
                None,
            );
        };
        (manifest.tag.clone(), t.clone())
    };

    let url = match asset_download_url(&tag, &target.file) {
        Ok(u) => u,
        Err(err) => return json_error(StatusCode::BAD_REQUEST, "invalid_asset_url", &err, None),
    };

    {
        let mut guard = state.update_state.lock().await;
        guard.status = "downloading".to_string();
        guard.error = None;
    }

    let bytes = match fetch_bytes_checked(url, MAX_WEB_BUNDLE_BYTES).await {
        Ok(b) => b,
        Err(err) => {
            let mut guard = state.update_state.lock().await;
            guard.status = "error".to_string();
            guard.error = Some(err.clone());
            return json_error(StatusCode::BAD_GATEWAY, "download_failed", &err, None);
        }
    };

    let data_dir = state.data_dir.clone();
    let kind_clone = target_kind.clone();
    let target_clone = target.clone();
    let installed = match tokio::task::spawn_blocking(move || {
        install_web_bundle(
            &data_dir,
            &kind_clone,
            memobaton_core::RELEASE_VERSION,
            &target_clone,
            &bytes,
        )
    })
    .await
    {
        Ok(Ok(meta)) => meta,
        Ok(Err(err)) => {
            let mut guard = state.update_state.lock().await;
            guard.status = "error".to_string();
            guard.error = Some(err.clone());
            return json_error(StatusCode::BAD_REQUEST, "install_failed", &err, None);
        }
        Err(err) => {
            let msg = format!("安装任务异常: {err}");
            let mut guard = state.update_state.lock().await;
            guard.status = "error".to_string();
            guard.error = Some(msg.clone());
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "install_failed", &msg, None);
        }
    };

    {
        // Reset server status to idle immediately so refreshed pages don't keep showing "reload".
        let mut guard = state.update_state.lock().await;
        guard.status = "idle".to_string();
        guard.error = None;
        guard.last_installed_build = Some(installed.build.clone());
        guard.last_installed_component = Some(installed.component.clone());
    }
    let _ = append_audit_log(
        &state.store,
        actor,
        &format!("update.{target_kind}.install"),
        &installed.build,
        "ok",
    );

    Json(json!({
        "ok": true,
        "target": target_kind,
        "status": "ready_to_reload",
        "build": installed.build,
        "release_version": installed.release_version,
        "requires_restart": false,
    }))
    .into_response()
}
