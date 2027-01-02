//! Loopback-only runtime control endpoint for a running `memobaton-desktop` daemon.
//!
//! Security:
//! - Binds strictly to `127.0.0.1`.
//! - Writes non-secret discovery metadata (`url`, `pid`) to `<home>/control.json`.
//! - Stores a random per-process bearer token in `<home>/.control-token` (`0o600` on Unix).
//! - Never exposes recording/console secrets in control JSON, logs, or responses.

use crate::voice::PanelVoiceManager;
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use memobaton_desktop_core::controller::DesktopController;
use memobaton_desktop_core::platform::SecretStore;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use url::Url;

pub const CONTROL_META_FILE: &str = "control.json";
pub const CONTROL_TOKEN_FILE: &str = ".control-token";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlMetadata {
    pub url: String,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCommand {
    RecordStart,
    RecordStop,
    RecordPause,
    RecordToggle,
    PauseResume,
    VoiceSample,
    Microphone,
    PairRemote,
    LastRemote,
    Autostart,
    Connection,
    ManageQueue,

    ModeLocal,
    ModeRemote,
    SelectRemote(String),
    StopServer,
    ReloadTarget,
    FlushQueue,
    OpenWeb,
    ShowPanel,
    SetLanAccess(bool),
    InstallPreparedUpdate,
    Quit,
}

#[derive(Clone)]
pub struct ControlState {
    pub controller: Arc<DesktopController>,
    pub cmd_tx: mpsc::Sender<ControlCommand>,
    pub token: String,
    pub platform_name: &'static str,
    pub headless: bool,
    pub capture_error: Arc<Mutex<Option<String>>>,
    pub active_web_url: Arc<Mutex<String>>,
    pub home: PathBuf,
    pub port: u16,
    pub secrets: Arc<dyn SecretStore>,
    pub voice_panel: Arc<PanelVoiceManager>,
    pub remote_health: Arc<Mutex<HashMap<String, String>>>,
    pub updater: Arc<tokio::sync::Mutex<memobaton_desktop_core::updater::DesktopUpdaterState>>,
}

#[derive(Debug, Deserialize)]
struct RecordReq {
    action: String,
}

#[derive(Debug, Deserialize)]
struct ModeReq {
    mode: String,
}

#[derive(Debug, Deserialize)]
struct PairReq {
    url: String,
}

#[derive(Debug, Deserialize)]
struct SelectTargetReq {
    kind: String,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LocalServerReq {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct LanAccessReq {
    enabled: bool,
}

#[derive(Debug, Deserialize, Default)]
struct VoiceFinishReq {
    #[serde(default)]
    cancel: bool,
}

pub fn generate_control_token() -> String {
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    hex::encode(bytes)
}

fn write_private_file(path: &Path, tmp_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(tmp_path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(tmp_path, path)?;
    Ok(())
}

pub fn write_control_files(home: &Path, url: &str) -> std::io::Result<String> {
    let token = generate_control_token();
    write_private_file(
        &home.join(CONTROL_TOKEN_FILE),
        &home.join(".control-token.tmp"),
        token.as_bytes(),
    )?;

    let meta = ControlMetadata {
        url: url.to_string(),
        pid: std::process::id(),
    };
    let meta_bytes = serde_json::to_vec_pretty(&meta).unwrap_or_default();
    write_private_file(
        &home.join(CONTROL_META_FILE),
        &home.join("control.json.tmp"),
        &meta_bytes,
    )?;
    Ok(token)
}

/// Strictly validate that a control URL is plain HTTP pointing only at `127.0.0.1`
/// with no userinfo (prevents `http://127.0.0.1:8766@evil.example` bypasses).
pub fn is_strict_loopback_control_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_some()
}

pub fn remove_control_files(home: &Path) {
    let _ = std::fs::remove_file(home.join(CONTROL_META_FILE));
    let _ = std::fs::remove_file(home.join(CONTROL_TOKEN_FILE));
}

pub fn control_paths(home: &Path) -> (PathBuf, PathBuf) {
    (home.join(CONTROL_META_FILE), home.join(CONTROL_TOKEN_FILE))
}

fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    let Some(val) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(got) = val.strip_prefix("Bearer ") else {
        return false;
    };
    // Constant-time comparison.
    if got.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in got.bytes().zip(expected.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub fn build_control_router(state: ControlState) -> Router {
    Router::new()
        .route("/panel", get(handle_panel))
        .route("/control/status", get(handle_status))
        .route("/control/record", post(handle_record))
        .route("/control/mode", post(handle_mode))
        .route("/control/pair", post(handle_pair))
        .route("/control/target/select", post(handle_select_target))
        .route("/control/local-server", post(handle_local_server))
        .route("/control/lan-access", post(handle_lan_access))
        .route("/control/setup-complete", post(handle_setup_complete))
        .route("/control/remote-only", post(handle_remote_only))
        .route("/control/voice/start", post(handle_voice_start))
        .route("/control/voice/finish", post(handle_voice_finish))
        .route("/control/reload-target", post(handle_reload_target))
        .route("/control/queue/flush", post(handle_flush))
        .route("/control/open-web", post(handle_open_web))
        .route("/control/show-panel", post(handle_show_panel))
        .route("/control/update/status", get(handle_update_status))
        .route("/control/update/check", post(handle_update_check))
        .route("/control/update/install", post(handle_update_install))
        .route("/control/quit", post(handle_quit))
        .with_state(state)
}

async fn handle_panel() -> Response {
    let mut resp = (StatusCode::OK, include_str!("panel.html")).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn handle_status(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match st.controller.snapshot() {
        Ok(snap) => {
            let capture_error = st.capture_error.lock().unwrap().clone();
            let web_url = st.active_web_url.lock().unwrap().clone();
            let cfg = crate::load_or_default(&st.home, st.port);
            let local_url = snap
                .local_server
                .url
                .clone()
                .unwrap_or_else(|| format!("http://127.0.0.1:{}", cfg.local_server_port));
            let health = st.remote_health.lock().unwrap().clone();
            let remotes: Vec<serde_json::Value> = cfg
                .all_saved_remotes()
                .into_iter()
                .map(|r| {
                    let reach = health
                        .get(&r.credential_fingerprint)
                        .cloned()
                        .unwrap_or_else(|| "checking".to_string());
                    let mut obj = serde_json::to_value(
                        memobaton_desktop_core::config::TargetStatus::from(&r),
                    )
                    .unwrap_or_else(|_| json!({}));
                    if let Some(map) = obj.as_object_mut() {
                        map.insert("reachability".to_string(), json!(reach));
                    }
                    obj
                })
                .collect();
            let active_reachability = match &snap.active_target {
                Some(t) if t.managed_local => {
                    if snap.local_server.running {
                        "online"
                    } else {
                        "offline"
                    }
                }
                Some(t) => health
                    .get(&t.credential_fingerprint)
                    .map(String::as_str)
                    .unwrap_or("checking"),
                None => "offline",
            };
            let voice_sampling = st.voice_panel.status();
            let update_status = st.updater.try_lock().ok().map(|u| u.snapshot());
            Json(json!({
                "platform": st.platform_name,
                "headless": st.headless,
                "web_url": web_url,
                "local_server_lan_enabled": cfg.local_server_lan_enabled,
                "setup_completed": cfg.setup_completed,
                "capture_error": capture_error,
                "active_reachability": active_reachability,
                "snapshot": snap,
                "hubs": {
                    "local": {
                        "enabled": cfg.local_server_enabled,
                        "running": snap.local_server.running,
                        "url": local_url,
                    },
                    "remotes": remotes,
                },
                "voice_sampling": voice_sampling,
                "update": update_status,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_record(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<RecordReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cmd = match body.action.as_str() {
        "start" | "resume" => ControlCommand::RecordStart,
        "pause" => ControlCommand::RecordPause,
        "stop" => ControlCommand::RecordStop,
        "toggle" => ControlCommand::RecordToggle,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "action must be start, pause, resume, stop, or toggle" })),
            )
                .into_response();
        }
    };
    let _ = st.cmd_tx.send(cmd).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_mode(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<ModeReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cmd = match body.mode.as_str() {
        "local" => ControlCommand::ModeLocal,
        "remote" => ControlCommand::ModeRemote,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "mode must be local or remote" })),
            )
                .into_response();
        }
    };
    let _ = st.cmd_tx.send(cmd).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_reload_target(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = st.cmd_tx.send(ControlCommand::ReloadTarget).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_flush(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = st.cmd_tx.send(ControlCommand::FlushQueue).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_pair(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<PairReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let url = body.url.trim();
    if url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "请输入授权链接" })),
        )
            .into_response();
    }
    match crate::shortcuts::pair_panel_hub(&st.home, st.secrets.as_ref(), url, None).await {
        Ok(target) => {
            let _ = st.cmd_tx.send(ControlCommand::ReloadTarget).await;
            Json(json!({
                "ok": true,
                "kind": "remote",
                "server_url": target.server_url,
                "instance_id": target.instance_id,
                "hub_name": target.hub_name,
                "message": "已授权并保存远程记忆中心"
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

async fn handle_select_target(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<SelectTargetReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cmd = match body.kind.as_str() {
        "local" => ControlCommand::ModeLocal,
        "remote" => match body.id.filter(|s| !s.trim().is_empty()) {
            Some(id) => ControlCommand::SelectRemote(id),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "缺少远端记忆中心标识" })),
                )
                    .into_response();
            }
        },
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "kind 必须是 local 或 remote" })),
            )
                .into_response();
        }
    };
    let _ = st.cmd_tx.send(cmd).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_local_server(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<LocalServerReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let cmd = if body.enabled {
        ControlCommand::ModeLocal
    } else {
        ControlCommand::StopServer
    };
    let _ = st.cmd_tx.send(cmd).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_lan_access(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<LanAccessReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = st.cmd_tx.send(ControlCommand::SetLanAccess(body.enabled)).await;
    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "local_server_lan_enabled": body.enabled })),
    )
        .into_response()
}

async fn handle_setup_complete(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match crate::update_config_flag(&st.home, st.port, |c| c.setup_completed = true) {
        Ok(_) => Json(json!({ "ok": true, "setup_completed": true })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_remote_only(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<PairReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let url = body.url.trim();
    if url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "请输入远程记忆中心的授权链接" })),
        )
            .into_response();
    }
    let target = match crate::shortcuts::pair_panel_hub(&st.home, st.secrets.as_ref(), url, None).await {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response();
        }
    };
    if let Err(e) = crate::update_config_flag(&st.home, st.port, |cfg| {
        cfg.local_server_enabled = false;
        cfg.setup_completed = true;
        cfg.active_target = Some(target.clone());
        cfg.last_remote = Some(target.clone());
    }) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response();
    }
    let launch_url =
        crate::build_console_open_url(&target.server_url, Some(&target), st.secrets.as_ref(), false).await;
    *st.active_web_url.lock().unwrap() = target.server_url.clone();
    // Flush the HTTP reply back through the local server before stopping it.
    let tx = st.cmd_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let _ = tx.send(ControlCommand::ModeRemote).await;
    });
    Json(json!({
        "ok": true,
        "mode": "remote_only",
        "server_url": target.server_url,
        "launch_url": launch_url,
        "instance_id": target.instance_id,
        "hub_name": target.hub_name,
    }))
    .into_response()
}

async fn handle_voice_start(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let preferred = crate::load_or_default(&st.home, st.port)
        .recording
        .preferred_mic_device;
    match st
        .voice_panel
        .start(st.controller.clone(), st.secrets.clone(), preferred)
        .await
    {
        Ok(state) => Json(json!({ "ok": true, "voice_sampling": state })).into_response(),
        Err(e) => (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

async fn handle_voice_finish(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<VoiceFinishReq>,
) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let signaled = st.voice_panel.finish(body.cancel);
    Json(json!({ "ok": true, "signaled": signaled })).into_response()
}

async fn handle_open_web(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = st.cmd_tx.send(ControlCommand::OpenWeb).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

async fn handle_show_panel(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = st.cmd_tx.send(ControlCommand::ShowPanel).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

fn update_status_json(
    snapshot: &memobaton_desktop_core::updater::DesktopUpdateStatus,
    manifest: Option<&memobaton_desktop_core::updater::UpdateManifest>,
) -> serde_json::Value {
    let mut val = serde_json::to_value(snapshot).unwrap_or_else(|_| json!({}));
    if let (Some(obj), Some(m)) = (val.as_object_mut(), manifest) {
        if let Ok(mv) = serde_json::to_value(m) {
            obj.insert("manifest".into(), mv);
        }
    }
    val
}

async fn handle_update_status(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let guard = st.updater.lock().await;
    Json(update_status_json(&guard.snapshot(), guard.manifest.as_ref())).into_response()
}

async fn handle_update_check(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let install_dir = memobaton_desktop_core::updater::current_install_dir();
    let mut guard = st.updater.lock().await;
    let current = guard.snapshot();
    // Never overwrite an active download, deferred recording wait, or restart handoff.
    if memobaton_desktop_core::updater::is_active_update_status(&current.status) {
        return Json(update_status_json(&current, guard.manifest.as_ref())).into_response();
    }
    match memobaton_desktop_core::updater::check_for_updates(&mut guard, install_dir.as_deref()).await {
        Ok(snapshot) => {
            Json(update_status_json(&snapshot, guard.manifest.as_ref())).into_response()
        }
        Err(err) => {
            let mut snapshot = guard.snapshot();
            snapshot.status = "error".into();
            snapshot.error = Some(err.clone());
            guard.status = Some(snapshot.clone());
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": err, "update": snapshot })),
            )
                .into_response()
        }
    }
}

async fn handle_update_install(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (manifest, target, initial_snap) = {
        let mut guard = st.updater.lock().await;
        let current = guard.snapshot();
        if matches!(
            current.status.as_str(),
            "downloading" | "restarting" | "waiting_recording_stop"
        ) {
            return (StatusCode::ACCEPTED, Json(current)).into_response();
        }
        let Some(m) = guard.manifest.clone() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "请先检查更新" })),
            )
                .into_response();
        };
        let key = memobaton_desktop_core::updater::current_desktop_target_key();
        let Some(t) = m.targets.get(key).cloned() else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "当前平台没有可用安装包" })),
            )
                .into_response();
        };
        let mut downloading = current;
        downloading.status = "downloading".into();
        downloading.error = None;
        downloading.waiting_recording_stop = false;
        guard.status = Some(downloading.clone());
        (m, t, downloading)
    };

    // Spawn download in background and return 202 immediately so callers never time out.
    let state_bg = st.clone();
    tokio::spawn(async move {
        let install_dir = memobaton_desktop_core::updater::current_install_dir();
        match memobaton_desktop_core::updater::download_prepared_update(
            &state_bg.home,
            install_dir.as_deref(),
            &manifest,
            &target,
        )
        .await
        {
            Ok((prepared, downloaded_bytes)) => {
                // Check live recording state RIGHT AFTER download completes.
                let recording_now = state_bg
                    .controller
                    .snapshot()
                    .map(|s| s.recording.active)
                    .unwrap_or(false);
                let mut guard = state_bg.updater.lock().await;
                let mut snap = guard.snapshot();
                snap.available_version = Some(prepared.version.clone());
                snap.available_tag = Some(prepared.tag.clone());
                snap.size_bytes = Some(target.size_bytes);
                snap.download_bytes = Some(downloaded_bytes);
                snap.using_delta = prepared.using_delta;
                snap.error = None;
                guard.prepared = Some(prepared);
                if recording_now {
                    snap.waiting_recording_stop = true;
                    snap.status = "waiting_recording_stop".into();
                    guard.status = Some(snap);
                    drop(guard);
                    // Re-check once after publishing waiting state to close any stop-during-download race.
                    let still_recording = state_bg
                        .controller
                        .snapshot()
                        .map(|s| s.recording.active)
                        .unwrap_or(false);
                    if !still_recording {
                        let mut guard2 = state_bg.updater.lock().await;
                        let mut snap2 = guard2.snapshot();
                        snap2.waiting_recording_stop = false;
                        snap2.status = "restarting".into();
                        guard2.status = Some(snap2);
                        drop(guard2);
                        let _ = state_bg.cmd_tx.send(ControlCommand::InstallPreparedUpdate).await;
                    }
                } else {
                    snap.waiting_recording_stop = false;
                    snap.status = "restarting".into();
                    guard.status = Some(snap);
                    drop(guard);
                    let _ = state_bg.cmd_tx.send(ControlCommand::InstallPreparedUpdate).await;
                }
            }
            Err(err) => {
                let mut guard = state_bg.updater.lock().await;
                let mut snap = guard.snapshot();
                snap.status = "error".into();
                snap.waiting_recording_stop = false;
                snap.error = Some(err);
                guard.status = Some(snap);
            }
        }
    });

    (StatusCode::ACCEPTED, Json(initial_snap)).into_response()
}

async fn handle_quit(State(st): State<ControlState>, headers: HeaderMap) -> Response {
    if !authorized(&headers, &st.token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let _ = st.cmd_tx.send(ControlCommand::Quit).await;
    (StatusCode::ACCEPTED, Json(json!({ "ok": true }))).into_response()
}

/// Best-effort client helper so CLI subcommands can notify a running daemon on loopback.
pub async fn send_control_command(home: &Path, endpoint: &str, body: serde_json::Value) -> bool {
    let (meta_path, token_path) = control_paths(home);
    let Ok(meta_raw) = std::fs::read_to_string(&meta_path) else {
        return false;
    };
    let Ok(token) = std::fs::read_to_string(&token_path) else {
        return false;
    };
    let Ok(meta) = serde_json::from_str::<ControlMetadata>(&meta_raw) else {
        return false;
    };
    let token = token.trim();
    if token.is_empty() || !is_strict_loopback_control_url(&meta.url) {
        return false;
    }
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(2))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    client
        .post(format!("{}{}", meta.url.trim_end_matches('/'), endpoint))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}
