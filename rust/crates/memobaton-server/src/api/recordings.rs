use super::voiceprint::voice_review_error;
use super::{
    audit_best_effort, extract_bearer, get_header_compat, has_auth_header, json_error,
    local_anonymous_owner, maybe_trigger_implicit_recording_prepare, prepare_recording_pipeline,
    require_admin_header_only, resolve_owner_auth, resolve_owner_principal, resolve_read_auth,
    ERROR_HEADER, INSTANCE_HEADER, LEGACY_INSTANCE_HEADER,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Duration, TimeZone, Utc};
use memobaton_core::access::ReadPolicy;
use memobaton_core::asr::CloudAsrConfig;
use memobaton_core::audio::{
    audio_filename, decode_wav_pcm16_mono_16k, is_valid_recording_id, recording_digest,
    write_wav_synced, MAX_RECORDING_BYTES,
};
use memobaton_core::store::{
    generate_uuid_v4, to_iso, to_user_iso, Principal, SaveRecordingOutcome, StoreError,
};
use memobaton_core::{asr, guided, ops};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const CLOCK_SKEW_TOLERANCE_SECS: i64 = 60;

/// Resolve recording source name for `/api/recordings` and `/api/recordings/status`.
fn resolve_recording_source(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<String, Response> {
    let is_phone = query.get("client").map(String::as_str) == Some("phone");
    if !has_auth_header(headers) && !state.effective_require_token() && !is_phone {
        return Ok(local_recording_source());
    }

    recording_principal(state, headers).map(|p| p.name)
}

fn recording_principal(state: &AppState, headers: &HeaderMap) -> Result<Principal, Response> {
    let Some(token) = extract_bearer(headers) else {
        return Err(json_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要录音上传令牌",
            Some("recording_unauthorized"),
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
                "需要录音上传令牌",
                Some("recording_unauthorized"),
            )
        })?;
    if !can_upload_recording(&principal) {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "recording_forbidden",
            "令牌没有录音上传权限",
            Some("recording_forbidden"),
        ));
    }
    Ok(principal)
}

fn can_upload_recording(principal: &Principal) -> bool {
    principal.client != "desktop-console"
        && !principal.scopes.iter().any(|scope| scope.starts_with("project:"))
        && ReadPolicy::from_principal(principal).allows_source(&principal.name)
        && (principal.has_scope("transcript:write") || principal.is_owner())
}

fn local_recording_source() -> String {
    let plat = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "android") {
        "android"
    } else {
        "desktop"
    };
    format!("recorder-local-{plat}")
}

pub(super) async fn get_recordings_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let source_name = match resolve_recording_source(&state, &headers, &query) {
        Ok(name) => name,
        Err(resp) => return resp,
    };
    let device_hdr = headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Ok(devices) = ops::list_devices(&state.store) {
        let revoked = devices.iter().any(|d| {
            d.status == "removed"
                && (device_hdr.is_some_and(|hdr| d.id == hdr || d.source_name == hdr)
                    || d.id == source_name
                    || d.source_name == source_name)
        });
        if revoked {
            return json_error(
                StatusCode::FORBIDDEN,
                "device_revoked",
                "设备已被移除，拒绝接入录音",
                Some("device_revoked"),
            );
        }
    }
    let capture_enabled = state.plugins.is_enabled("capture_http");
    let listening = ops::get_listening_status(&state.store).ok();
    let listening_paused = listening.as_ref().is_some_and(|l| l.paused)
        || match intake_paused(&state, &source_name) {
            Ok(value) => value,
            Err(err) => return recording_guard_error(err),
        };
    let now = Utc::now();
    let ready = capture_enabled && !listening_paused;
    let paused_reason = if !capture_enabled {
        Value::String("disabled".to_string())
    } else if listening_paused {
        Value::String(
            listening
                .as_ref()
                .and_then(|l| l.reason.as_deref())
                .filter(|s| !s.is_empty())
                .unwrap_or("paused")
                .to_string(),
        )
    } else {
        Value::Null
    };
    let body = json!({
        "ready": ready,
        "adpcm": true,
        "version": state.version,
        "paused": listening_paused,
        "paused_reason": paused_reason,
        "source_name": source_name,
        "server_time": to_user_iso(now),
        "server_time_ms": now.timestamp_millis(),
        "timezone": "UTC",
    });
    if !capture_enabled {
        let mut err = json!({
            "error": "录音接入已停用",
            "code": "recording_disabled",
            "retry": false,
        });
        if let (Some(dst), Some(src)) = (err.as_object_mut(), body.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let mut resp = (StatusCode::SERVICE_UNAVAILABLE, Json(err)).into_response();
        resp.headers_mut()
            .insert(ERROR_HEADER, HeaderValue::from_static("recording_disabled"));
        resp.headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        return resp;
    }
    if listening_paused {
        let mut err = json!({
            "error": "录音监听已暂停",
            "code": "recording_paused",
            "retry": false,
        });
        if let (Some(dst), Some(src)) = (err.as_object_mut(), body.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let mut resp = (StatusCode::SERVICE_UNAVAILABLE, Json(err)).into_response();
        resp.headers_mut()
            .insert(ERROR_HEADER, HeaderValue::from_static("recording_paused"));
        resp.headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        return resp;
    }
    let mut resp = (StatusCode::OK, Json(body)).into_response();
    resp.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    resp
}

fn correct_device_clock(device_at: DateTime<Utc>, device_now_ms: Option<&str>) -> (DateTime<Utc>, bool) {
    let Some(raw) = device_now_ms.filter(|s| !s.is_empty()) else {
        return (device_at, false);
    };
    let Ok(ms) = raw.parse::<i64>() else {
        return (device_at, false);
    };
    let Some(device_now) = Utc.timestamp_millis_opt(ms).single() else {
        return (device_at, false);
    };
    let skew = Utc::now() - device_now;
    if skew.num_seconds().abs() <= CLOCK_SKEW_TOLERANCE_SECS {
        return (device_at, false);
    }
    (device_at + skew, true)
}

fn recording_guard_error(_: StoreError) -> Response {
    json_error(StatusCode::SERVICE_UNAVAILABLE, "recording_unavailable", "无法核实录音接收状态", None)
}

fn check_recording_ingress(state: &AppState, headers: &HeaderMap, source_name: &str, managed_sample: bool) -> Result<(), Response> {
    if !state.plugins.is_enabled("capture_http") {
        return Err(json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "recording_disabled",
            "录音接入已停用",
            Some("recording_disabled"),
        ));
    }

    if !managed_sample {
        let listening = ops::get_listening_status(&state.store).map_err(recording_guard_error)?;
        if listening.paused || intake_paused(state, source_name).map_err(recording_guard_error)? {
            let msg = listening
                .reason
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("录音监听已暂停");
            return Err(json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "recording_paused",
                msg,
                Some("recording_paused"),
            ));
        }
    }

    let device_hdr = headers
        .get("x-device-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    {
        let devices = ops::list_devices(&state.store).map_err(recording_guard_error)?;
        let revoked = devices.iter().any(|d| {
            d.status == "removed"
                && (device_hdr.is_some_and(|hdr| d.id == hdr || d.source_name == hdr)
                    || d.id == source_name
                    || d.source_name == source_name)
        });
        if revoked {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "device_revoked",
                "设备已被移除，拒绝上传录音",
                Some("device_revoked"),
            ));
        }
    }

    Ok(())
}

fn sample_principal(state: &AppState, headers: &HeaderMap) -> Result<Principal, Response> {
    let principal = recording_principal(state, headers)?;
    if !principal.has_scope("transcript:write") {
        return Err(json_error(StatusCode::FORBIDDEN, "recording_forbidden", "请使用录音设备令牌", None));
    }
    Ok(principal)
}

pub(super) async fn get_voice_sample_text(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = sample_principal(&state, &headers) {
        return resp;
    }
    ([("cache-control", "no-store")], Json(json!({
        "adpcm": true,
        "sample_text": "以下是录制声纹，不需要保存到记忆。清晨的风吹过街角，路边的小店刚刚开门。我沿着河边慢慢走，看见树影落在水面上。走过那座小桥之后，我停下来听了一会儿鸟叫。"
    }))).into_response()
}

fn is_ima_adpcm_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.trim()
                .to_ascii_lowercase()
                .starts_with("audio/x-ima-adpcm")
        })
}

pub(super) async fn post_voice_sample(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let headers = req.headers();
    // Local consoles and recorders have distinct grants. Require both live credentials,
    // keep the recorder as the sample source and never accept a client-supplied role.
    let mut recorder = HeaderMap::new();
    let owner_present = if let Some(auth) = headers.get("x-memobaton-recorder") {
        match resolve_owner_auth(&state, headers, true) {
            Ok(Some(_)) => {}
            Ok(None) => return json_error(StatusCode::UNAUTHORIZED, "token_required", "需要本人凭据", None),
            Err(resp) => return resp,
        }
        recorder.insert("authorization", auth.clone());
        true
    } else {
        false
    };
    let principal = match sample_principal(&state, if owner_present { &recorder } else { headers }) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    // Boundary middleware already checks the value when present.
    if !headers.contains_key(INSTANCE_HEADER) {
        return json_error(StatusCode::CONFLICT, "instance_mismatch", "请选择本次采集的目标实例", None);
    }
    if let Err(resp) = check_recording_ingress(&state, headers, &principal.name, owner_present || principal.all_projects()) {
        return resp;
    }
    if state.store.read_only {
        return voice_review_error(StoreError::ReadOnly);
    }
    let is_adpcm = is_ima_adpcm_content_type(headers);
    let recording_id = headers.get("recording-id").cloned();
    let recording_id = recording_id.as_ref().map(|v| v.to_str().unwrap_or_default());
    let raw_body = match axum::body::to_bytes(req.into_body(), 120 * 32_000).await {
        Ok(body) => body,
        Err(_) => return json_error(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", "声纹样本最长 120 秒", None),
    };
    let pcm = if is_adpcm {
        match memobaton_core::audio::decode_ima_adpcm_s16le(&raw_body, 120 * 32_000) {
            Ok(decoded) => Bytes::from(decoded),
            Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid_audio", "声纹压缩数据无效", Some("invalid_audio")),
        }
    } else {
        raw_body
    };
    if let Some(dir) = state.store.db_path.parent() {
        if guided::check_disk_space_for_bytes(dir, pcm.len() as u64).is_err() {
            return json_error(StatusCode::INSUFFICIENT_STORAGE, "recording_storage_full", "磁盘空间不足", None);
        }
    }
    match ops::receive_voice_sample(&state.store, &principal.name, &principal.client, &pcm, recording_id) {
        Ok(row) => {
            let mut receipt = json!({"ok": true, "pending_id": row.id, "source": row.source, "duration_ms": row.duration_ms});
            if let Some(key) = recording_id {
                receipt["recording_id"] = json!(key);
            }
            Json(receipt).into_response()
        }
        Err(e) => voice_review_error(e),
    }
}

fn check_recording_target(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    source: &str,
) -> Result<(), Response> {
    let expected = get_header_compat(headers, INSTANCE_HEADER, LEGACY_INSTANCE_HEADER);
    if (expected.is_some() || query.get("client").is_some_and(|s| s == "phone"))
        && (state.instance_id.is_empty() || expected.and_then(|h| h.to_str().ok()) != Some(state.instance_id.as_str())) {
        return Err(json_error(StatusCode::CONFLICT, "instance_mismatch", "录音目标实例不匹配，请保留录音并重新核对目标", None));
    }

    check_recording_ingress(state, headers, source, false)
}

pub(super) async fn post_recordings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let source_name = match resolve_recording_source(&state, &headers, &query) {
        Ok(name) => name,
        Err(resp) => return resp,
    };

    if let Err(resp) = check_recording_target(&state, &headers, &query, &source_name) {
        return resp;
    }

    let recording_id = headers
        .get("recording-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !is_valid_recording_id(recording_id) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_recording",
            "录音数据无效",
            Some("invalid_recording"),
        );
    }

    let recorded_at_ms_raw = headers
        .get("recorded-at-ms")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let Ok(recorded_at_ms) = recorded_at_ms_raw.parse::<i64>() else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_recording",
            "录音数据无效",
            Some("invalid_recording"),
        );
    };
    let Some(device_at) = Utc.timestamp_millis_opt(recorded_at_ms).single() else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_recording",
            "录音数据无效",
            Some("invalid_recording"),
        );
    };

    let device_now_ms = headers.get("device-now-ms").and_then(|v| v.to_str().ok());
    let (at, _corrected) = correct_device_clock(device_at, device_now_ms);
    let min_time = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).single().unwrap();
    let max_time = Utc::now() + Duration::minutes(2);
    if at < min_time || at > max_time {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_recording",
            "录音时间超出允许范围",
            Some("invalid_recording"),
        );
    }

    let body = if is_ima_adpcm_content_type(&headers) {
        match memobaton_core::audio::decode_ima_adpcm_s16le(&body, MAX_RECORDING_BYTES) {
            Ok(decoded) => Bytes::from(decoded),
            Err(_) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_recording",
                    "录音压缩数据无效",
                    Some("invalid_recording"),
                );
            }
        }
    } else {
        body
    };
    if body.len() > MAX_RECORDING_BYTES {
        return json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "recording_too_large",
            "录音太长",
            Some("recording_too_large"),
        );
    }
    // The final clip carries the hint through the existing bound retry
    // queue. Exactly on a chunk boundary there is no PCM to persist.
    let manual = headers.get("recording-flush").is_some_and(|v| v == "1");
    if manual && get_header_compat(&headers, INSTANCE_HEADER, LEGACY_INSTANCE_HEADER).is_none() {
        return json_error(StatusCode::CONFLICT, "instance_mismatch", "请核对录音目标实例", None);
    }
    let accepted = || {
        if manual {
            match state.store.request_recording_flush(&source_name, recording_id, !body.is_empty()) {
                Ok(true) => {
                    state.plugins.notify_transcription_queue();
                    state.organizer.notify_new_segments();
                }
                Ok(false) => {}
                Err(_) => return json_error(StatusCode::SERVICE_UNAVAILABLE, "recording_unavailable",
                    "录音处理请求暂未保存", Some("recording_unavailable")),
            }
        }
        StatusCode::NO_CONTENT.into_response()
    };
    if manual && body.is_empty() {
        return accepted();
    }
    if body.is_empty() || body.len() % 2 != 0 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_recording",
            "录音数据无效",
            Some("invalid_recording"),
        );
    }

    let device_at_iso = to_iso(device_at);
    let digest = recording_digest(&device_at_iso, &body);

    // Check receipt first so idempotent replay avoids writing a duplicate WAV file,
    // backfills missing WAV files after SQLite-only restore, and never resurrects deleted recordings.
    match state.store.recording_receipt_state(&source_name, recording_id) {
        Ok(Some(rec)) => {
            if rec.digest != digest {
                return json_error(
                    StatusCode::CONFLICT,
                    "recording_conflict",
                    "这段录音已经保存过",
                    Some("recording_conflict"),
                );
            }
            if rec.deleted_at.as_deref().is_some_and(|s| !s.is_empty()) || rec.audio_path.is_none() {
                return StatusCode::NO_CONTENT.into_response();
            }
            let rel_path = rec.audio_path.unwrap();
            match memobaton_core::store::resolve_safe_audio_path(&state.store.audio_dir, &rel_path) {
                Ok(Some(_)) => return accepted(),
                Ok(None) => {
                    let dest = match memobaton_core::store::resolve_safe_new_audio_path(
                        &state.store.audio_dir,
                        &rel_path,
                    ) {
                        Ok(p) => p,
                        Err(_) => {
                            return json_error(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "recording_unavailable",
                                "录音路径不可用",
                                Some("recording_unavailable"),
                            );
                        }
                    };
                    match write_wav_synced(&dest, &body) {
                        Ok(()) => {}
                        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(err) => {
                            return json_error(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "recording_unavailable",
                                &format!("录音写入失败: {err}"),
                                Some("recording_unavailable"),
                            );
                        }
                    }
                    state.plugins.notify_transcription_queue();
                    maybe_trigger_implicit_recording_prepare(&state);
                    return accepted();
                }
                Err(_) => {
                    return json_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "recording_unavailable",
                        "录音路径不可用",
                        Some("recording_unavailable"),
                    );
                }
            }
        }
        Ok(None) => {}
        Err(err) => {
            return json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "recording_unavailable",
                &format!("录音状态检查失败: {err}"),
                Some("recording_unavailable"),
            );
        }
    }

    let filename = audio_filename(at, &source_name);
    let wav_path = state.store.audio_dir.join(&filename);

    if let Err(err) = write_wav_synced(&wav_path, &body) {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "recording_unavailable",
            &format!("录音写入失败: {err}"),
            Some("recording_unavailable"),
        );
    }

    match state
        .store
        .commit_recording(&source_name, recording_id, &digest, &filename, at, &body)
    {
        Ok(SaveRecordingOutcome::Saved { .. }) => {
            state.plugins.notify_transcription_queue();
            maybe_trigger_implicit_recording_prepare(&state);
            accepted()
        }
        Ok(SaveRecordingOutcome::Duplicate) => {
            let _ = std::fs::remove_file(&wav_path);
            accepted()
        }
        Ok(SaveRecordingOutcome::Conflict) => {
            let _ = std::fs::remove_file(&wav_path);
            json_error(
                StatusCode::CONFLICT,
                "recording_conflict",
                "这段录音已经保存过",
                Some("recording_conflict"),
            )
        }
        Err(StoreError::ReadOnly) => {
            let _ = std::fs::remove_file(&wav_path);
            json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "recording_unavailable",
                "database is read-only",
                Some("recording_unavailable"),
            )
        }
        Err(err) => {
            let _ = std::fs::remove_file(&wav_path);
            json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "recording_unavailable",
                &format!("录音保存失败: {err}"),
                Some("recording_unavailable"),
            )
        }
    }
}

const MAX_SERVED_AUDIO_BYTES: u64 = 64 * 1024 * 1024;

/// Parse a single RFC 9110 HTTP byte range header (`bytes=start-end`, `bytes=start-`, `bytes=-suffix`).
fn parse_single_byte_range(header: &str, file_size: u64) -> Option<(u64, u64)> {
    let trimmed = header.trim();
    let spec = trimmed.strip_prefix("bytes=")?.trim();
    if spec.is_empty() || spec.contains(',') || file_size == 0 {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        // Suffix range: bytes=-N
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = file_size.saturating_sub(suffix);
        Some((start, file_size - 1))
    } else if end_s.is_empty() {
        // Open-ended range: bytes=N-
        let start: u64 = start_s.parse().ok()?;
        if start >= file_size {
            return None;
        }
        Some((start, file_size - 1))
    } else {
        let start: u64 = start_s.parse().ok()?;
        let end: u64 = end_s.parse().ok()?;
        if start >= file_size || start > end {
            return None;
        }
        Some((start, end.min(file_size - 1)))
    }
}

fn parse_recording_audio_id(raw: &str) -> Result<i64, Response> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("a:").unwrap_or(trimmed);
    let id = stripped.parse::<i64>().map_err(|_| {
        json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "录音 ID 无效",
            None,
        )
    })?;
    if id <= 0 {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "录音 ID 必须为正整数",
            None,
        ));
    }
    Ok(id)
}

fn is_own_recording_source(p: &Principal, source: &str) -> bool {
    let own_agent = format!("agent:{}", p.id);
    if source == own_agent {
        return true;
    }
    let trimmed_name = p.name.trim();
    !trimmed_name.is_empty() && source == trimmed_name
}

pub(super) async fn get_recording_audio(
    State(state): State<Arc<AppState>>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    // Only a verified owner or a redeemed management pairing can play
    // recordings. Never infer this privilege from text access or client names.
    let Some(personal) = principal.as_ref().filter(|p| p.all_projects()) else {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "原音仅限本人或本人管理设备", None);
    };
    let policy = ReadPolicy::from_principal(personal);
    let audio_id = match parse_recording_audio_id(&raw_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let rec = match state.store.get_recording(audio_id) {
        Ok(Some(r)) => r,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "not_found", "未找到录音", None),
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
    };
    // Fail closed without leaking existence across unauthorized sources.
    if !policy.allows_source(&rec.source) {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到录音", None);
    }
    let safe_path = match memobaton_core::store::resolve_safe_audio_path(
        &state.store.audio_dir,
        &rec.path,
    ) {
        Ok(Some(p)) => p,
        Ok(None) | Err(_) => {
            return json_error(StatusCode::NOT_FOUND, "not_found", "录音文件不存在", None);
        }
    };

    let mut file = match tokio::fs::File::open(&safe_path).await {
        Ok(f) => f,
        Err(_) => return json_error(StatusCode::NOT_FOUND, "not_found", "录音文件不存在", None),
    };
    let meta = match file.metadata().await {
        Ok(m) if m.is_file() => m,
        _ => return json_error(StatusCode::NOT_FOUND, "not_found", "录音文件不存在", None),
    };
    let file_size = meta.len();
    if file_size > MAX_SERVED_AUDIO_BYTES {
        return json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "recording_too_large",
            "录音文件超出允许读取大小",
            None,
        );
    }

    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    if let Some(range_hdr) = headers.get(axum::http::header::RANGE) {
        let range_str = range_hdr.to_str().unwrap_or("");
        let Some((start, end)) = parse_single_byte_range(range_str, file_size) else {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            let h = resp.headers_mut();
            h.insert(
                axum::http::header::ACCEPT_RANGES,
                HeaderValue::from_static("bytes"),
            );
            if let Ok(cr) = HeaderValue::from_str(&format!("bytes */{file_size}")) {
                h.insert(axum::http::header::CONTENT_RANGE, cr);
            }
            h.insert(
                axum::http::header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            );
            h.insert(
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            return resp;
        };
        let len = end - start + 1;
        if let Err(e) = file.seek(std::io::SeekFrom::Start(start)).await {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
        let mut buf = Vec::with_capacity(len as usize);
        if let Err(e) = file.take(len).read_to_end(&mut buf).await {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
        let mut resp = (StatusCode::PARTIAL_CONTENT, buf).into_response();
        let h = resp.headers_mut();
        h.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("audio/wav"),
        );
        h.insert(
            axum::http::header::ACCEPT_RANGES,
            HeaderValue::from_static("bytes"),
        );
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{file_size}")) {
            h.insert(axum::http::header::CONTENT_RANGE, cr);
        }
        if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
            h.insert(axum::http::header::CONTENT_LENGTH, cl);
        }
        h.insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
        h.insert(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        return resp;
    }

    let mut buf = Vec::with_capacity(file_size as usize);
    if let Err(e) = file.read_to_end(&mut buf).await {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            &e.to_string(),
            None,
        );
    }
    let mut resp = (StatusCode::OK, buf).into_response();
    let h = resp.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("audio/wav"),
    );
    h.insert(
        axum::http::header::ACCEPT_RANGES,
        HeaderValue::from_static("bytes"),
    );
    if let Ok(cl) = HeaderValue::from_str(&file_size.to_string()) {
        h.insert(axum::http::header::CONTENT_LENGTH, cl);
    }
    h.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    h.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn parse_segment_id_for_audio(raw: &str) -> Result<i64, Response> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix("s:").unwrap_or(trimmed);
    let id = stripped.parse::<i64>().map_err(|_| {
        json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "转写片段 ID 无效",
            None,
        )
    })?;
    if id <= 0 {
        return Err(json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "转写片段 ID 必须为正整数",
            None,
        ));
    }
    Ok(id)
}

fn serve_wav_bytes(wav: Vec<u8>, headers: &HeaderMap) -> Response {
    let file_size = wav.len() as u64;
    if file_size > MAX_SERVED_AUDIO_BYTES {
        return json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "recording_too_large",
            "录音文件超出允许读取大小",
            None,
        );
    }
    if let Some(range_hdr) = headers.get(axum::http::header::RANGE) {
        let range_str = range_hdr.to_str().unwrap_or("");
        let Some((start, end)) = parse_single_byte_range(range_str, file_size) else {
            let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            let h = resp.headers_mut();
            h.insert(
                axum::http::header::ACCEPT_RANGES,
                HeaderValue::from_static("bytes"),
            );
            if let Ok(cr) = HeaderValue::from_str(&format!("bytes */{file_size}")) {
                h.insert(axum::http::header::CONTENT_RANGE, cr);
            }
            h.insert(
                axum::http::header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            );
            h.insert(
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            return resp;
        };
        let len = end - start + 1;
        let slice = wav[start as usize..=end as usize].to_vec();
        let mut resp = (StatusCode::PARTIAL_CONTENT, slice).into_response();
        let h = resp.headers_mut();
        h.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("audio/wav"),
        );
        h.insert(
            axum::http::header::ACCEPT_RANGES,
            HeaderValue::from_static("bytes"),
        );
        if let Ok(cr) = HeaderValue::from_str(&format!("bytes {start}-{end}/{file_size}")) {
            h.insert(axum::http::header::CONTENT_RANGE, cr);
        }
        if let Ok(cl) = HeaderValue::from_str(&len.to_string()) {
            h.insert(axum::http::header::CONTENT_LENGTH, cl);
        }
        h.insert(
            axum::http::header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
        h.insert(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        return resp;
    }

    let mut resp = (StatusCode::OK, wav).into_response();
    let h = resp.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("audio/wav"),
    );
    h.insert(
        axum::http::header::ACCEPT_RANGES,
        HeaderValue::from_static("bytes"),
    );
    if let Ok(cl) = HeaderValue::from_str(&file_size.to_string()) {
        h.insert(axum::http::header::CONTENT_LENGTH, cl);
    }
    h.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    h.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

pub(super) async fn get_segment_audio(
    State(state): State<Arc<AppState>>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let Some(personal) = principal.as_ref().filter(|p| p.all_projects()) else {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "原音仅限本人或本人管理设备",
            None,
        );
    };
    let policy = ReadPolicy::from_principal(personal);
    let segment_id = match parse_segment_id_for_audio(&raw_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let seg = match state.store.get_segment_by_id(segment_id) {
        Ok(Some(s)) => s,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "not_found", "未找到转写片段", None),
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
    };
    // Fail closed without leaking existence across unauthorized sources.
    if !policy.allows_source(&seg.source) {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到转写片段", None);
    }
    let store = Arc::clone(&state.store);
    let pcm = match tokio::task::spawn_blocking(move || store.read_segment_audio_pcm(segment_id))
        .await
    {
        Ok(Ok(Some(p))) => p,
        Ok(Ok(None)) => {
            // Stage 3·P0: If segment came from a remote center, fetch ONLY requested bytes on demand.
            if let Ok(Some(remote_ref)) =
                memobaton_core::center_sync::lookup_remote_media_for_segment(&state.store, segment_id)
            {
                if let Some(remote_audio_id) = remote_ref.remote_audio_id {
                    let has_range = headers.get(axum::http::header::RANGE).is_some();
                    let (offset, max_bytes) = headers
                        .get(axum::http::header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|r| r.strip_prefix("bytes="))
                        .and_then(|r| r.split_once('-'))
                        .map(|(a, b)| {
                            let start = a.trim().parse::<u64>().unwrap_or(0);
                            let end = b.trim().parse::<u64>().ok();
                            let len = end
                                .map(|e| e.saturating_sub(start).saturating_add(1) as usize)
                                .unwrap_or(2 * 1024 * 1024);
                            (start, len)
                        })
                        .unwrap_or((0, 2 * 1024 * 1024));
                    return match super::centers::fetch_remote_media_range(
                        &state,
                        &remote_ref.holder_member_id,
                        remote_audio_id,
                        offset,
                        max_bytes,
                    )
                    .await
                    {
                        Ok((bytes, total)) => {
                            let bytes_len = bytes.len() as u64;
                            let is_full = !has_range && offset == 0 && bytes_len == total;
                            let status = if is_full {
                                StatusCode::OK
                            } else {
                                StatusCode::PARTIAL_CONTENT
                            };
                            let mut resp = (status, bytes).into_response();
                            let h = resp.headers_mut();
                            h.insert(
                                axum::http::header::CONTENT_TYPE,
                                HeaderValue::from_static("audio/wav"),
                            );
                            h.insert(
                                axum::http::header::ACCEPT_RANGES,
                                HeaderValue::from_static("bytes"),
                            );
                            if let Ok(cl) = HeaderValue::from_str(&bytes_len.to_string()) {
                                h.insert(axum::http::header::CONTENT_LENGTH, cl);
                            }
                            h.insert(
                                axum::http::header::CACHE_CONTROL,
                                HeaderValue::from_static("no-store"),
                            );
                            h.insert(
                                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                                HeaderValue::from_static("nosniff"),
                            );
                            if !is_full && bytes_len > 0 {
                                let end = offset.saturating_add(bytes_len).saturating_sub(1);
                                if let Ok(cr) =
                                    HeaderValue::from_str(&format!("bytes {offset}-{end}/{total}"))
                                {
                                    h.insert(axum::http::header::CONTENT_RANGE, cr);
                                }
                            }
                            resp
                        }
                        Err(_) => json_error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "holder_offline",
                            "原音所在设备当前离线，上线后可按需回听",
                            None,
                        ),
                    };
                }
            }
            return json_error(StatusCode::NOT_FOUND, "not_found", "片段原音不存在", None);
        }
        Ok(Err(e)) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
    };
    let wav = memobaton_core::audio::encode_wav(&pcm);
    serve_wav_bytes(wav, &headers)
}

pub(super) async fn delete_recording(
    State(state): State<Arc<AppState>>,
    Path(raw_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = if has_auth_header(&headers) {
        let Some(token) = extract_bearer(&headers) else {
            return json_error(
                StatusCode::UNAUTHORIZED,
                "token_required",
                "需要有效的 Bearer 令牌",
                None,
            );
        };
        match state.store.verify_token(token) {
            Ok(Some(p)) => p,
            Ok(None) => {
                return json_error(
                    StatusCode::UNAUTHORIZED,
                    "token_required",
                    "令牌无效或已吊销",
                    None,
                );
            }
            Err(e) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &e.to_string(),
                    None,
                );
            }
        }
    } else if state.effective_require_token() {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要 Bearer 令牌",
            None,
        );
    } else {
        local_anonymous_owner()
    };

    if let Err(resp) = require_admin_header_only(&headers) {
        return resp;
    }

    // Legacy recordings have no project binding: reject `project:*` scoped non-owners fail-closed.
    if !principal.is_owner() && principal.scopes.iter().any(|s| s.starts_with("project:")) {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "项目受限令牌无权删除全局录音",
            None,
        );
    }

    let can_delete_any =
        principal.is_owner() || (principal.can_admin() && principal.has_scope("delete:any"));
    let can_delete_own = principal.has_scope("delete:own");
    if !can_delete_any && !can_delete_own {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "删除录音需要 delete:own 或 admin + delete:any 权限",
            None,
        );
    }

    let audio_id = match parse_recording_audio_id(&raw_id) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let rec = match state.store.get_recording(audio_id) {
        Ok(Some(r)) => r,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "not_found", "未找到录音", None),
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
                None,
            );
        }
    };

    // Enforce source allow-list for both `delete:own` and non-owner `admin + delete:any`,
    // returning 404 (matching GET /api/recordings/{id}/audio) to avoid leaking cross-source IDs.
    let policy = ReadPolicy::from_principal(&principal);
    if !principal.is_owner()
        && (!policy.allows_source(&rec.source)
            || (!can_delete_any && !is_own_recording_source(&principal, &rec.source)))
    {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到录音", None);
    }

    match state.store.delete_recording_with_segments(audio_id) {
        Ok(Some(outcome)) => {
            state.center_wake.notify_one();
            audit_best_effort(
                &state,
                &principal.name,
                "recording.delete",
                &format!("audio:{audio_id}"),
                &format!(
                    "source={} segments={} file_deleted={} file_missing={}",
                    outcome.source,
                    outcome.deleted_segments,
                    outcome.audio_file_deleted,
                    outcome.audio_file_missing
                ),
            );
            Json(outcome).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到录音", None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            &e.to_string(),
            None,
        ),
    }
}

// Use the resolved recording source, never a caller-supplied device header.
fn intake_key(source: &str) -> String {
    format!("listening.source_paused.{source}")
}

fn intake_paused(state: &AppState, source: &str) -> Result<bool, StoreError> {
    Ok(state.store.get_kv(&intake_key(source))?.as_deref() == Some("1"))
}

#[derive(serde::Serialize)]
struct IntakeSource {
    name: String,
    label: String,
    local: bool,
    paused: bool,
}

fn intake_sources(state: &AppState) -> Result<Vec<IntakeSource>, StoreError> {
    let devices = ops::list_devices(&state.store)?;
    let mut sources = Vec::new();
    let mut add = |name: String, label: String, local: bool| -> Result<(), StoreError> {
        if devices.iter().any(|d| d.status == "removed" && (d.id == name || d.source_name == name)) {
            return Ok(());
        }
        let paused = intake_paused(state, &name)?;
        sources.push(IntakeSource { name, label, local, paused });
        Ok(())
    };
    if !state.effective_require_token() {
        add(local_recording_source(), String::new(), true)?;
    }
    for token in state.store.active_tokens_matching(can_upload_recording)? {
        let label = devices.iter().find(|d| d.source_name == token.name || d.id == token.name)
            .map(|d| d.name.clone()).filter(|n| !n.is_empty()).unwrap_or(token.display_name);
        add(token.name, label, token.via == "pair-local")?;
    }
    sources.sort_by_key(|s| !s.local);
    Ok(sources)
}

pub(super) async fn list_intake_sources(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) { return resp; }
    match intake_sources(&state) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(err) => recording_guard_error(err),
    }
}

#[derive(Deserialize)]
pub(super) struct IntakeChange {
    name: String,
    paused: bool,
}

// A separate endpoint prevents older hubs from treating a source change as a global pause.
pub(super) async fn pause_intake_source(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(change): Json<IntakeChange>,
) -> Response {
    let owner = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match intake_sources(&state) {
        Err(err) => return recording_guard_error(err),
        Ok(items) if !items.iter().any(|item| item.name == change.name) =>
            return json_error(StatusCode::NOT_FOUND, "unknown_source", "录音来源不可用", None),
        _ => {}
    }
    if let Err(err) = state.store.set_kv(&intake_key(&change.name), if change.paused { "1" } else { "0" }) {
        return recording_guard_error(err);
    }
    audit_best_effort(&state, &owner.name, if change.paused { "listening.pause" } else { "listening.resume" },
        "recording", &change.name);
    Json(json!({ "paused": change.paused })).into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct ListeningPauseBody {
    paused: bool,
    #[serde(default)]
    reason: String,
}

pub(super) async fn post_admin_listening_pause(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ListeningPauseBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let reason_opt = Some(body.reason.trim()).filter(|s| !s.is_empty());
    match ops::set_listening_paused(&state.store, body.paused, reason_opt) {
        Ok(status) => {
            audit_best_effort(
                &state,
                &principal.name,
                if body.paused { "listening.pause" } else { "listening.resume" },
                "recording",
                body.reason.trim(),
            );
            Json(status).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn get_admin_devices(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    match ops::list_devices(&state.store) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RegisterDeviceBody {
    #[serde(default)]
    id: Option<String>,
    name: String,
    kind: String,
    #[serde(default)]
    source_name: Option<String>,
}

pub(super) async fn post_admin_devices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<RegisterDeviceBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let id = body
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("dev-{}", &generate_uuid_v4()[..8]));
    let source_name = body
        .source_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&id);
    match ops::register_device(&state.store, &id, body.name.trim(), body.kind.trim(), source_name) {
        Ok(rec) => {
            audit_best_effort(&state, &principal.name, "device.register", &rec.id, &rec.name);
            Json(rec).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RenameDeviceBody {
    name: String,
}

pub(super) async fn patch_admin_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<RenameDeviceBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match ops::rename_device(&state.store, &id, &body.name) {
        Ok(Some(rec)) => {
            audit_best_effort(&state, &principal.name, "device.rename", &rec.id, &rec.name);
            Json(rec).into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到设备", None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(StoreError::Io(msg)) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn delete_admin_device(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match ops::remove_device(&state.store, &id) {
        Ok(removed) => {
            if removed {
                audit_best_effort(&state, &principal.name, "device.remove", &id, "");
            }
            Json(json!({ "ok": removed, "removed": removed })).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn post_recordings_prepare(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let source = match resolve_recording_source(&state, &headers, &query) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_recording_target(&state, &headers, &query, &source) {
        return resp;
    }

    let summary = match prepare_recording_pipeline(&state, true, None, None) {
        Ok(summary) => summary,
        Err(resp) => return resp,
    };
    audit_best_effort(&state, &source, "recording.prepare", "recording", "");
    Json(json!({
        "ok": true,
        "recording_ready": true,
        "missing_dependency": summary.missing_dependency,
        "transcription_enabled": summary.transcription_enabled,
        "voiceprint_enabled": summary.voiceprint_enabled,
        "asr_ready": summary.asr_ready,
        "voiceprint_ready": summary.voiceprint_ready,
        "preparing": summary.preparing,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CloudDraft {
    base_url: String,
    #[serde(default)]
    api_key: String,
    model: Option<String>,
    cloud_consent: bool,
}

impl CloudDraft {
    fn config(self, state: &AppState, headers: &HeaderMap) -> Result<CloudAsrConfig, Response> {
        resolve_owner_principal(state, headers, true)?;
        if !self.cloud_consent {
            return Err(json_error(StatusCode::FORBIDDEN, "cloud_consent_required", "需要授权才能访问云端", None));
        }
        Ok(CloudAsrConfig {
            base_url: self.base_url,
            api_key: self.api_key,
            model: self.model.unwrap_or_else(|| "whisper-1".into()),
            language: None,
            cloud_consent: self.cloud_consent,
        })
    }
}

pub(super) async fn cloud_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CloudDraft>,
) -> Response {
    let cfg = match body.config(&state, &headers) {
        Ok(cfg) => cfg,
        Err(resp) => return resp,
    };
    match asr::cloud_model_ids(&cfg).await {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        Err(_) => json_error(StatusCode::BAD_GATEWAY, "model_list_unavailable", "无法获取模型列表", None),
    }
}

pub(super) async fn test_cloud_speech(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CloudDraft>,
) -> Response {
    let cfg = match body.config(&state, &headers) {
        Ok(cfg) => cfg,
        Err(resp) => return resp,
    };
    // Original formant synthesis of “One, two, three”. No voice recordings,
    // third-party voices, models or runtime access to the recording store.
    const SAMPLE: &[u8] = include_bytes!("../../assets/one-two-three.wav");
    let duration_ms = (SAMPLE.len() as u64 - 44) / 32;
    let request = asr::transcribe_wav_openai_compat(&cfg, SAMPLE, duration_ms);
    let rows = match tokio::time::timeout(std::time::Duration::from_secs(20), request).await {
        Ok(Ok(rows)) => rows,
        Ok(Err(_)) => return json_error(StatusCode::BAD_GATEWAY, "cloud_asr_failed", "样音识别失败", None),
        Err(_) => return json_error(StatusCode::GATEWAY_TIMEOUT, "cloud_timeout", "样音识别超时", None),
    };
    let text = rows.iter().map(|row| row.text.trim()).collect::<Vec<_>>().join(" ");
    if text.trim().is_empty() {
        return json_error(StatusCode::BAD_GATEWAY, "empty_transcript", "没有有效的识别结果", None);
    }
    Json(json!({ "text": text })).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RetranscribeBody {
    #[serde(default)]
    provider: Option<String>, // "local" | "cloud"
    #[serde(default)]
    cloud_consent: Option<bool>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    language: Option<String>,
}

pub(super) async fn post_recording_retranscribe(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(body): Json<RetranscribeBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let Some(rec) = state.store.get_recording(id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到录音", None);
    };
    let safe_path =
        match memobaton_core::store::resolve_safe_audio_path(&state.store.audio_dir, &rec.path) {
            Ok(Some(p)) => p,
            Ok(None) => {
                return json_error(StatusCode::NOT_FOUND, "not_found", "录音文件不存在", None)
            }
            Err(msg) => return json_error(StatusCode::BAD_REQUEST, "invalid_path", msg, None),
        };
    let wav_bytes = match tokio::fs::read(&safe_path).await {
        Ok(b) => b,
        Err(e) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &format!("读取录音失败: {e}"),
                None,
            )
        }
    };
    let pcm = match decode_wav_pcm16_mono_16k(&wav_bytes) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, "invalid_audio", &e, None),
    };
    let duration_ms = ((pcm.len() as u64) * 1000) / 32_000;
    let mode = body
        .provider
        .as_deref()
        .unwrap_or("local")
        .trim()
        .to_ascii_lowercase();

    use memobaton_core::transcription_worker::{align_transcript, recognize_local};
    if mode == "cloud" && body.cloud_consent != Some(true) {
        return json_error(
            StatusCode::FORBIDDEN,
            "cloud_consent_required",
            "发送录音前需要明确授权",
            None,
        );
    }
    if state.store.has_segment_corrections(id).unwrap_or(true) {
        return json_error(
            StatusCode::CONFLICT,
            "segment_protected",
            "已有人工修订或待确认的说话人，保留原转写",
            None,
        );
    }
    if !matches!(mode.as_str(), "local" | "cloud") {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "未知语音识别方式",
            None,
        );
    }
    let db = state.store.clone();
    let voice = state.voiceprint.clone();
    let result = if mode == "cloud" {
        let cfg = CloudAsrConfig {
            base_url: body.base_url.unwrap_or_default(),
            model: body.model.unwrap_or_else(|| "whisper-1".to_string()),
            api_key: body.api_key.unwrap_or_default(),
            language: body.language.clone(),
            cloud_consent: true,
        };
        match asr::transcribe_with_tracks(&cfg, &wav_bytes, duration_ms).await {
            Ok((utterances, Some(tracks))) => memobaton_core::transcription_worker::Recognition {
                utterances,
                labels: tracks.into_iter().map(Some).collect(),
                speaker_failed: false,
            },
            Ok((u, None)) => match tokio::task::spawn_blocking(move || {
                align_transcript(&db, voice.as_ref(), &pcm, u)
            })
            .await
            {
                Ok(result) => result,
                Err(_) => {
                    return json_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "speaker_error",
                        "说话人区分异常",
                        None,
                    )
                }
            },
            Err(e) => {
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    "cloud_asr_failed",
                    &e.message,
                    None,
                );
            }
        }
    } else {
        let provider = state.plugins.asr_provider();
        if !provider.is_available() {
            return json_error(
                StatusCode::FAILED_DEPENDENCY,
                "missing_dependency",
                "本地转写模型或动态库未就绪（绝不自动切换云端）",
                None,
            );
        }
        let lang = body.language.clone();
        let res = tokio::task::spawn_blocking(move || {
            let req = asr::AsrRequest {
                pcm,
                language: lang,
                timeout: std::time::Duration::from_secs(120),
            };
            recognize_local(&db, provider.as_ref(), voice.as_ref(), req)
        })
        .await;
        match res {
            Ok(Ok(u)) => u,
            Ok(Err(e)) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "asr_failed",
                    &e.message,
                    None,
                );
            }
            Err(e) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &e.to_string(),
                    None,
                );
            }
        }
    };

    let ended_at = DateTime::parse_from_rfc3339(&rec.started_at)
        .ok()
        .map(|dt| to_iso(dt.with_timezone(&Utc) + Duration::milliseconds(duration_ms as i64)))
        .unwrap_or_else(|| rec.started_at.clone());

    let utterances = result.utterances;
    if let Err(e) = state.store.commit_recognition(
        rec.id,
        rec.source_id,
        &rec.started_at,
        &ended_at,
        &utterances,
        &result.labels,
        result.speaker_failed,
        false,
    ) {
        if matches!(&e,StoreError::Sqlite(m) if m.starts_with("conflict:")) {
            return json_error(
                StatusCode::CONFLICT,
                "segment_protected",
                &e.to_string(),
                None,
            );
        }
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            &e.to_string(),
            None,
        );
    }

    state
        .semantic
        .spawn_background_index(Arc::clone(&state.store), 16);
    state.organizer.notify_new_segments();
    audit_best_effort(
        &state,
        &principal.name,
        "recording.retranscribe",
        &format!("audio:{}", rec.id),
        &format!("provider={mode} segments={}", utterances.len()),
    );
    Json(json!({
        "ok": true,
        "recording_id": rec.id,
        "provider": mode,
        "segments_count": utterances.len(),
        "utterances": utterances,
        "speaker_failed": result.speaker_failed,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use memobaton_core::asr::AsrUtterance;
    use memobaton_core::audio_stitch::{AudioSpan, StitchedUtterance, BYTES_PER_MS};
    use tower::ServiceExt;

    #[tokio::test]
    async fn segment_audio_endpoint_serves_stitched_wav_with_ranges_and_auth() {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-seg-audio-test-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = crate::ServerConfig {
            data_dir: dir.clone(),
            require_token: true,
            ..Default::default()
        };
        let state = AppState::new(&cfg).unwrap();
        let owner_tok = "lkt_owner_audio_test_0001";
        let reader_tok = "lkt_reader_audio_test_0002";
        state
            .store
            .insert_token("owner", owner_tok, &["owner"], "desktop")
            .unwrap();
        state
            .store
            .insert_token("reader", reader_tok, &["memory:read"], "agent")
            .unwrap();

        let base = DateTime::parse_from_rfc3339("2026-06-01T12:00:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let p1 = 500i16.to_le_bytes().repeat(10_000 * 16);
        let p2 = 900i16.to_le_bytes().repeat(10_000 * 16);
        write_wav_synced(&state.store.audio_dir.join("c1.wav"), &p1).unwrap();
        write_wav_synced(&state.store.audio_dir.join("c2.wav"), &p2).unwrap();

        let a1 = match state
            .store
            .commit_recording("mic-a", "000000000000000000000011", "dg1", "c1.wav", base, &p1)
            .unwrap()
        {
            SaveRecordingOutcome::Saved { audio_id } => audio_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let a2 = match state
            .store
            .commit_recording(
                "mic-a",
                "000000000000000000000012",
                "dg2",
                "c2.wav",
                base + Duration::seconds(10),
                &p2,
            )
            .unwrap()
        {
            SaveRecordingOutcome::Saved { audio_id } => audio_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let source_id = state.store.get_recording(a1).unwrap().unwrap().source_id;
        let ids = state
            .store
            .commit_stitched_recognition(
                source_id,
                &[StitchedUtterance {
                    utterance: AsrUtterance {
                        start_ms: 0,
                        end_ms: 7_000,
                        text: "跨片段无缝播放测试".into(),
                        language: Some("zh".into()),
                    },
                    speaker_label: None,
                    started_at: to_iso(base + Duration::seconds(7)),
                    ended_at: to_iso(base + Duration::seconds(14)),
                    primary_audio_id: a1,
                    spans: vec![
                        AudioSpan {
                            audio_id: a1,
                            seq: 0,
                            offset_ms: 7_000,
                            duration_ms: 3_000,
                        },
                        AudioSpan {
                            audio_id: a2,
                            seq: 1,
                            offset_ms: 0,
                            duration_ms: 4_000,
                        },
                    ],
                }],
                &[a1, a2],
                false,
            )
            .unwrap();
        let seg_id = ids[0];
        let app = crate::api::build_router(state.clone());

        // Non-owner token is forbidden.
        let resp_forbidden = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/segments/{seg_id}/audio"))
                    .header("authorization", format!("Bearer {reader_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_forbidden.status(), StatusCode::FORBIDDEN);

        // Full response returns continuous 7s WAV with required security headers.
        let resp_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/segments/{seg_id}/audio"))
                    .header("authorization", format!("Bearer {owner_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_ok.status(), StatusCode::OK);
        assert_eq!(resp_ok.headers().get("content-type").unwrap(), "audio/wav");
        assert_eq!(resp_ok.headers().get("accept-ranges").unwrap(), "bytes");
        assert_eq!(resp_ok.headers().get("cache-control").unwrap(), "no-store");
        assert_eq!(
            resp_ok.headers().get("x-content-type-options").unwrap(),
            "nosniff"
        );
        let body = axum::body::to_bytes(resp_ok.into_body(), usize::MAX)
            .await
            .unwrap();
        let pcm = decode_wav_pcm16_mono_16k(&body).unwrap();
        assert_eq!(pcm.len(), 7_000 * BYTES_PER_MS);
        assert_eq!(&pcm[..3_000 * BYTES_PER_MS], &p1[7_000 * BYTES_PER_MS..]);
        assert_eq!(&pcm[3_000 * BYTES_PER_MS..], &p2[..4_000 * BYTES_PER_MS]);

        // Byte range request returns 206 Partial Content.
        let resp_range = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/segments/s:{seg_id}/audio"))
                    .header("authorization", format!("Bearer {owner_tok}"))
                    .header("range", "bytes=0-99")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp_range.headers().get("content-range").unwrap(),
            &format!("bytes 0-99/{}", body.len())
        );
        let range_body = axum::body::to_bytes(resp_range.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(range_body.as_ref(), &body[..100]);

        // Out-of-bounds range returns 416.
        let resp_416 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/segments/{seg_id}/audio"))
                    .header("authorization", format!("Bearer {owner_tok}"))
                    .header("range", "bytes=999999999-")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_416.status(), StatusCode::RANGE_NOT_SATISFIABLE);

        // Fallback for legacy segment with no segment_audio_spans rows slices primary clip.
        let legacy_ids = state
            .store
            .commit_recognition(
                a1,
                source_id,
                &to_iso(base),
                &to_iso(base + Duration::seconds(10)),
                &[AsrUtterance {
                    start_ms: 2_000,
                    end_ms: 5_000,
                    text: "旧单切片记录".into(),
                    language: Some("zh".into()),
                }],
                &[],
                false,
                false,
            )
            .unwrap();
        let legacy_id = legacy_ids[0];
        let resp_legacy = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/segments/{legacy_id}/audio"))
                    .header("authorization", format!("Bearer {owner_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_legacy.status(), StatusCode::OK);
        let legacy_body = axum::body::to_bytes(resp_legacy.into_body(), usize::MAX)
            .await
            .unwrap();
        let legacy_pcm = decode_wav_pcm16_mono_16k(&legacy_body).unwrap();
        assert_eq!(legacy_pcm.len(), 3_000 * BYTES_PER_MS);
        assert_eq!(&legacy_pcm[..], &p1[2_000 * BYTES_PER_MS..5_000 * BYTES_PER_MS]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
