use super::{
    audit_best_effort, json_error, require_admin_header_only, resolve_actor_principal,
    resolve_owner_auth, resolve_owner_principal, resolve_read_auth,
};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::audio::decode_wav_pcm16_mono_16k;
use memobaton_core::store::{Principal, StoreError};
use memobaton_core::{ops, resources};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

fn history_available(state: &AppState) -> bool {
    !state.store.read_only && !state.plugins.is_low_power()
        && !state.plugins.is_explicitly_disabled_or_uninstalled("voiceprint")
        && state.voiceprint.is_available()
}

pub(super) async fn get_admin_voiceprint(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let profiles = match ops::list_voiceprint_profiles(&state.store) {
        Ok(rows) => rows,
        Err(e) => return voice_review_error(e),
    };
    let pending_count = match ops::list_pending_voiceprints(&state.store, false) {
        Ok(rows) => rows.len(),
        Err(e) => return voice_review_error(e),
    };
    let available = state.voiceprint.is_available();
    Json(json!({
        "available": available,
        "installed": available,
        "history_available": history_available(&state),
        "loaded": state.voiceprint.is_loaded(),
        "diarization_loaded": state.voiceprint.diarization_loaded(),
        "provider": state.voiceprint.name(),
        "profiles": profiles,
        "pending_count": pending_count,
        "asset_bytes": state.voiceprint.asset_bytes(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct ForgetVoiceprintBody {
    id_or_label: String,
}

pub(super) async fn post_admin_voiceprint_forget(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ForgetVoiceprintBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match ops::forget_voiceprint(&state.store, body.id_or_label.trim()) {
        Ok(removed) => {
            if removed {
                audit_best_effort(&state, &principal.name, "voiceprint.forget", body.id_or_label.trim(), "");
            }
            Json(json!({ "ok": removed, "removed": removed })).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PendingVoiceprintQuery {
    sample_id: Option<String>,
    include_resolved: Option<bool>,
}

// Management pairing is derived by the store on verification. It does not
// confer access to the owner's queue, profile audio, replacement or deletion.
fn sample_reviewer(state: &AppState, headers: &HeaderMap) -> Result<Principal, Response> {
    match resolve_read_auth(state, headers, false)? {
        Some(p) if p.all_projects() && p.has_scope("transcript:write") => Ok(p),
        Some(_) => Err(json_error(StatusCode::FORBIDDEN, "permission_denied", "需要本人管理权限", None)),
        None => Err(json_error(StatusCode::UNAUTHORIZED, "token_required", "需要本人凭据", None)),
    }
}

fn review_sample(state: &AppState, p: &Principal, id: &str) -> Result<ops::PendingVoiceprint, Response> {
    let item = ops::voice_sample_by_id(&state.store, id).map_err(voice_review_error)?;
    item.filter(|row| p.is_owner() || (row.source.as_ref() == Some(&p.name)
        && row.device_kind.as_ref() == Some(&p.client) && row.segment_id.is_none()))
        .ok_or_else(|| json_error(StatusCode::NOT_FOUND, "not_found", "声纹样本不存在", None))
}

pub(super) async fn get_sample_profiles(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = sample_reviewer(&state, &headers) { return resp; }
    match ops::list_voiceprint_profiles(&state.store) {
        Ok(rows) => Json(json!({
            "available": state.voiceprint.is_available(),
            "profiles": rows.iter().map(|p| json!({"id": p.id, "label": p.label})).collect::<Vec<_>>(),
        })).into_response(),
        Err(e) => voice_review_error(e),
    }
}

pub(super) async fn get_admin_voiceprint_pending(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<PendingVoiceprintQuery>,
) -> Response {
    if let Some(id) = query.sample_id {
        return match sample_reviewer(&state, &headers).and_then(|p| review_sample(&state, &p, &id)) {
            Ok(row) => Json(json!({"items": [row]})).into_response(),
            Err(resp) => resp,
        };
    }
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    match ops::list_pending_voiceprints(&state.store, query.include_resolved.unwrap_or(false)) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ResolveVoiceprintBody {
    action: String,
    speaker_label: Option<String>,
    replace_profile_id: Option<String>,
    append_profile_id: Option<String>,
}

pub(super) fn voice_review_error(e: StoreError) -> Response {
    match e {
        StoreError::ReadOnly => json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None),
        StoreError::Sqlite(m) if m.starts_with("conflict:") => json_error(StatusCode::CONFLICT, "conflict", &m, None),
        StoreError::Io(m) if m.contains("missing_dependency") => json_error(StatusCode::FAILED_DEPENDENCY, "missing_dependency", "声纹引擎尚未就绪，样本已保留", None),
        StoreError::Io(m) if m.starts_with("pending voiceprint not found") => json_error(StatusCode::NOT_FOUND, "not_found", "待确认样本不存在", None),
        StoreError::Io(m) if m.starts_with("invalid_audio:") => json_error(StatusCode::BAD_REQUEST, "invalid_audio", &m, None),
        StoreError::Io(m) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &m, None),
        _ => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "无法处理声纹样本", None),
    }
}

pub(super) async fn get_pending_voice_audio(
    State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap,
) -> Response {
    match sample_reviewer(&state, &headers) {
        Ok(p) if !p.is_owner() => {
            if let Err(resp) = review_sample(&state, &p, &id) { return resp; }
        }
        Ok(_) => {}
        Err(resp) => return resp,
    }
    voice_audio_response(ops::pending_voice_sample_pcm(&state.store, &id))
}

pub(super) async fn get_profile_voice_audio(
    State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap,
) -> Response {
    match resolve_owner_auth(&state, &headers, false) {
        Ok(Some(_)) => {}
        Ok(None) => return json_error(StatusCode::UNAUTHORIZED, "token_required", "需要本人凭据", None),
        Err(resp) => return resp,
    }
    voice_audio_response(ops::voiceprint_profile_pcm(&state.store, &id))
}

fn voice_audio_response(result: Result<Option<Vec<u8>>, StoreError>) -> Response {
    match result {
        Ok(Some(pcm)) => (
            [("content-type", "audio/wav"), ("cache-control", "private, no-store"), ("x-content-type-options", "nosniff")],
            memobaton_core::audio::encode_wav(&pcm),
        ).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "声纹样本不存在", None),
        Err(e) => voice_review_error(e),
    }
}

pub(super) async fn post_admin_voiceprint_pending_resolve(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ResolveVoiceprintBody>,
) -> Response {
    if let Err(resp) = require_admin_header_only(&headers) { return resp; }
    let actor = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !actor.is_owner() {
        if !actor.all_projects() || !actor.has_scope("transcript:write")
            || body.action == "reject" || body.replace_profile_id.is_some() {
            return json_error(StatusCode::FORBIDDEN, "permission_denied", "仅可登记或追加本机声纹", None);
        }
        if let Err(resp) = review_sample(&state, &actor, &id) { return resp; }
    }
    let target = match (&*body.action, body.replace_profile_id, body.append_profile_id) {
        ("append", None, Some(id)) if !id.trim().is_empty() => Some(id),
        ("confirm", id, None) => id,
        ("reject", None, None) => None,
        _ => return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请指定与操作匹配的声纹档案", None),
    };
    let app = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        ops::resolve_pending_with_provider(
            &app.store, &id, &body.action, body.speaker_label.as_deref(),
            app.voiceprint.as_ref(), target.as_deref(),
        )
    }).await;
    match result {
        Ok(Ok(rec)) => {
            if rec.segment_id.is_some(){state.organizer.notify_new_segments();}
            audit_best_effort(&state, &actor.name, "voiceprint.review", &rec.id, &rec.status);
            Json(rec).into_response()
        }
        Ok(Err(e)) => voice_review_error(e),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "声纹处理失败", None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct EnrollVoiceprintBody {
    #[serde(default)]
    create_only: bool,
    append_profile_id: Option<String>,
    label: String,
    #[serde(default)]
    wav_base64: Option<String>,
    #[serde(default)]
    recording_id: Option<i64>,
}

pub(super) async fn post_admin_voiceprint_enroll(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<EnrollVoiceprintBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let label = body.label.trim();
    if label.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "声纹标签 label 不能为空", None);
    }

    // Keep create_only on clip requests so older hubs cannot replace a profile.
    if body.append_profile_id.is_some() && (!body.create_only || body.wav_base64.is_none() || body.recording_id.is_some()) {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "追加需要指定档案和声音片段", None);
    }
    let mut origin = None;
    let wav_bytes = if let Some(ref b64) = body.wav_base64 {
        match resources::decode_base64_flexible(b64) {
            Ok(bytes) => bytes,
            Err(e) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    &format!("wav_base64 解码失败: {e}"),
                    None,
                )
            }
        }
    } else if let Some(rec_id) = body.recording_id {
        let Some(rec) = state.store.get_recording(rec_id).ok().flatten() else {
            return json_error(StatusCode::NOT_FOUND, "not_found", "未找到指定录音", None);
        };
        origin = Some((rec.source,rec.source_kind));
        let safe_path = match memobaton_core::store::resolve_safe_audio_path(
            &state.store.audio_dir,
            &rec.path,
        ) {
            Ok(Some(p)) => p,
            Ok(None) => return json_error(StatusCode::NOT_FOUND, "not_found", "录音文件不存在", None),
            Err(msg) => return json_error(StatusCode::BAD_REQUEST, "invalid_path", msg, None),
        };
        match tokio::fs::read(&safe_path).await {
            Ok(bytes) => bytes,
            Err(e) => {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    &format!("读取录音失败: {e}"),
                    None,
                )
            }
        }
    } else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "请提供 wav_base64 或 recording_id",
            None,
        );
    };

    let pcm = match decode_wav_pcm16_mono_16k(&wav_bytes) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, "invalid_audio", &e, None),
    };

    if !state.voiceprint.is_available() {
        return json_error(
            StatusCode::FAILED_DEPENDENCY,
            "missing_dependency",
            "未安装声纹识别动态库或模型（libsherpa-onnx-c-api 与 voiceprint .onnx），无法注册声纹",
            None,
        );
    }

    let app = state.clone();
    let name = label.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        if let Some(target) = body.append_profile_id {
            return ops::append_owner_clip(&app.store, app.voiceprint.as_ref(), &name, &target, &pcm);
        }
        ops::enroll_owner_voiceprint(
            &app.store, app.voiceprint.as_ref(), &name, &pcm,
            origin.as_ref().map(|(source,_)| source.as_str()),
            origin.as_ref().map(|(_,kind)| kind.as_str()), body.create_only,
        )
    }).await;
    let Ok(result) = result else {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "声纹处理失败", None);
    };
    match result {
        Ok(profile) => {
            audit_best_effort(&state, &principal.name, "voiceprint.enroll", &profile.label, "");
            Json(json!({ "ok": true, "profile": profile })).into_response()
        }
        Err(StoreError::Sqlite(m)) if m == "conflict: duplicate clip" => {
            json_error(StatusCode::CONFLICT, "duplicate_clip", "该档案已收录此片段", None)
        }
        Err(StoreError::Sqlite(m)) if m.starts_with("conflict:") => {
            json_error(StatusCode::CONFLICT, "profile_exists", "已有同名声纹", None)
        }
        Err(StoreError::Io(m)) if m.starts_with("invalid_audio:") => {
            json_error(StatusCode::BAD_REQUEST, "invalid_audio", "没有可用声音，请检查音量或重新录制", None)
        }
        Err(StoreError::Io(m)) if m.contains("missing_dependency") => {
            json_error(StatusCode::FAILED_DEPENDENCY, "missing_dependency", &m, None)
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "voiceprint_error", &e.to_string(), None),
    }
}

#[derive(Deserialize)]
pub(super) struct HistoryRequest {
    confirm: bool,
    cursor: Option<memobaton_core::store::voice_history::Cursor>,
}

pub(super) async fn post_history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<HistoryRequest>,
) -> Response {
    let owner = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !body.confirm {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请确认历史重识别", None);
    }
    if !history_available(&state) {
        return json_error(StatusCode::FAILED_DEPENDENCY, "missing_dependency", "本地声纹模型不可用", None);
    }
    if body.cursor.is_none() {
        audit_best_effort(&state, &owner.name, "voiceprint.history", "segments", "");
    }
    let app = state.clone();
    match tokio::task::spawn_blocking(move || {
        memobaton_core::store::voice_history::rematch(&app.store, app.voiceprint.as_ref(), body.cursor)
    }).await {
        Ok(Ok(batch)) => Json(batch).into_response(),
        Ok(Err(e)) => voice_review_error(e),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", "历史重识别失败", None),
    }
}
