use super::{
    audit_best_effort, json_error, resolve_owner_auth,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::access::ReadPolicy;
use memobaton_core::llm::{
    can_reuse_api_key, save_backup_llm_config, save_llm_config, ChatMessage, LlmConfig,
    LlmProvider, OpenAiCompatLlmProvider,
};
use memobaton_core::rules;
use memobaton_core::store::{FeedItem, FeedQuery, StoreError};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Remote LLM & Organization & Ask routes
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub(super) struct AdminLlmBody {
    #[serde(default)]
    slot: Option<String>,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    consent: Option<bool>,
}

fn is_backup_slot(slot: Option<&str>) -> bool {
    slot.is_some_and(|s| s.trim().eq_ignore_ascii_case("backup"))
}

impl AdminLlmBody {
    /// Saving and probing must use identical target, consent and key-reuse rules.
    fn resolve_with_fallback(
        self,
        primary_existing: Option<&LlmConfig>,
        secondary_existing: Option<&LlmConfig>,
    ) -> LlmConfig {
        let mut cfg = LlmConfig {
            provider: self.provider.trim().to_string(),
            model: self.model.unwrap_or_default().trim().to_string(),
            base_url: self.base_url.unwrap_or_default().trim().to_string(),
            api_key: self.api_key.unwrap_or_default().trim().to_string(),
            consent: self.consent.unwrap_or(false),
        };
        if let Some(previous) = primary_existing {
            if cfg.provider.is_empty() {
                cfg.provider = previous.provider.clone();
            }
            let target = cfg.effective_base_url();
            if cfg.api_key.is_empty() && can_reuse_api_key(previous, &cfg.provider, &target) {
                cfg.api_key = previous.api_key.clone();
            }
            if cfg.model.is_empty()
                && previous.provider.trim().eq_ignore_ascii_case(&cfg.provider)
                && memobaton_core::llm::canonical_llm_endpoint_key(&previous.effective_base_url())
                    == memobaton_core::llm::canonical_llm_endpoint_key(&target)
            {
                cfg.model = previous.model.clone();
            }
        }
        if cfg.api_key.is_empty() {
            if let Some(other) = secondary_existing {
                let target = cfg.effective_base_url();
                if can_reuse_api_key(other, &cfg.provider, &target) {
                    cfg.api_key = other.api_key.clone();
                }
            }
        }
        cfg
    }
}

pub(super) async fn get_admin_llm(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(state.organizer.llm_status_snapshot()).into_response()
}

pub(super) async fn post_admin_llm(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<AdminLlmBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let backup = is_backup_slot(body.slot.as_deref());
    if body.provider.trim().is_empty() {
        let slot_body = if backup {
            Bytes::from_static(br#"{"slot":"backup"}"#)
        } else {
            Bytes::new()
        };
        return post_admin_llm_disable(State(state), headers, slot_body).await;
    }

    let (primary_baseline, secondary_baseline) = if backup {
        (
            state.organizer.effective_backup_llm_config(),
            state.effective_llm_config(),
        )
    } else {
        (
            state.effective_llm_config(),
            state.organizer.effective_backup_llm_config(),
        )
    };
    let cfg = body.resolve_with_fallback(primary_baseline.as_ref(), secondary_baseline.as_ref());
    let effective_url = cfg.effective_base_url();
    if let Err(e) = cfg.validate() {
        return json_error(StatusCode::BAD_REQUEST, e.code, &e.message, None);
    }

    let result = if backup {
        save_backup_llm_config(&state.store, Some(&cfg))
    } else {
        save_llm_config(&state.store, Some(&cfg))
    };
    if backup {
        state.organizer.reset_backup_health();
    } else {
        state.organizer.reset_primary_health();
    }
    state.organizer.refresh_worker();
    match result {
        Ok(()) => {
            let mut payload = json!({
                "ok": true,
                "configured": cfg.is_configured(),
                "provider": cfg.provider,
                "model": cfg.model,
                "base_url": effective_url,
                "has_api_key": !cfg.api_key.trim().is_empty(),
            });
            if backup {
                payload["slot"] = json!("backup");
            }
            Json(payload).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn post_admin_llm_disable(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let slot_req: Option<AdminLlmBody> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        serde_json::from_slice(&body).ok()
    };
    let backup = is_backup_slot(slot_req.as_ref().and_then(|s| s.slot.as_deref()));
    let result = if backup {
        save_backup_llm_config(&state.store, None)
    } else {
        save_llm_config(&state.store, None)
    };
    if backup {
        state.organizer.reset_backup_health();
    } else {
        state.organizer.reset_primary_health();
    }
    state.organizer.refresh_worker();
    match result {
        Ok(()) => {
            let mut payload = json!({
                "ok": true,
                "configured": false,
                "provider": "",
                "model": "",
                "base_url": "",
                "has_api_key": false,
            });
            if backup {
                payload["slot"] = json!("backup");
            }
            Json(payload).into_response()
        }
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn post_admin_llm_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<AdminLlmBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    if !state.organizer.permits_test() {
        return json_error(StatusCode::BAD_REQUEST, "llm_not_configured", "模型已停用或配置损坏", None);
    }
    let backup = is_backup_slot(input.slot.as_deref());
    let primary_baseline = state.effective_llm_config();
    let backup_baseline = state.organizer.effective_backup_llm_config();
    let cfg = if backup {
        input.resolve_with_fallback(backup_baseline.as_ref(), primary_baseline.as_ref())
    } else {
        input.resolve_with_fallback(primary_baseline.as_ref(), backup_baseline.as_ref())
    };
    match OpenAiCompatLlmProvider::list_models(&cfg, || {
        state.organizer.permits_test()
            && if backup {
                state.organizer.effective_backup_llm_config() == backup_baseline
            } else {
                state.effective_llm_config() == primary_baseline
            }
    })
    .await
    {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        Err(e) => {
            let status = match e.code {
                "invalid_input" | "consent_required" => StatusCode::BAD_REQUEST,
                "authorization_changed" => StatusCode::CONFLICT,
                _ => StatusCode::BAD_GATEWAY,
            };
            json_error(status, e.code, &e.message, None)
        }
    }
}

pub(super) async fn post_admin_llm_test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    if !state.organizer.permits_test() {
        return json_error(StatusCode::BAD_REQUEST, "llm_not_configured", "模型已停用或配置损坏，请先保存配置", None);
    }
    let primary_baseline = state.effective_llm_config();
    let backup_baseline = state.organizer.effective_backup_llm_config();
    let supplied: Option<AdminLlmBody> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => Some(b),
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
    let backup = is_backup_slot(supplied.as_ref().and_then(|s| s.slot.as_deref()));

    let cfg = if let Some(input) = supplied.filter(|s| {
        !s.provider.trim().is_empty()
            || s.base_url.as_deref().is_some_and(|v| !v.trim().is_empty())
            || s.model.as_deref().is_some_and(|v| !v.trim().is_empty())
            || s.api_key.as_deref().is_some_and(|v| !v.trim().is_empty())
            || s.consent.is_some()
    }) {
        if backup {
            input.resolve_with_fallback(backup_baseline.as_ref(), primary_baseline.as_ref())
        } else {
            input.resolve_with_fallback(primary_baseline.as_ref(), backup_baseline.as_ref())
        }
    } else if backup {
        match backup_baseline.clone() {
            Some(c) if c.is_configured() => c,
            _ => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "llm_not_configured",
                    "未配置备用语言模型",
                    None,
                )
            }
        }
    } else {
        match primary_baseline.clone() {
            Some(c) if c.is_configured() => c,
            _ => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    "llm_not_configured",
                    "未配置语言模型",
                    None,
                )
            }
        }
    };

    let provider = match OpenAiCompatLlmProvider::from_config(&cfg) {
        Ok(p) => p,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, e.code, &e.message, None),
    };
    let provider = provider.with_authorization(move || {
        state.organizer.permits_test()
            && if backup {
                state.organizer.effective_backup_llm_config() == backup_baseline
            } else {
                state.effective_llm_config() == primary_baseline
            }
    });
    let messages = vec![
        ChatMessage::system("Reply briefly with OK."),
        ChatMessage::user("ping"),
    ];
    match provider.chat(&messages, Some(32), Some(0.0)).await {
        Ok(reply) => Json(json!({
            "ok": true,
            "reply": reply.text,
            "model": reply.model,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, "upstream_error", &e.message, None),
    }
}

pub(super) async fn get_admin_organize(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    if let Err(e) = state.organizer.load_watermarks() {
        return json_error(StatusCode::CONFLICT, "organizer_checkpoint_unavailable", &e.to_string(), None);
    }
    Json(state.organizer.status()).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct OrganizeBody {
    #[serde(default)]
    rebuild_voice: bool,
    memory_id: Option<i64>,
    #[serde(default, rename = "async")]
    is_async: bool,
}

pub(super) async fn post_admin_organize(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let parsed: OrganizeBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        OrganizeBody::default()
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

    if let Err(e) = state.organizer.load_watermarks() {
        return json_error(
            StatusCode::CONFLICT,
            "organizer_checkpoint_unavailable",
            &e.to_string(),
            None,
        );
    }
    let trigger = if parsed.rebuild_voice {
        "rebuild_voice"
    } else {
        "manual"
    };
    if parsed.rebuild_voice {
        if parsed.memory_id.is_some()
            || state.plugins.is_low_power()
            || state.organizer.is_paused()
            || !state.organizer.has_llm()
        {
            return json_error(
                StatusCode::CONFLICT,
                "organizer_unavailable",
                "请检查整理授权、低功耗及请求范围",
                None,
            );
        }
        if let Err(e) = state.store.request_voice_rebuild() {
            return json_error(
                StatusCode::CONFLICT,
                "rebuild_unavailable",
                &e.to_string(),
                None,
            );
        }
    }
    if let Some(id) = parsed.memory_id {
        if id <= 0 || parsed.is_async {
            return json_error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "重新整理需要有效记忆编号及同步执行",
                None,
            );
        }
        if state.plugins.is_low_power() || state.organizer.is_paused() {
            return json_error(StatusCode::CONFLICT, "paused", "整理已暂停", None);
        }
        let result = state.organizer.reorganize_scene(id).await;
        if result.ok {
            audit_best_effort(&state, "owner", "voice.reorganize", &format!("m:{id}"), "");
            return Json(result).into_response();
        }
        return json_error(
            StatusCode::CONFLICT,
            "reorganize_failed",
            result.error.as_deref().unwrap_or("未完成整理"),
            None,
        );
    }
    if parsed.is_async {
        let org = Arc::clone(&state.organizer);
        tokio::spawn(async move {
            let _ = org.polish_and_organize(trigger, "").await;
        });
        return (
            StatusCode::ACCEPTED,
            Json(json!({
                "ok": true,
                "created_memories": 0,
                "pending": state.organizer.pending_count(),
                "status": state.organizer.status(),
            })),
        )
            .into_response();
    }

    let result = state.organizer.polish_and_organize(trigger, "").await;
    if result.ok {
        Json(result).into_response()
    } else if result.error.as_deref() == Some("未配置语言模型") {
        json_error(
            StatusCode::BAD_REQUEST,
            "llm_not_configured",
            "未配置语言模型",
            None,
        )
    } else {
        Json(result).into_response()
    }
}

#[derive(Debug, Deserialize)]
struct AskHistoryItem {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct AskBody {
    question: String,
    #[serde(default)]
    history: Vec<AskHistoryItem>,
}

pub(super) async fn post_admin_ask(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<AskBody>,
) -> Response {
    let principal = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let policy = ReadPolicy::from_optional_principal(principal.as_ref());

    let question = body.question.trim();
    if question.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "问题不能为空", None);
    }
    if body.history.iter().any(|h| h.content.chars().count() > 8_000) {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "单条对话历史过长", None);
    }

    let provider = match state.organizer.resolve_provider() {
        Ok(p) => p,
        Err(_) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "llm_not_configured",
                "未配置语言模型",
                None,
            )
        }
    };

    let mut sources = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for term in extract_ask_queries(question) {
        if sources.len() >= 12 {
            break;
        }
        let feed_query = FeedQuery {
            q: Some(term.clone()),
            source: None,
            kind: None,
            since: None,
            until: None,
            date: None,
            limit: 12,
            offset: 0,
        };
        if let Ok(page) = state.store.query_feed(&policy, &feed_query) {
            for item in page.items {
                if sources.len() >= 12 {
                    break;
                }
                match item {
                    FeedItem::Memory(m) => {
                        let id = format!("m:{}", m.id);
                        if seen_ids.insert(id.clone()) {
                            sources.push(json!({
                                "id": id,
                                "kind": m.kind,
                                "title": m.title,
                                "text": m.text,
                                "source": m.source,
                                "time": m.covers_from.as_deref().unwrap_or(&m.created_at),
                            }));
                        }
                    }
                    FeedItem::Segment(s) => {
                        let id = format!("s:{}", s.id);
                        if seen_ids.insert(id.clone()) {
                            sources.push(json!({
                                "id": id,
                                "kind": "segment",
                                "title": Value::Null,
                                "text": s.text,
                                "source": s.source,
                                "time": s.started_at,
                            }));
                        }
                    }
                }
            }
        }
        if !sources.is_empty() && term == question {
            break;
        }
    }

    let context_lines: Vec<String> = sources
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "[{}] ({}, {}) {}",
                i + 1,
                s["source"].as_str().unwrap_or(""),
                s["time"].as_str().unwrap_or(""),
                s["text"].as_str().unwrap_or("")
            )
        })
        .collect();

    let mut messages = vec![ChatMessage::system(
        rules::guidance(&state.store, "agent.ask.zh").as_deref().unwrap_or(
            "你是 MemoBaton 个人记忆助手。请严格依据提供的记忆与转写片段用中文简洁回答用户问题；如果上下文中没有足够信息，请明确说明。",
        ),
    )];
    for h in body.history.iter().take(10) {
        let role = h.role.trim();
        if matches!(role, "user" | "assistant") {
            messages.push(ChatMessage {
                role: role.to_string(),
                content: h.content.clone(),
            });
        }
    }
    let user_prompt = if context_lines.is_empty() {
        format!("未检索到相关记忆片段。\n问题：{question}")
    } else {
        format!("相关记忆片段：\n{}\n\n问题：{question}", context_lines.join("\n"))
    };
    messages.push(ChatMessage::user(user_prompt));

    match provider.chat(&messages, Some(1024), Some(0.2)).await {
        Ok(reply) => Json(json!({
            "answer": reply.text,
            "sources": sources,
            "model": reply.model,
            "used_llm": true,
        }))
        .into_response(),
        Err(e) => json_error(StatusCode::BAD_GATEWAY, "upstream_error", &e.message, None),
    }
}

fn extract_ask_queries(question: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push_term = |t: String| {
        let trimmed = t.trim();
        if trimmed.chars().count() >= 2 && seen.insert(trimmed.to_string()) {
            terms.push(trimmed.to_string());
        }
    };

    push_term(question.to_string());

    // Split on whitespace and punctuation.
    let mut buf = String::new();
    for ch in question.chars() {
        if ch.is_whitespace() || ch.is_ascii_punctuation() || "，。！？；：、（）【】「」『』“”‘’".contains(ch) {
            if !buf.is_empty() {
                push_term(std::mem::take(&mut buf));
            }
        } else {
            buf.push(ch);
        }
    }
    if !buf.is_empty() {
        push_term(buf);
    }

    // Extract alphanumeric tokens (e.g. identifiers/markers embedded in Chinese sentences).
    let mut ascii_buf = String::new();
    for ch in question.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            ascii_buf.push(ch);
        } else if !ascii_buf.is_empty() {
            if ascii_buf.len() >= 3 {
                push_term(std::mem::take(&mut ascii_buf));
            } else {
                ascii_buf.clear();
            }
        }
    }
    if ascii_buf.len() >= 3 {
        push_term(ascii_buf);
    }

    // Strip common Chinese question prefixes/particles and add CJK runs.
    let mut cjk_buf = String::new();
    let mut flush_cjk = |s: &mut String| {
        let raw = std::mem::take(s);
        let stripped = raw
            .trim_start_matches("请总结关于")
            .trim_start_matches("帮我总结")
            .trim_start_matches("请问")
            .trim_start_matches("关于")
            .trim_start_matches("总结")
            .trim_end_matches("吗")
            .trim_end_matches("呢")
            .trim_end_matches("什么")
            .trim_end_matches("的");
        if stripped.chars().count() >= 2 {
            push_term(stripped.to_string());
        }
    };
    for ch in question.chars() {
        if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            cjk_buf.push(ch);
        } else if !cjk_buf.is_empty() {
            flush_cjk(&mut cjk_buf);
        }
    }
    if !cjk_buf.is_empty() {
        flush_cjk(&mut cjk_buf);
    }

    terms.truncate(8);
    terms
}
