//! REST endpoints for people notes, glossary terms, commitment reviews, and recent focus.

use super::{
    audit_best_effort, json_error, resolve_owner_auth, resolve_owner_principal, resolve_read_auth,
};
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::store::StoreError;
use memobaton_core::voice_context::{
    self, UpsertGlossaryInput, UpsertPersonInput, VoiceContextError,
};
use memobaton_core::voice_review;
use serde_json::json;
use std::sync::Arc;

fn map_context_error(err: VoiceContextError) -> Response {
    match err {
        VoiceContextError::Invalid(msg) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None)
        }
        VoiceContextError::Conflict(msg) => {
            json_error(StatusCode::CONFLICT, "conflict", &msg, None)
        }
        VoiceContextError::NotFound => {
            json_error(StatusCode::NOT_FOUND, "not_found", "记录不存在", None)
        }
        VoiceContextError::Store(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        VoiceContextError::Store(e) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None)
        }
    }
}

pub(super) async fn get_admin_people(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    match voice_context::list_people(&state.store) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn put_admin_people(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpsertPersonInput>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match voice_context::upsert_person(&state.store, body) {
        Ok(person) => {
            audit_best_effort(
                &state,
                &principal.name,
                "people_notes.upsert",
                &person.id.to_string(),
                &person.name,
            );
            Json(person).into_response()
        }
        Err(err) => map_context_error(err),
    }
}

pub(super) async fn delete_admin_person(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match voice_context::delete_person(&state.store, id) {
        Ok(true) => {
            state.center_wake.notify_one();
            audit_best_effort(
                &state,
                &principal.name,
                "people_notes.delete",
                &id.to_string(),
                "",
            );
            Json(json!({ "ok": true, "id": id })).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "not_found", "人物备注不存在", None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn get_admin_glossary(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    match voice_context::list_glossary(&state.store) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn put_admin_glossary(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpsertGlossaryInput>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match voice_context::upsert_glossary(&state.store, body) {
        Ok(term) => {
            audit_best_effort(
                &state,
                &principal.name,
                "glossary_terms.upsert",
                &term.id.to_string(),
                &term.term,
            );
            Json(term).into_response()
        }
        Err(err) => map_context_error(err),
    }
}

pub(super) async fn delete_admin_glossary(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match voice_context::delete_glossary(&state.store, id) {
        Ok(true) => {
            state.center_wake.notify_one();
            audit_best_effort(
                &state,
                &principal.name,
                "glossary_terms.delete",
                &id.to_string(),
                "",
            );
            Json(json!({ "ok": true, "id": id })).into_response()
        }
        Ok(false) => json_error(StatusCode::NOT_FOUND, "not_found", "专名词条不存在", None),
        Err(StoreError::ReadOnly) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn get_recent_focus(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Some(p) = principal.as_ref() {
        if !p.can_read_activity() {
            return json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "需要 activity:read 或 owner 权限",
                None,
            );
        }
    }
    match voice_review::get_recent_focus(&state.store) {
        Ok(focus) => Json(focus).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn get_commitment_reviews(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_read_auth(&state, &headers, false) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Some(p) = principal.as_ref() {
        if !p.can_read_commitments() {
            return json_error(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "需要 commitments:read 或 owner 权限",
                None,
            );
        }
    }
    match voice_review::list_commitment_reviews(&state.store) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

pub(super) async fn post_admin_organize_review(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if state.store.read_only {
        return json_error(
            StatusCode::CONFLICT,
            "read_only_db",
            "database is read-only",
            None,
        );
    }
    let provider = match state.organizer.resolve_provider() {
        Ok(p) => p,
        Err(msg) => return json_error(StatusCode::BAD_REQUEST, "llm_not_configured", &msg, None),
    };
    match voice_review::run_reviews(&state.store, provider.as_ref()).await {
        Ok(summary) => {
            audit_best_effort(
                &state,
                &principal.name,
                "organize.review",
                "voice_review",
                &format!(
                    "commitments={} focus={}",
                    summary.commitments_updated, summary.recent_focus_count
                ),
            );
            Json(summary).into_response()
        }
        Err(msg) => json_error(StatusCode::BAD_GATEWAY, "review_failed", &msg, None),
    }
}

#[cfg(test)]
mod tests {
    use crate::api::build_router;
    use crate::{AppState, ServerConfig};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use chrono::{Duration, Utc};
    use http_body_util::BodyExt;
    use memobaton_core::llm::MockLlmProvider;
    use memobaton_core::store::to_iso;
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn send_json(router: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        (status, val)
    }

    #[tokio::test]
    async fn people_glossary_and_review_api_routes() {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-vc-api-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = ServerConfig {
            data_dir: dir.clone(),
            require_token: true,
            ..Default::default()
        };
        let state = AppState::new(&cfg).unwrap();
        state
            .store
            .insert_token("owner", "owner-tok", &["owner"], "console")
            .unwrap();
        state
            .store
            .insert_token("reader", "mem-tok", &["memory:read"], "agent")
            .unwrap();
        state
            .store
            .insert_token("todo-reader", "todo-tok", &["commitments:read"], "agent")
            .unwrap();

        let router = build_router(state.clone());

        // Missing admin header on PUT must return 403
        let req = Request::put("/api/admin/people")
            .header("authorization", "Bearer owner-tok")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"name": "张三", "aliases": ["老张"], "note": "研发"}).to_string(),
            ))
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::FORBIDDEN);

        // Non-owner cannot access admin people
        let req = Request::get("/api/admin/people")
            .header("authorization", "Bearer mem-tok")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::FORBIDDEN);

        // Valid PUT & GET & DELETE for people
        let req = Request::put("/api/admin/people")
            .header("authorization", "Bearer owner-tok")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"name": "张三", "aliases": ["老张"], "note": "研发"}).to_string(),
            ))
            .unwrap();
        let (status, person) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        let person_id = person["id"].as_i64().unwrap();
        assert_eq!(person["name"], "张三");

        let req = Request::get("/api/admin/people")
            .header("authorization", "Bearer owner-tok")
            .body(Body::empty())
            .unwrap();
        let (status, list) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["items"].as_array().unwrap().len(), 1);

        let req = Request::delete(format!("/api/admin/people/{person_id}"))
            .header("authorization", "Bearer owner-tok")
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::OK);

        // Valid PUT & GET & DELETE for glossary
        let req = Request::put("/api/admin/glossary")
            .header("authorization", "Bearer owner-tok")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"term": "MemoBaton", "aliases": ["记忆棒"], "note": "核心"}).to_string(),
            ))
            .unwrap();
        let (status, term) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        let term_id = term["id"].as_i64().unwrap();

        let req = Request::get("/api/admin/glossary")
            .header("authorization", "Bearer owner-tok")
            .body(Body::empty())
            .unwrap();
        let (status, list) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["items"].as_array().unwrap().len(), 1);

        let req = Request::delete(format!("/api/admin/glossary/{term_id}"))
            .header("authorization", "Bearer owner-tok")
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::OK);

        // Without LLM configured, POST /api/admin/organize/review returns 400
        let req = Request::post("/api/admin/organize/review")
            .header("authorization", "Bearer owner-tok")
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::BAD_REQUEST);

        // Seed two voice memories so review has a commitment + newer evidence
        let now = Utc::now();
        let (m1, m2) = state
            .store
            .with_conn_mut(|conn| {
                conn.execute("INSERT INTO sources(name, kind) VALUES ('iphone', 'device')", [])?;
                let sid = conn.last_insert_rowid().to_string();
                let t1 = to_iso(now - Duration::days(2));
                let t2 = to_iso(now - Duration::hours(6));
                let details1 = json!({"my_todos": ["给小李发合同"]}).to_string();
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, covers_from, covers_to, title, details)
                     VALUES (CAST(?1 AS INTEGER), ?2, 'activity', '需要给小李发合同', ?2, ?2, '周会', ?3)",
                    [sid.as_str(), t1.as_str(), details1.as_str()],
                )?;
                let id1 = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, covers_from, covers_to, title, details)
                     VALUES (CAST(?1 AS INTEGER), ?2, 'activity', '合同已经发给小李了', ?2, ?2, '跟进', '{}')",
                    [sid.as_str(), t2.as_str()],
                )?;
                let id2 = conn.last_insert_rowid();
                Ok((id1, id2))
            })
            .unwrap();

        let provider = MockLlmProvider::with_fn("mock", move |msgs| {
            let sys = &msgs[0].content;
            if sys.contains("证据材料") {
                Ok(json!({
                    "reviews": [{
                        "item": 1,
                        "status": "completed",
                        "evidence_id": format!("m:{m2}"),
                        "reason": "已发送合同"
                    }]
                })
                .to_string())
            } else {
                Ok(json!({
                    "items": [{
                        "title": "合同推进",
                        "summary": "跟进小李签字进度",
                        "blockers": [],
                        "next_steps": ["确认回签"],
                        "evidence_ids": [format!("m:{m1}"), format!("m:{m2}")]
                    }]
                })
                .to_string())
            }
        });
        state.organizer.set_provider_override(Some(Arc::new(provider)));

        let req = Request::post("/api/admin/organize/review")
            .header("authorization", "Bearer owner-tok")
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap();
        let (status, summary) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(summary["commitments_updated"], 1);
        assert_eq!(summary["recent_focus_count"], 1);

        // Single-purpose / non-authorized tokens cannot read personal recent-focus or commitment reviews.
        let req = Request::get("/api/memories/recent-focus")
            .header("authorization", "Bearer mem-tok")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::FORBIDDEN);

        let req = Request::get("/api/commitments/reviews")
            .header("authorization", "Bearer mem-tok")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::FORBIDDEN);

        // Commitments-read token CAN read commitment reviews under the 4-category model.
        let req = Request::get("/api/commitments/reviews")
            .header("authorization", "Bearer todo-tok")
            .body(Body::empty())
            .unwrap();
        assert_eq!(send_json(&router, req).await.0, StatusCode::OK);

        // Owner can read both recent-focus and commitment reviews.
        let req = Request::get("/api/memories/recent-focus")
            .header("authorization", "Bearer owner-tok")
            .body(Body::empty())
            .unwrap();
        let (status, focus) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(focus["items"][0]["title"], "合同推进");

        let req = Request::get("/api/commitments/reviews")
            .header("authorization", "Bearer owner-tok")
            .body(Body::empty())
            .unwrap();
        let (status, reviews) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reviews["items"][0]["status"], "completed");
        assert_eq!(reviews["items"][0]["evidence_memory_id"], format!("m:{m2}"));

        // Permanently deleting m2 prunes its review and removes it from recent-focus.
        state.store.purge_memory_permanently(m2).unwrap();
        let req = Request::get("/api/commitments/reviews")
            .header("authorization", "Bearer owner-tok")
            .body(Body::empty())
            .unwrap();
        let (status, reviews_after) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(reviews_after["items"].as_array().unwrap().is_empty());

        let req = Request::get("/api/memories/recent-focus")
            .header("authorization", "Bearer owner-tok")
            .body(Body::empty())
            .unwrap();
        let (status, focus_after) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!focus_after["items"][0]["evidence_ids"].as_array().unwrap().iter().any(|v| v == &format!("m:{m2}")));

        state.plugins.stop_all_workers();
        let _ = std::fs::remove_dir_all(dir);
    }
}
