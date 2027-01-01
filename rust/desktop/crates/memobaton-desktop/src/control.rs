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
        .route("/control/voice/start", post(handle_voice_start))
        .route("/control/voice/finish", post(handle_voice_finish))
        .route("/control/reload-target", post(handle_reload_target))
        .route("/control/queue/flush", post(handle_flush))
        .route("/control/open-web", post(handle_open_web))
        .route("/control/show-panel", post(handle_show_panel))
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
            Json(json!({
                "platform": st.platform_name,
                "headless": st.headless,
                "web_url": web_url,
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
        Ok(_target) => {
            let _ = st.cmd_tx.send(ControlCommand::ReloadTarget).await;
            Json(json!({
                "ok": true,
                "kind": "remote",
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
