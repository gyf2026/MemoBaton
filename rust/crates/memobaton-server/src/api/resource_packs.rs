use super::{audit_best_effort, json_error, resolve_owner_auth};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::resources::{
    CheckOptions, DownloadOptions, ResourceError, ResourceManifest, ResourceSource,
};
use memobaton_core::{guided, resources};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// P1 Resource-pack lifecycle (`/api/admin/resources*`)
// ---------------------------------------------------------------------------

fn resource_error_response(err: ResourceError) -> Response {
    match err {
        ResourceError::Rejected(check) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "资源包校验未通过",
                "code": "resource_rejected",
                "retry": false,
                "check": check,
            })),
        )
            .into_response(),
        ResourceError::TrialLoadFailed {
            id,
            version,
            reason,
        } => json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "trial_load_failed",
            &format!("资源包 {id}@{version} 试载失败，已保留原可用版本: {reason}"),
            None,
        ),
        ResourceError::InUse(msg) => json_error(StatusCode::CONFLICT, "resource_in_use", &msg, None),
        ResourceError::NotFound(msg) => json_error(StatusCode::NOT_FOUND, "not_found", &msg, None),
        ResourceError::InvalidInput(msg) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None)
        }
        ResourceError::InsufficientSpace(msg) => {
            json_error(StatusCode::INSUFFICIENT_STORAGE, "insufficient_space", &msg, None)
        }
        ResourceError::ReadOnly => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        ResourceError::Io(msg) | ResourceError::Store(msg) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &msg, None)
        }
    }
}

pub(super) async fn get_admin_resources(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    match resources::list_resources(&state.store) {
        Ok(report) => Json(report).into_response(),
        Err(err) => resource_error_response(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct CheckResourceBody {
    manifest: ResourceManifest,
    #[serde(default)]
    actual_sha256: Option<String>,
    #[serde(default)]
    available_bytes: Option<u64>,
    #[serde(default)]
    supported_engines: Option<Vec<String>>,
    #[serde(default)]
    require_signature: Option<bool>,
}

pub(super) async fn post_admin_resources_check(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<CheckResourceBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let opts = CheckOptions {
        actual_sha256: body.actual_sha256,
        available_bytes: body.available_bytes,
        supported_engines: body
            .supported_engines
            .or_else(|| Some(resources::default_supported_engines())),
        require_signature: body.require_signature.unwrap_or(true),
    };
    let result = resources::check_manifest(&state.store, &body.manifest, &opts);
    Json(result).into_response()
}

#[derive(Debug, Deserialize)]
pub(super) struct InstallResourceBody {
    manifest: ResourceManifest,
    #[serde(default)]
    payload_base64: Option<String>,
    #[serde(default)]
    payload_text: Option<String>,
    #[serde(default)]
    local_dir: Option<String>,
    #[serde(default)]
    available_bytes: Option<u64>,
    #[serde(default)]
    supported_engines: Option<Vec<String>>,
}

pub(super) async fn post_admin_resources_install(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<InstallResourceBody>,
) -> Response {
    let admin_principal = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let actor = admin_principal
        .as_ref()
        .map(|x| x.name.clone())
        .unwrap_or_else(|| "owner".to_string());
    // Restrict `local_dir` install source strictly to `owner` scope to eliminate
    // non-owner local filesystem path existence oracle.
    if body.local_dir.is_some() {
        if let Some(ref p) = admin_principal {
            if !p.is_owner() {
                return json_error(
                    StatusCode::FORBIDDEN,
                    "owner_only",
                    "local_dir 安装源仅限 owner 身份使用",
                    None,
                );
            }
        }
    }
    let opts = CheckOptions {
        actual_sha256: None,
        available_bytes: body.available_bytes,
        supported_engines: body
            .supported_engines
            .or_else(|| Some(resources::default_supported_engines())),
        require_signature: true,
    };

    let outcome = if let Some(ref b64) = body.payload_base64 {
        match resources::decode_base64_flexible(b64) {
            Ok(bytes) => resources::install_resource_pack(
                &state.store,
                &body.manifest,
                ResourceSource::SingleFile(&bytes),
                &opts,
                resources::default_trial_load,
            ),
            Err(e) => Err(ResourceError::InvalidInput(format!("payload_base64 解码失败: {e}"))),
        }
    } else if let Some(ref text) = body.payload_text {
        resources::install_resource_pack(
            &state.store,
            &body.manifest,
            ResourceSource::SingleFile(text.as_bytes()),
            &opts,
            resources::default_trial_load,
        )
    } else if let Some(ref dir) = body.local_dir {
        resources::install_resource_pack(
            &state.store,
            &body.manifest,
            ResourceSource::LocalDir(std::path::Path::new(dir)),
            &opts,
            resources::default_trial_load,
        )
    } else {
        Err(ResourceError::InvalidInput(
            "必须提供 payload_base64、payload_text 或 local_dir 之一".into(),
        ))
    };

    match outcome {
        Ok(res) => {
            state.plugins.model_changed(&res.kind);
            audit_best_effort(
                &state,
                &actor,
                "resource.install",
                &format!("{}@{}", res.id, res.version),
                &format!("kind={}", res.kind),
            );
            Json(res).into_response()
        }
        Err(err) => resource_error_response(err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct DownloadResourceBody {
    manifest: ResourceManifest,
    url: String,
    #[serde(default)]
    max_bytes: Option<u64>,
    #[serde(default)]
    timeout_secs: Option<u64>,
    #[serde(default)]
    supported_engines: Option<Vec<String>>,
}

pub(super) async fn post_admin_resources_download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<DownloadResourceBody>,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".to_string()),
        Err(resp) => return resp,
    };
    if let Some(dir) = state.store.db_path.parent() {
        if let Err(message) = guided::check_model_runtime(dir, &body.manifest.kind) {
            return json_error(StatusCode::CONFLICT, "missing_dependency", message, None);
        }
    }
    let max_bytes = body
        .max_bytes
        .unwrap_or(resources::DEFAULT_MAX_DOWNLOAD_BYTES)
        .min(resources::DEFAULT_MAX_DOWNLOAD_BYTES);
    let opts = DownloadOptions {
        allow_loopback: resources::allow_loopback_from_env(),
        max_bytes,
        timeout_secs: body
            .timeout_secs
            .unwrap_or(resources::DEFAULT_DOWNLOAD_TIMEOUT_SECS)
            .clamp(1, 600),
        check_opts: CheckOptions {
            actual_sha256: None,
            // Always run real filesystem free-space precheck on HTTP requests.
            available_bytes: None,
            supported_engines: body
                .supported_engines
                .or_else(|| Some(resources::default_supported_engines())),
            require_signature: true,
        },
    };
    match resources::download_and_install_resource_pack(
        &state.store,
        &body.manifest,
        &body.url,
        &opts,
        resources::default_trial_load,
    )
    .await
    {
        Ok(res) => {
            state.plugins.model_changed(&res.kind);
            audit_best_effort(
                &state,
                &actor,
                "resource.download",
                &format!("{}@{}", res.id, res.version),
                &format!(
                    "kind={} bytes={} resumed_from={} fallback_reset={}",
                    res.kind, res.total_bytes, res.resumed_from_bytes, res.fallback_reset
                ),
            );
            Json(res).into_response()
        }
        Err(err) => resource_error_response(err),
    }
}

pub(super) async fn post_admin_resources_rollback(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".to_string()),
        Err(resp) => return resp,
    };
    match resources::rollback_resource(&state.store, &id) {
        Ok(res) => {
            if let Ok(report) = resources::list_resources(&state.store) {
                if let Some(pack) = report.packs.iter()
                    .find(|p| p.id == res.id && p.version == res.active_version)
                {
                    state.plugins.model_changed(&pack.kind);
                }
            }
            audit_best_effort(
                &state,
                &actor,
                "resource.rollback",
                &res.id,
                &format!("active={}", res.active_version),
            );
            Json(res).into_response()
        }
        Err(err) => resource_error_response(err),
    }
}

pub(super) async fn delete_admin_resources_version(
    State(state): State<Arc<AppState>>,
    Path((id, version)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let actor = match resolve_owner_auth(&state, &headers, true) {
        Ok(p) => p.map(|x| x.name).unwrap_or_else(|| "owner".to_string()),
        Err(resp) => return resp,
    };
    match resources::delete_resource_version(&state.store, &id, &version) {
        Ok(res) => {
            state.plugins.reconcile_workers();
            audit_best_effort(
                &state,
                &actor,
                "resource.delete",
                &format!("{id}@{version}"),
                &format!("freed_bytes={}", res.freed_bytes),
            );
            Json(res).into_response()
        }
        Err(err) => resource_error_response(err),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CatalogQuery {
    lang: Option<String>,
}

pub(super) async fn get_admin_resources_catalog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<CatalogQuery>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(guided::build_model_catalog(&state.store, query.lang.as_deref())).into_response()
}

pub(super) async fn get_admin_resources_jobs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    Json(json!({ "jobs": state.jobs.list() })).into_response()
}
