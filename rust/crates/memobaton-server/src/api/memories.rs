use super::{
    audit_best_effort, json_error, map_handoff_error, require_admin_header_only,
    resolve_actor_principal, resolve_owner_principal, resolve_read_auth,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::access::ReadPolicy;
use memobaton_core::semantic;
use memobaton_core::semantic::DEFAULT_RRF_K;
use memobaton_core::store::{FeedItem, FeedQuery, MemoryItem, SegmentItem, StoreError};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct MemoriesQuery {
    device: Option<String>,
    audio_id: Option<i64>,
    limit: Option<usize>,
    offset: Option<usize>,
    cursor: Option<String>,
    source: Option<String>,
    kind: Option<String>,
    q: Option<String>,
    since: Option<String>,
    until: Option<String>,
    date: Option<String>,
    hybrid: Option<bool>,
}

fn resolve_offset(offset: Option<usize>, cursor: Option<&str>) -> usize {
    if let Some(off) = offset {
        return off.min(100_000);
    }
    cursor
        .map(str::trim)
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0)
        .min(100_000)
}

fn memory_to_json(m: &MemoryItem) -> Value {
    let mut obj = json!({
        "id": format!("m:{}", m.id),
        "kind": m.kind,
        "text": m.text,
        "source": m.source,
        "source_kind": m.source_kind,
        "time": m.covers_from.as_deref().unwrap_or(&m.created_at),
        "created_at": m.created_at,
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(v) = &m.covers_from {
            map.insert("covers_from".to_string(), json!(v));
        }
        if let Some(v) = &m.covers_to {
            map.insert("covers_to".to_string(), json!(v));
            map.insert("ended".to_string(), json!(v));
        }
        if let Some(v) = m.confidence {
            map.insert("confidence".to_string(), json!(v));
        }
        if let Some(v) = &m.title {
            map.insert("title".to_string(), json!(v));
        }
        if let Some(v) = &m.details {
            if let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(v) {
                if fields.get("transcript_changed") == Some(&Value::Bool(true)) {
                    map.insert("needs_refresh".to_string(), json!(true));
                }
                map.insert("details".to_string(),Value::Object(fields));
            }
        }
        if let Some(v) = &m.edited_at {
            map.insert("edited".to_string(), json!(v));
        }
        if let Some(v) = &m.edited_by {
            map.insert("edited_by".to_string(), json!(v));
        }
    }
    obj
}

fn segment_to_memory_json(seg: &SegmentItem) -> Value {
    let mut obj = json!({
        "id": format!("s:{}", seg.id),
        "kind": "segment",
        "text": seg.text,
        "source": seg.source,
        "source_kind": seg.source_kind,
        "time": seg.started_at,
        "ended": seg.ended_at,
        "has_audio": seg.has_audio,
        "speaker_confirmed": seg.speaker_confirmed,
        "text_corrected": seg.text_corrected,
        "skipped": seg.skipped,
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(v) = &seg.revised_text {
            map.insert("revised_text".to_string(), json!(v));
        }
        if let Some(v) = seg.audio_id {
            map.insert("audio_id".to_string(), json!(v));
        }
        if let Some(v) = &seg.language {
            map.insert("language".to_string(), json!(v));
        }
        if let Some(v) = &seg.speaker {
            map.insert("speaker".to_string(), json!(v));
        }
        if let Some(v) = &seg.speaker_label {
            map.insert("speaker_label".to_string(), json!(v));
        }
    }
    obj
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SegmentsQuery {
    audio_id: Option<i64>,
    limit: Option<usize>,
    offset: Option<usize>,
    source: Option<String>,
}

fn feed_item_to_json(item: &FeedItem) -> Value {
    match item {
        FeedItem::Memory(m) => memory_to_json(m),
        FeedItem::Segment(s) => segment_to_memory_json(s),
    }
}

fn check_feed_category_access(policy: &ReadPolicy, kind_filter: Option<&str>) -> Result<(), Response> {
    if !policy.can_read_memories && !policy.can_read_transcripts {
        return Err(json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "令牌没有记忆或转写读取权限",
            None,
        ));
    }
    if let Some(k) = kind_filter {
        if matches!(k, "timeline" | "voice_timeline") {
            if !policy.can_read_activity && !policy.can_read_transcripts {
                return Err(json_error(
                    StatusCode::FORBIDDEN,
                    "permission_denied",
                    "需要 activity:read 或 transcript:read 权限",
                    None,
                ));
            }
            return Ok(());
        }
        if k == "segment" {
            if !policy.can_read_transcripts {
                return Err(json_error(
                    StatusCode::FORBIDDEN,
                    "permission_denied",
                    "令牌没有 transcript:read 权限",
                    None,
                ));
            }
        } else if k == "profile" {
            if !policy.can_read_profile {
                return Err(json_error(
                    StatusCode::FORBIDDEN,
                    "permission_denied",
                    "令牌没有 profile:read 权限",
                    None,
                ));
            }
        } else if !policy.can_read_activity {
            return Err(json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "令牌没有 activity:read 权限",
                None,
            ));
        }
    }
    Ok(())
}

pub(super) async fn get_segments(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<SegmentsQuery>,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    if !policy.can_read_transcripts {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "令牌没有 transcript:read 权限",
            None,
        );
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = query.offset.unwrap_or(0).min(100_000);
    match state
        .store
        .list_segments_for_policy(&policy, limit, offset, query.source.as_deref(), query.audio_id)
    {
        Ok((items, has_more, next_offset)) => {
            let recording = query.audio_id
                .filter(|_| !items.is_empty())
                .and_then(|id| state.store.get_recording(id).ok().flatten())
                .filter(|rec| policy.allows_source(&rec.source));
            let seg_ids: Vec<i64> = items.iter().map(|s| s.id).collect();
            let spans = state
                .store
                .spanned_audio_ids_for_segments(&seg_ids)
                .unwrap_or_default();
            let remote_holders =
                memobaton_core::center_sync::remote_media_holder_map(&state.store, &seg_ids)
                    .unwrap_or_default();
            // History is only attached to already-authorized recording detail rows.
            let items: Vec<_> = items.into_iter().map(|seg| {
                let mut item = json!(&seg);
                if let Some(holder) = remote_holders.get(&seg.id) {
                    item["remote_audio"] = json!(true);
                    item["audio_holder_member_id"] = json!(holder);
                }
                if let Some(ids) = spans.get(&seg.id) {
                    if ids.len() > 1 {
                        item["spanned_audio_ids"] = json!(ids);
                    }
                }
                if query.audio_id.is_some() && seg.text_corrected {
                    if let Ok(edits) = state.store.list_segment_edits(seg.id) {
                        if let Some(first) = edits.last() {
                            item["original_text"] = first["previous_text"].clone();
                        }
                    }
                }
                item
            }).collect();
            Json(json!({"items":items,"audio_started_at":recording.as_ref().map(|r| &r.started_at),
                "audio_duration_s":recording.as_ref().map(|r| r.duration_s),"has_more":has_more,"offset":offset,
                "next_offset":next_offset,"timezone":"UTC"})).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

// Attach multi-source participation metadata from `memory_sources` cleanly.
pub(crate) fn group_scene_hits(state: &AppState, policy: &ReadPolicy, items: &mut Vec<Value>) {
    let id = |v: &Value| v["id"].as_str()?.strip_prefix("m:")?.parse::<i64>().ok();
    let seg_id = |v: &Value| v["id"].as_str()?.strip_prefix("s:")?.parse::<i64>().ok();
    let ids = items.iter().filter_map(id).collect::<Vec<_>>();
    let seg_ids = items.iter().filter_map(seg_id).collect::<Vec<_>>();
    let sources_map = state.store.memory_sources(policy, &ids).unwrap_or_default();
    let spans_map = state
        .store
        .spanned_audio_ids_for_segments(&seg_ids)
        .unwrap_or_default();
    for item in items.iter_mut() {
        if let Some(mid) = id(item) {
            if let Some(list) = sources_map.get(&mid) {
                if !list.is_empty() {
                    item["sources"] = json!(
                        list.iter()
                            .map(|(name, kind)| json!({"name": name, "kind": kind}))
                            .collect::<Vec<_>>()
                    );
                }
            }
        }
        if let Some(sid) = seg_id(item) {
            if let Some(list) = spans_map.get(&sid) {
                if list.len() > 1 {
                    item["spanned_audio_ids"] = json!(list);
                }
            }
        }
    }
}

pub(super) async fn get_memories(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MemoriesQuery>,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    let kind_filter = query.kind.as_deref().map(str::trim).filter(|k| !k.is_empty());
    if let Err(resp) = check_feed_category_access(&policy, kind_filter) {
        return resp;
    }

    let offset = resolve_offset(query.offset, query.cursor.as_deref());
    let feed_query = FeedQuery {
        q: None,
        source: query.source,
        kind: kind_filter.map(ToString::to_string),
        since: query.since,
        until: query.until,
        date: query.date,
        limit: query.limit.unwrap_or(20).clamp(1, 100),
        offset,
    };
    match state.store.query_feed_for_device(&policy, &feed_query, query.audio_id, query.device.as_deref()) {
        Ok(page) => {
            let mut items: Vec<Value> = page.items.iter().map(feed_item_to_json).collect();
            if query.audio_id.is_none() && feed_query.source.is_none() {
                group_scene_hits(&state, &policy, &mut items);
            }
            let devices = if offset == 0 && query.audio_id.is_none() && feed_query.source.is_none()
                && matches!(kind_filter, Some("timeline" | "voice_timeline")) {
                match state.store.timeline_devices(&policy) {
                    Ok(names) => Some(names),
                    Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
                }
            } else { None };
            Json(json!({
                "items": items,
                "devices": devices,
                "has_more": page.has_more,
                "offset": page.offset,
                "next_offset": page.next_offset,
                "timezone": "UTC",
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn get_memories_search(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MemoriesQuery>,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    let kind_filter = query.kind.as_deref().map(str::trim).filter(|k| !k.is_empty());
    if let Err(resp) = check_feed_category_access(&policy, kind_filter) {
        return resp;
    }

    let q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let offset = resolve_offset(query.offset, query.cursor.as_deref());
    let want_hybrid = query.audio_id.is_none() && query.hybrid.unwrap_or(true)
        && q.is_some()
        && (policy.can_read_memories || policy.can_read_transcripts);

    let feed_query = FeedQuery {
        q: q.map(ToString::to_string),
        source: query.source.clone(),
        kind: kind_filter.map(ToString::to_string),
        since: query.since,
        until: query.until,
        date: query.date,
        limit,
        offset,
    };
    match state.store.query_feed_for_audio(&policy, &feed_query,query.audio_id) {
        Ok(page) => {
            if want_hybrid && state.plugins.is_enabled("semantic") && offset == 0 {
                let term = q.unwrap();
                let allowed_for_vec: Option<Vec<String>> = match query.source.as_deref().filter(|s| !s.is_empty()) {
                    Some(req_src) => {
                        if policy.allows_source(req_src) {
                            Some(vec![req_src.to_string()])
                        } else {
                            Some(Vec::new())
                        }
                    }
                    None => policy.allowed_sources.clone(),
                };
                // Project material vectors belong to turn search. Feed results never consume their slots.
                let vec_kind = match kind_filter {
                    Some("segment") => Some("segment"),
                    Some(_) => Some("memory"),
                    None => Some("feed"),
                };
                if let Ok(Some(vec_hits)) = state.semantic.search_vectors(
                    &state.store,
                    term,
                    None,
                    allowed_for_vec.as_deref(),
                    vec_kind,
                    limit * 2,
                ) {
                    let fts_ids: Vec<String> = page
                        .items
                        .iter()
                        .map(|it| match it {
                            FeedItem::Memory(m) => format!("memory:{}", m.id),
                            FeedItem::Segment(s) => format!("segment:{}", s.id),
                        })
                        .collect();
                    let vec_pairs: Vec<(String, f32)> = vec_hits
                        .into_iter()
                        .filter(|h| {
                            (h.kind != "segment" || policy.can_read_transcripts)
                                && (h.kind == "segment" || policy.can_read_memories)
                        })
                        .map(|h| (format!("{}:{}", h.kind, h.ref_id), h.score))
                        .collect();
                    let fused = semantic::hybrid_merge_rrf(&fts_ids, &vec_pairs, DEFAULT_RRF_K);
                    let mem_ids: Vec<i64> = fused
                        .iter()
                        .filter_map(|(k, _)| k.strip_prefix("memory:")?.parse::<i64>().ok())
                        .collect();
                    let mut by_key: HashMap<String, Value> = HashMap::new();
                    if !mem_ids.is_empty() && policy.can_read_memories {
                        if let Ok(mems) = state.store.get_memories_by_ids(&policy, &mem_ids, kind_filter) {
                            for m in mems {
                                by_key.insert(format!("memory:{}", m.id), memory_to_json(&m));
                            }
                        }
                    }
                    if policy.can_read_transcripts {
                        for it in &page.items {
                            if let FeedItem::Segment(s) = it {
                                by_key.insert(format!("segment:{}", s.id), segment_to_memory_json(s));
                            }
                        }
                        for (k, _) in &fused {
                            if let Some(sid) = k.strip_prefix("segment:").and_then(|s| s.parse::<i64>().ok()) {
                                if !by_key.contains_key(k) {
                                    if let Ok(Some(seg)) = state.store.get_segment_by_id(sid) {
                                        let in_since = feed_query
                                            .since
                                            .as_deref()
                                            .is_none_or(|s| seg.started_at.as_str() >= s);
                                        let in_until = feed_query
                                            .until
                                            .as_deref()
                                            .is_none_or(|u| seg.started_at.as_str() <= u);
                                        let in_date = feed_query
                                            .date
                                            .as_deref()
                                            .is_none_or(|d| seg.started_at.starts_with(d));
                                        if policy.allows_source(&seg.source)
                                            && !seg.skipped
                                            && in_since
                                            && in_until
                                            && in_date
                                        {
                                            by_key.insert(k.clone(), segment_to_memory_json(&seg));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let mut merged_items: Vec<Value> = fused
                        .iter()
                        .filter_map(|(k, _)| by_key.remove(k))
                        .collect();
                    if feed_query.source.is_none() {
                        group_scene_hits(&state, &policy, &mut merged_items);
                    }
                    merged_items.truncate(limit);
                    if !vec_pairs.is_empty() && !merged_items.is_empty() {
                        return Json(json!({
                            "items": merged_items,
                            "has_more": page.has_more,
                            "offset": page.offset,
                            "next_offset": page.next_offset,
                            "available_dimensions": json!({}),
                            "search_mode": "hybrid",
                            "timezone": "UTC",
                        }))
                        .into_response();
                    }
                }
            }
            let mut items: Vec<Value> = page.items.iter().map(feed_item_to_json).collect();
            if query.audio_id.is_none() && feed_query.source.is_none() {
                group_scene_hits(&state, &policy, &mut items);
            }
            Json(json!({
                "items": items,
                "has_more": page.has_more,
                "offset": page.offset,
                "next_offset": page.next_offset,
                "available_dimensions": json!({}),
                "search_mode": page.search_mode,
                "timezone": "UTC",
            }))
            .into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

// ---------------------------------------------------------------------------
// Memories CRUD, Soft Delete, Restore, History & Revert
// ---------------------------------------------------------------------------

fn normalize_memory_id(raw: &str) -> Result<(String, i64), Response> {
    let trimmed = raw.trim();
    let num_str = trimmed.strip_prefix("m:").unwrap_or(trimmed);
    let num = num_str.parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(|| {
        json_error(StatusCode::BAD_REQUEST, "invalid_input", "无效的记忆 ID", None)
    })?;
    Ok((format!("m:{num}"), num))
}

pub(super) async fn get_memory_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());
    if !policy.can_read_memories {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "令牌没有 memory:read 权限",
            None,
        );
    }
    let (_, num) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state.store.get_conversation_context(num) {
        Ok(Some((mut mem, segs))) if policy.allows_kind(&mem.kind) && policy.allows_source(&mem.source) => {
            mem.apply_transcript_policy(&policy);
            let visible_segs: Vec<SegmentItem> = if policy.can_read_transcripts {
                segs
            } else {
                Vec::new()
            };
            let mut mem_json = memory_to_json(&mem);
            if let Ok(sources_map) = state.store.memory_sources(&policy, &[num]) {
                if let Some(list) = sources_map.get(&num) {
                    if !list.is_empty() {
                        mem_json["sources"] = json!(
                            list.iter()
                                .map(|(name, kind)| json!({"name": name, "kind": kind}))
                                .collect::<Vec<_>>()
                        );
                    }
                }
            }
            Json(json!({
                "memory": mem_json,
                "segments": visible_segs,
            }))
            .into_response()
        }
        Ok(_) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到记忆", None),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn share_scene(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<memobaton_core::handoff::SceneShare>,
) -> Response {
    let principal = match super::resolve_owner_auth(&state, &headers, true) {
        Ok(Some(p)) => p,
        Ok(None) => return json_error(StatusCode::UNAUTHORIZED, "token_required", "请使用所有者令牌", None),
        Err(resp) => return resp,
    };
    if !headers.contains_key(super::INSTANCE_HEADER) {
        return json_error(StatusCode::CONFLICT, "instance_mismatch", "请重新连接中心", None);
    }
    let (_, id) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state.store.share_scene(&principal, id, body) {
        Ok(receipt) => {
            if receipt["duplicate"] == false && state.plugins.is_enabled("semantic") {
                state.semantic.spawn_background_index(Arc::clone(&state.store), 16);
            }
            Json(receipt).into_response()
        }
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn voice_review_state(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    voice_review_request(&state, &headers, &id, None)
}

pub(super) async fn review_voice_summary(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    voice_review_request(&state, &headers, &id, Some(body))
}

fn voice_review_request(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    body: Option<Value>,
) -> Response {
    let principal = match resolve_read_auth(state, headers, false) {
        Ok(Some(p)) => p,
        Ok(None) => {
            return json_error(StatusCode::UNAUTHORIZED, "token_required", "请先登录", None)
        }
        Err(resp) => return resp,
    };
    let (norm, _) = match normalize_memory_id(id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let tool = if body.is_some() {
        if let Err(resp) = require_admin_header_only(headers) {
            return resp;
        }
        "review_voice_summary"
    } else {
        "voice_review_state"
    };
    let mut args = body.unwrap_or_else(|| json!({}));
    if !args.as_object().is_some_and(|obj| {
        obj.keys()
            .all(|key| matches!(key.as_str(), "version" | "text" | "reviewed_transcript"))
    }) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "仅允许核对正文与版本",
            None,
        );
    }
    args["memory_id"] = json!(norm);
    match state.store.handoff(&principal, tool, &args) {
        Ok(val) => ([("cache-control", "private, no-store")], Json(val)).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn patch_memory(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (norm, _) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("memory_id".to_string(), json!(norm));
    } else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请求体必须是 JSON 对象", None);
    }
    match state.store.handoff(&principal, "update_memory", &body) {
        Ok(val) => {
            state.center_wake.notify_one();
            Json(val).into_response()
        }
        Err(err) => map_handoff_error(err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct DeleteReasonBody {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    permanent: bool,
}

pub(super) async fn delete_memory(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<DeleteReasonBody>,
    body: Bytes,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (norm, num_id) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let parsed_body: Option<DeleteReasonBody> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        match serde_json::from_slice::<DeleteReasonBody>(&body) {
            Ok(b) => Some(b),
            Err(e) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    &format!("invalid JSON body: {e}"),
                    None,
                );
            }
        }
    };
    let permanent = parsed_body.as_ref().is_some_and(|b| b.permanent) || query.permanent;
    if permanent {
        return match state.store.purge_memory_permanently(num_id) {
            Ok(Some(outcome)) => {
                state.center_wake.notify_one();
                audit_best_effort(&state, &principal.name, "memory.purge", &norm, "");
                Json(outcome).into_response()
            }
            Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "memory not found", None),
            Err(StoreError::ReadOnly) => {
                json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
            }
            Err(e) => {
                json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None)
            }
        };
    }
    let body_reason = parsed_body.and_then(|b| b.reason);
    let mut args = json!({ "memory_id": norm });
    if let Some(reason) = body_reason.or(query.reason).filter(|s| !s.trim().is_empty()) {
        args["reason"] = json!(reason);
    }
    match state.store.handoff(&principal, "delete_memory", &args) {
        Ok(_) => {
            audit_best_effort(&state, &principal.name, "memory.delete", &norm, "");
            Json(json!({ "ok": true, "deleted": true, "id": norm })).into_response()
        }
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn post_memory_restore(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (norm, _) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match state
        .store
        .handoff(&principal, "restore_memory", &json!({ "memory_id": norm }))
    {
        Ok(_) => {
            audit_best_effort(&state, &principal.name, "memory.restore", &norm, "");
            Json(json!({ "ok": true, "restored": true, "id": norm })).into_response()
        }
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn get_memory_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (norm, _) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let mut args = json!({ "memory_id": norm });
    if let Some(limit) = query.get("limit").and_then(|s| s.parse::<i64>().ok()) {
        args["limit"] = json!(limit);
    }
    if let Some(before) = query.get("before_edit_id").and_then(|s| s.parse::<i64>().ok()) {
        args["before_edit_id"] = json!(before);
    }
    match state.store.handoff(&principal, "memory_history", &args) {
        Ok(val) => Json(val).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

pub(super) async fn post_memory_revert(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut body): Json<Value>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (norm, _) = match normalize_memory_id(&id) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("memory_id".to_string(), json!(norm));
    } else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请求体必须是 JSON 对象", None);
    }
    match state.store.handoff(&principal, "revert_memory", &body) {
        Ok(val) => Json(val).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct PatchSegmentBody {
    speaker_label: Option<String>,
    expected: Option<SegmentSnapshot>,
    text: String,
    #[serde(default)]
    reason: String,
}

#[derive(Debug,Deserialize)]
struct SegmentSnapshot {
    text:String,
    speaker_label:Option<String>,
    speaker_confirmed:bool,
}

pub(super) async fn patch_segment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Json(body): Json<PatchSegmentBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = require_admin_header_only(&headers) { return resp; }
    if !principal.all_projects() || !principal.has_scope("transcript:write") {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "需要本人管理权限", None);
    }
    if !principal.is_owner() && body.expected.is_none() {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请提供校对前的转写和说话人", None);
    }
    let Some(existing) = state.store.get_segment_by_id(id).ok().flatten() else {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到转写片段", None);
    };
    let policy = ReadPolicy::from_principal(&principal);
    if !principal.is_owner() && !policy.allows_source(&existing.source) {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到转写片段", None);
    }
    match state
        .store
        .correct_segment_as(id, &body.text, &principal, &body.reason,body.speaker_label.as_deref(),
            body.expected.as_ref().map(|e|(e.text.as_str(),e.speaker_label.as_deref().unwrap_or_default(),e.speaker_confirmed)))
    {
        Ok(Some((segment, edit_id))) => {
            state.center_wake.notify_one();
            state.organizer.notify_new_segments();
            state.semantic.spawn_background_index(Arc::clone(&state.store), 8);
            audit_best_effort(
                &state,
                &principal.name,
                "segment.edit",
                &format!("s:{id}"),
                &format!("edit_id={edit_id}"),
            );
            Json(json!({
                "ok": true,
                "edit_id": edit_id,
                "segment": segment,
            }))
            .into_response()
        }
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not_found", "未找到转写片段", None),
        Err(StoreError::InvalidGrant) => json_error(StatusCode::FORBIDDEN, "permission_denied", "校对权限已变更", None),
        Err(StoreError::Sqlite(msg)) if msg.starts_with("conflict:") =>
            json_error(StatusCode::CONFLICT,"segment_changed",&msg,None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct DeleteConversationBody {
    #[serde(default)]
    project_id: Option<String>,
    agent: String,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    material_id: Option<String>,
}

pub(super) async fn post_admin_conversations_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<DeleteConversationBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let target = format!(
        "{}:{}:{}",
        body.project_id.as_deref().unwrap_or(""),
        body.agent.trim(),
        body.session_id
            .as_deref()
            .or(body.material_id.as_deref())
            .unwrap_or("")
    );
    match state.store.delete_agent_session(
        &principal,
        body.project_id.as_deref(),
        &body.agent,
        body.session_id.as_deref(),
        body.material_id.as_deref(),
    ) {
        Ok(deleted) => {
            audit_best_effort(&state, &principal.name, "conversation.delete", &target, "");
            Json(json!({ "ok": true, "deleted": deleted })).into_response()
        }
        Err(err) => map_handoff_error(err),
    }
}
