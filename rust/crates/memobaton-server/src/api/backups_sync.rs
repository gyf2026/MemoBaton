use super::{audit_best_effort, json_error, resolve_owner_auth, resolve_owner_principal};
use crate::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::recovery;
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

fn backup_dir(state: &AppState) -> std::path::PathBuf {
    state
        .store
        .db_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("backups")
}

// ---------------------------------------------------------------------------
// Backups (cross-hub sync routes removed per D2: hubs remain independent)
// ---------------------------------------------------------------------------

pub(super) async fn get_admin_backups(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    match recovery::list_backups(&backup_dir(&state)) {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    }
}

#[derive(Deserialize, Default)]
pub(super) struct BackupOptions {
    #[serde(default)]
    include_audio: bool,
}

pub(super) async fn post_admin_backups_create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    options: Option<Json<BackupOptions>>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let include_audio = options.is_some_and(|o| o.include_audio);
    let owner = state.clone();
    match tokio::task::spawn_blocking(move || {
        recovery::create_backup_with_audio(&owner.store, &backup_dir(&owner), include_audio)
    })
    .await
    .unwrap_or_else(|_| Err(StoreError::Io("backup interrupted".into())))
    {
        Ok(manifest) => {
            audit_best_effort(&state, &principal.name, "backup.create", &manifest.backup_id, "");
            Json(manifest).into_response()
        }
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "backup_failed", &e.to_string(), None),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct VerifyBackupBody {
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    path: Option<String>,
}

pub(super) async fn post_admin_backups_verify(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<VerifyBackupBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let dir = backup_dir(&state);
    let raw = body
        .filename
        .as_deref()
        .or(body.path.as_deref())
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() || raw.contains("..") {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "无效的备份文件名或路径", None);
    }
    let candidate = if std::path::Path::new(raw).is_absolute() {
        std::path::PathBuf::from(raw)
    } else if raw.contains('/') || raw.contains('\\') {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "备份文件名不得包含路径分隔符", None);
    } else {
        dir.join(raw)
    };
    let (Ok(canon_dir), Ok(canon_file)) =
        (std::fs::canonicalize(&dir), std::fs::canonicalize(&candidate))
    else {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未找到备份文件", None);
    };
    if !canon_file.starts_with(&canon_dir) {
        return json_error(StatusCode::FORBIDDEN, "path_denied", "备份路径必须在备份目录内", None);
    }
    match tokio::task::spawn_blocking(move || recovery::verify_backup(&canon_file))
        .await
        .unwrap_or_else(|_| Err(StoreError::Io("verification interrupted".into())))
    {
        Ok(ver) => Json(ver).into_response(),
        Err(e) => json_error(StatusCode::BAD_REQUEST, "verify_failed", &e.to_string(), None),
    }
}
