use super::{audit_best_effort, json_error, resolve_owner_auth, resolve_owner_principal};
use crate::AppState;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use memobaton_core::rules;
use memobaton_core::rules::{RulesError, RulesPatch};
use memobaton_core::store::StoreError;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub(super) struct RulesQuery {
    history: Option<bool>,
    limit: Option<usize>,
}

pub(super) async fn get_admin_rules(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<RulesQuery>,
) -> Response {
    if let Err(resp) = resolve_owner_auth(&state, &headers, false) {
        return resp;
    }
    let bundle = match rules::get_rules(&state.store) {
        Ok(b) => b,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None),
    };
    let mut out = json!({ "rules": bundle, "update_configured": state.rule_updates.configured() });
    if query.history.unwrap_or(false) {
        let limit = query.limit.unwrap_or(20).clamp(1, 50);
        if let Ok(hist) = rules::list_rules_history(&state.store, limit) {
            out["history"] = json!(hist);
        }
    }
    Json(out).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum RuleCheck {
    File(crate::rule_updates::Envelope),
    Configured {},
    Official {},
    Automatic {},
}

pub(super) async fn check_rule_update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<RuleCheck>,
) -> Response {
    if let Err(resp) = resolve_owner_principal(&state, &headers, true) {
        return resp;
    }
    if let RuleCheck::File(package) = input {
        return match state.rule_updates.verify(&package) {
            Ok(_) => Json(package).into_response(),
            Err(msg) => json_error(StatusCode::BAD_REQUEST, "invalid_rule_package", msg, None),
        };
    }
    let automatic = matches!(input, RuleCheck::Automatic {});
    match state.rule_updates.download(automatic).await {
        None if automatic => Json(serde_json::Value::Null).into_response(),
        Some(package) => Json(package).into_response(),
        None => json_error(StatusCode::BAD_GATEWAY, "rule_check_failed", "无法获取或验证规则包", None),
    }
}

#[derive(Deserialize)]
#[serde(rename_all="snake_case")]
enum RuleRestore { Previous, Builtin }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateRulesBody {
    package: Option<crate::rule_updates::Envelope>,
    restore_package: Option<RuleRestore>,
    expected_version: u64,
    #[serde(default)]
    patch: Option<RulesPatch>,
    #[serde(default)]
    reset: bool,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

pub(super) async fn put_admin_rules(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<UpdateRulesBody>,
) -> Response {
    let principal = match resolve_owner_principal(&state, &headers, true) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let count = [body.reset, body.patch.is_some(), body.package.is_some(), body.restore_package.is_some()]
        .into_iter().filter(|v| *v).count();
    if count != 1 || (!body.reset && body.key.is_some()) {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请指定单项规则操作", None);
    }
    let result = if let Some(package) = body.package {
        let package = match state.rule_updates.verify(&package) {
            Ok(p) => p,
            Err(msg) => return json_error(StatusCode::BAD_REQUEST, "invalid_rule_package", msg, None),
        };
        rules::change_package(&state.store, body.expected_version, rules::PackageChange::Install(package), &principal.name)
    } else if let Some(target) = body.restore_package {
        let change = match target {
            RuleRestore::Previous => rules::PackageChange::Previous,
            RuleRestore::Builtin => rules::PackageChange::Builtin,
        };
        rules::change_package(&state.store, body.expected_version, change, &principal.name)
    } else if body.reset {
        rules::reset_rules(&state.store, body.expected_version, body.key.as_deref(), &principal.name)
    } else if let Some(patch) = body.patch {
        rules::update_rules(
            &state.store,
            body.expected_version,
            patch,
            &principal.name,
            body.reason.as_deref().unwrap_or(""),
        )
    } else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_input", "请提供 patch 或 reset=true", None);
    };
    match result {
        Ok(bundle) => {
            audit_best_effort(
                &state,
                &principal.name,
                if body.reset { "rules.reset" } else { "rules.update" },
                "rules",
                body.reason.as_deref().unwrap_or(""),
            );
            Json(bundle).into_response()
        }
        Err(RulesError::Conflict { expected, current }) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!("规则版本冲突 (expected {expected}, current {current})"),
                "code": "conflict",
                "expected_version": expected,
                "current_version": current,
            })),
        )
            .into_response(),
        Err(RulesError::Validation(msg)) => json_error(StatusCode::BAD_REQUEST, "invalid_input", &msg, None),
        Err(RulesError::Store(StoreError::ReadOnly)) => {
            json_error(StatusCode::CONFLICT, "read_only_db", "database is read-only", None)
        }
        Err(RulesError::Store(e)) => {
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error", &e.to_string(), None)
        }
    }
}
