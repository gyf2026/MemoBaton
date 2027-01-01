use super::{
    audit_best_effort, json_error, prepare_recording_pipeline, resolve_owner_auth,
    resolve_owner_principal,
};
use crate::AppState;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::host::host_capabilities_value;
use memobaton_core::plugin_contract::SelectionPreferences;
use memobaton_core::plugins::PluginActionError;
use memobaton_core::resources::ResourceManifest;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub(super) async fn get_admin_plugins(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let report = state.plugins.report();
    Json(json!({
        "host": host_capabilities_value(&state.host),
        "low_power": report.low_power,
        "components": report.components,
        "selected": report.selected,
        "enabled": report.enabled,
        "disabled": report.disabled,
        "background_tasks": report.background_tasks,
        "paused_tasks": report.paused_tasks,
    }))
    .into_response()
}

#[derive(Debug, Default, Deserialize)]
struct PluginActionBody {
    #[serde(default)]
    dry_run: Option<bool>,
    #[serde(default)]
    check_only: Option<bool>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    manifest: Option<ResourceManifest>,
}

pub(super) async fn post_admin_plugin_action(
    State(state): State<Arc<AppState>>,
    Path((id, action)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    // Defense-in-depth (P0-1): never let query-string dry_run/check_only silently degrade into a destructive action.
    if query.contains_key("dry_run") || query.contains_key("check_only") {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "dry_run and check_only must be passed in the JSON request body, not query parameters",
            None,
        );
    }
    let parsed: PluginActionBody = if body.is_empty() {
        PluginActionBody::default()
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

    let result = match action.as_str() {
        "enable" => state.plugins.enable(&id),
        "disable" => state.plugins.disable(&id),
        "uninstall" => state.plugins.uninstall(&id, parsed.dry_run.unwrap_or(true)),
        "update" => state.plugins.update_with_manifest(
            &id,
            parsed.check_only.unwrap_or(false),
            parsed.base_url.as_deref(),
            parsed.manifest.as_ref(),
        ),
        _ => {
            return json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                &format!("unknown plugin action: {action}"),
                None,
            )
        }
    };

    match result {
        Ok(res) => {
            if action == "enable" && matches!(id.as_str(), "mic" | "transcription" | "voiceprint")
                && state.plugins.is_enabled("transcription")
            {
                // Use the same preparation path as device uploads without
                // overriding a concurrent recording-only preference.
                if let Err(resp) = prepare_recording_pipeline(&state, true, None, None) {
                    return resp;
                }
            }
            audit_best_effort(&state, "owner", &format!("plugin.{action}"), &id, "");
            Json(res).into_response()
        }
        Err(PluginActionError::NotFound(msg)) => {
            json_error(StatusCode::NOT_FOUND, "not_found", &msg, None)
        }
        Err(PluginActionError::Invalid(msg)) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None)
        }
        Err(PluginActionError::Store(msg)) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &msg, None)
        }
    }
}

pub(super) async fn get_admin_plugin_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let config = match state.plugins.get_plugin_config(&id) {
        Ok(c) => c,
        Err(PluginActionError::NotFound(m)) => return json_error(StatusCode::NOT_FOUND, "not_found", &m, None),
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    };
    let schema = memobaton_core::plugins::PluginManager::plugin_config_schema(&id)
        .unwrap_or_else(|_| json!({}));
    Json(json!({ "plugin_id": id, "config": config, "schema": schema })).into_response()
}

pub(super) async fn put_admin_plugin_config(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(config): Json<Value>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match state.plugins.set_plugin_config(&id, config) {
        Ok(saved) => {
            audit_best_effort(&state, &principal.name, "plugin.config", &id, "");
            Json(json!({ "ok": true, "plugin_id": id, "config": saved })).into_response()
        }
        Err(PluginActionError::NotFound(m)) => json_error(StatusCode::NOT_FOUND, "not_found", &m, None),
        Err(PluginActionError::Invalid(m)) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &m, None),
        Err(PluginActionError::Store(m)) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &m, None),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct PlanComponentsBody {
    #[serde(default)]
    power_preference: Option<memobaton_core::plugin_contract::PowerPreference>,
    #[serde(default)]
    allow_remote_fallback: bool,
    #[serde(default)]
    cloud_consent: bool,
    #[serde(default)]
    preferred_components: Vec<String>,
    #[serde(default)]
    capability_id: Option<String>,
}

pub(super) async fn post_admin_plugins_plan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<PlanComponentsBody>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, true) {
        return resp;
    }
    let prefs = SelectionPreferences {
        power_preference: body
            .power_preference
            .unwrap_or(memobaton_core::plugin_contract::PowerPreference::Balanced),
        allow_remote_fallback: body.allow_remote_fallback,
        cloud_consent: body.cloud_consent,
        preferred_components: body.preferred_components,
    };
    let (selection, candidates) = state
        .plugins
        .plan_components(&prefs, body.capability_id.as_deref());
    Json(json!({ "selection": selection, "candidates": candidates })).into_response()
}
