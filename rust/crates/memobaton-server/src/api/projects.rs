use super::{
    audit_best_effort, has_auth_header, json_error, map_handoff_error, require_admin_header_only,
    resolve_actor_principal,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::handoff::{projects, HandoffError, RecentTurnsQuery};
use memobaton_core::project_organizer;
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Projects & Progress & Raw Turns
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
pub(super) struct ProjectsQuery {
    include_merged: Option<bool>,
}

pub(super) async fn get_projects(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ProjectsQuery>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_read_projects() {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "令牌没有 memory:read 权限", None);
    }
    let include_merged = query.include_merged.unwrap_or(false);
    match state
        .store
        .with_conn(|conn| projects::list_projects(conn, &principal, include_merged).map_err(|e| match e {
            HandoffError::Storage(s) => s,
            HandoffError::Forbidden => StoreError::Sqlite("forbidden".into()),
            HandoffError::Invalid(m) => StoreError::Sqlite(m.into()),
            HandoffError::Conflict => StoreError::Sqlite("conflict".into()),
        }))
    {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => {
            if e.to_string() == "forbidden" {
                json_error(StatusCode::FORBIDDEN, "permission_denied", "无权访问项目列表", None)
            } else {
                json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None)
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CreateProjectBody {
    id: String,
    display_name: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    manual_notes: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
}

pub(super) async fn post_projects(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CreateProjectBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_write_projects() {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权创建或修改该项目", None);
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    if state.store.read_only {
        return json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None);
    }
    let res = state.store.with_conn(|conn| {
        let mut rec = projects::upsert_project(
            conn,
            &principal,
            body.id.trim(),
            body.display_name.trim(),
            body.status.as_deref(),
            body.manual_notes.as_deref(),
        )
        .map_err(handoff_err_to_store)?;
        if let Some(repo) = body.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let _ = projects::add_binding(
                conn,
                &principal,
                &rec.id,
                "repo",
                repo,
                body.device_id.as_deref().unwrap_or(""),
                true,
            )
            .map_err(handoff_err_to_store)?;
        }
        if let Some(ws) = body
            .workspace_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = projects::add_binding(
                conn,
                &principal,
                &rec.id,
                "workspace",
                ws,
                body.device_id.as_deref().unwrap_or(""),
                true,
            )
            .map_err(handoff_err_to_store)?;
        }
        if let Some(fresh) = projects::get_project(conn, &principal, &rec.id)
            .map_err(handoff_err_to_store)?
        {
            rec = fresh;
        }
        Ok(rec)
    });
    match res {
        Ok(rec) => {
            if let Some(notes) = body.manual_notes.as_deref() {
                let _ = project_organizer::update_manual_notes(&state.store, &rec.id, notes);
            }
            audit_best_effort(&state, &principal.name, "project.upsert", &rec.id, &rec.display_name);
            Json(rec).into_response()
        }
        Err(e) => store_handoff_err_response(e),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ProjectDetailQuery {
    recent_limit: Option<usize>,
    agent: Option<String>,
    session_id: Option<String>,
}

pub(super) async fn get_project_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ProjectDetailQuery>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.allows_project(&id) {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权访问该项目", None);
    }
    let mut args = json!({
        "project_id": id,
        "recent_limit": query.recent_limit.unwrap_or(20).clamp(1, 100),
    });
    if let Some(agent) = query.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["agent"] = json!(agent);
    }
    if let Some(sid) = query.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["session_id"] = json!(sid);
    }
    let handoff_val = match state.store.handoff(&principal, "get_handoff", &args) {
        Ok(v) => v,
        Err(err) => return map_handoff_error(err),
    };
    let project_rec = state
        .store
        .with_conn(|conn| projects::get_project(conn, &principal, &id).map_err(handoff_err_to_store))
        .ok()
        .flatten();
    let unorganized_turns = handoff_val
        .get("unorganized_turns")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Json(json!({
        "project": project_rec.map(|p| json!(p)).unwrap_or_else(|| handoff_val["project"].clone()),
        "scope_context": handoff_val["scope_context"],
        "sessions": handoff_val["sessions"],
        "session_context": handoff_val["session_context"],
        "project_shared": handoff_val["project_shared"],
        "progress": handoff_val["progress"],
        "recent_turns": handoff_val["recent_turns"],
        "has_more_turns": handoff_val["has_more_turns"],
        "turns_cursor": handoff_val["turns_cursor"],
        "total_turns": handoff_val["total_turns"],
        "older_user_inputs": handoff_val["older_user_inputs"],
        "history_sample": handoff_val["history_sample"],
        "organized_summary": handoff_val["organized_summary"],
        "summary_status": handoff_val["summary_status"],
        "unorganized_turns": unorganized_turns,
        "handoff_mode": handoff_val["handoff_mode"],
    }))
    .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ProjectSessionsQuery {
    agent: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

pub(super) async fn get_project_sessions_route(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(q): Query<ProjectSessionsQuery>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.allows_project(&id) {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权访问该项目", None);
    }
    let mut args = json!({
        "project_id": id,
        "limit": q.limit.unwrap_or(50).clamp(1, 200),
    });
    if let Some(v) = q.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["agent"] = json!(v);
    }
    if let Some(v) = q.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["session_id"] = json!(v);
    }
    if let Some(v) = q.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["since"] = json!(v);
    }
    if let Some(v) = q.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["query"] = json!(v);
    }
    if let Some(v) = q.cursor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        args["cursor"] = json!(v);
    }
    match state.store.handoff(&principal, "list_agent_conversations", &args) {
        Ok(v) => Json(v).into_response(),
        Err(err) => map_handoff_error(err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct UpdateProjectBody {
    display_name: Option<String>,
    status: Option<String>,
    manual_notes: Option<String>,
}

pub(super) async fn patch_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<UpdateProjectBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_write_projects() || !principal.allows_project(&id) {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权修改该项目", None);
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    if state.store.read_only {
        return json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None);
    }
    let notes_copy = body.manual_notes.clone();
    let res = state.store.with_conn(|conn| {
        projects::update_project(
            conn,
            &principal,
            &id,
            body.display_name.as_deref(),
            body.status.as_deref(),
            body.manual_notes.as_deref(),
        )
        .map_err(handoff_err_to_store)
    });
    match res {
        Ok(rec) => {
            if let Some(notes) = notes_copy.as_deref() {
                let _ = project_organizer::update_manual_notes(&state.store, &id, notes);
            }
            audit_best_effort(&state, &principal.name, "project.update", &id, "");
            Json(rec).into_response()
        }
        Err(e) => store_handoff_err_response(e),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct AddBindingBody {
    kind: String,
    value: String,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default = "default_true")]
    manual: bool,
}

fn default_true() -> bool {
    true
}

pub(super) async fn post_project_binding(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<AddBindingBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_write_projects() || !principal.allows_project(&id) {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权管理该项目绑定", None);
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    match state.store.with_conn(|conn| {
        projects::add_binding(
            conn,
            &principal,
            &id,
            &body.kind,
            &body.value,
            body.device_id.as_deref().unwrap_or(""),
            body.manual,
        )
        .map_err(handoff_err_to_store)
    }) {
        Ok(binding) => Json(binding).into_response(),
        Err(e) => store_handoff_err_response(e),
    }
}

pub(super) async fn delete_project_binding(
    State(state): State<Arc<AppState>>,
    Path((id, binding_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_write_projects() {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权删除该项目绑定", None);
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    let Ok(binding_num) = binding_id.trim().parse::<i64>() else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "无效的 binding ID", None);
    };
    match state.store.with_conn(|conn| {
        projects::remove_binding(conn, &principal, &id, binding_num).map_err(handoff_err_to_store)
    }) {
        Ok(removed) => Json(json!({ "ok": removed, "removed": removed })).into_response(),
        Err(e) => store_handoff_err_response(e),
    }
}

pub(super) async fn post_projects_resolve(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<projects::ProjectQuery>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_read_projects() {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "令牌没有 memory:read 权限", None);
    }
    match state.store.with_conn(|conn| {
        projects::resolve_project(conn, &principal, &body).map_err(handoff_err_to_store)
    }) {
        Ok(res) => Json(res).into_response(),
        Err(e) => store_handoff_err_response(e),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct MergeProjectsBody {
    source_project_id: String,
    target_project_id: String,
}

pub(super) async fn post_projects_merge(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<MergeProjectsBody>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let src_trim = body.source_project_id.trim();
    let dst_trim = body.target_project_id.trim();
    if !principal.can_write_projects() {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权合并这两个项目", None);
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    match state.store.with_conn(|conn| {
        projects::merge_projects(
            conn,
            &principal,
            src_trim,
            dst_trim,
        )
        .map_err(handoff_err_to_store)
    }) {
        Ok(receipt) => {
            audit_best_effort(
                &state,
                &principal.name,
                "project.merge",
                &format!("{}->{}", body.source_project_id, body.target_project_id),
                &receipt.merge_id.to_string(),
            );
            Json(receipt).into_response()
        }
        Err(e) => store_handoff_err_response(e),
    }
}

pub(super) async fn post_projects_merge_undo(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.can_write_projects() {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权撤销项目合并", None);
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    let Ok(merge_num) = id.trim().parse::<i64>() else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "无效的 merge ID", None);
    };
    match state.store.with_conn(|conn| {
        projects::undo_project_merge(conn, &principal, merge_num).map_err(handoff_err_to_store)
    }) {
        Ok(receipt) => {
            audit_best_effort(&state, &principal.name, "project.merge_undo", &id, "");
            Json(receipt).into_response()
        }
        Err(e) => store_handoff_err_response(e),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ProjectTurnsQuery {
    limit: Option<usize>,
    cursor: Option<String>,
    order: Option<String>,
    agent: Option<String>,
    session_id: Option<String>,
    since: Option<String>,
    until: Option<String>,
    q: Option<String>,
    hybrid: Option<bool>,
}

pub(super) async fn get_project_turns(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ProjectTurnsQuery>,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.allows_project(&id) {
        return json_error(StatusCode::FORBIDDEN, "permission_denied", "无权访问该项目", None);
    }
    let req = RecentTurnsQuery {
        limit: query.limit.unwrap_or(20).clamp(1, 100),
        order: query.order.unwrap_or_else(|| "desc".to_string()),
        query: query.q.unwrap_or_default(),
        include_reply: true,
        since: query.since,
        until: query.until,
        agent: query.agent,
        source: None,
        session_id: query.session_id,
        cursor: query.cursor,
    };
    let engine = (query.hybrid.unwrap_or(true) && state.plugins.is_enabled("semantic"))
        .then_some(state.semantic.as_ref());
    match state.store.search_project_turns(&principal, &id, &req, engine) {
        Ok(val) => Json(val).into_response(),
        Err(e) => map_handoff_error(e),
    }
}

#[derive(Debug, Default, Deserialize)]
struct ProjectOrganizeBody {
    #[serde(default)]
    force_rebuild: bool,
}

pub(super) async fn post_project_organize(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let principal = match resolve_actor_principal(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if !principal.is_owner() {
        return json_error(
            StatusCode::FORBIDDEN,
            "permission_denied",
            "触发项目整理仅限 owner",
            None,
        );
    }
    if !has_auth_header(&headers) || principal.client == "desktop-console" {
        if let Err(resp) = require_admin_header_only(&headers) {
            return resp;
        }
    }
    if state.store.read_only {
        return json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None);
    }
    if state.plugins.is_low_power() || state.organizer.is_paused() {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "low_power_paused",
            "低功耗或暂停模式下不执行自动整理",
            None,
        );
    }
    let parsed: ProjectOrganizeBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        ProjectOrganizeBody::default()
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
    let provider = match state.organizer.resolve_provider() {
        Ok(p) => p,
        Err(msg) => {
            return json_error(StatusCode::BAD_REQUEST, "llm_not_configured", &msg, None);
        }
    };
    let coord = state.organizer.coordinator();
    match state
        .organizer
        .project_organizer()
        .organize_project_with_coordinator(
            &state.store,
            provider.as_ref(),
            &id,
            parsed.force_rebuild,
            coord.as_deref(),
        )
        .await
    {
        Ok(outcome) => Json(outcome).into_response(),
        Err(msg) => json_error(StatusCode::BAD_REQUEST, "organize_failed", &msg, None),
    }
}

fn handoff_err_to_store(err: HandoffError) -> StoreError {
    match err {
        HandoffError::Invalid(m) => StoreError::Sqlite(format!("invalid:{m}")),
        HandoffError::Forbidden => StoreError::Sqlite("forbidden".into()),
        HandoffError::Conflict => StoreError::Sqlite("conflict".into()),
        HandoffError::Storage(s) => s,
    }
}

fn store_handoff_err_response(e: StoreError) -> Response {
    match e {
        StoreError::ReadOnly => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        StoreError::Sqlite(ref msg) if msg == "forbidden" => {
            json_error(StatusCode::FORBIDDEN, "permission_denied", "无权访问", None)
        }
        StoreError::Sqlite(ref msg) if msg == "conflict" => {
            json_error(StatusCode::CONFLICT, "conflict", "记录版本或内容冲突", None)
        }
        StoreError::Sqlite(ref msg) if msg.starts_with("invalid:") => json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            msg.strip_prefix("invalid:").unwrap_or(msg),
            None,
        ),
        other => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &other.to_string(), None),
    }
}
