//! Recent activity is process-local. Only a first-connection flag survives restart.
//! No message text, query, material identifiers, credentials or inferred behavior are stored.
use crate::{api::resolve_owner_auth, AppState};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use memobaton_core::store::Principal;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Serialize, Default, Clone)]
pub struct Activity {
    last_connected: Option<String>,
    last_report_received: Option<String>,
    last_report_persisted: Option<String>,
    last_search_hit: Option<String>,
    last_context_returned: Option<String>,
    client_acknowledged_index: Option<String>,
    client_acknowledged_policy: Option<String>,
}
#[derive(Default)]
pub struct Observations {
    current: Mutex<HashMap<i64, Activity>>,
    previous_reports: OnceLock<HashSet<String>>,
}

fn marker(id: i64, created_at: &str) -> String {
    format!("agent.connected.{id}.{created_at}")
}

// Only on the first successful request per grant in this process. The scope and
// issuance rules match isAgentGrant, including device and local console exclusions.
fn remember(s: &AppState, p: &Principal) {
    if p.all_projects() || p.client == "desktop-console" {
        return;
    }
    let Ok((via, created_at)) = s.store.with_conn(|conn| {
        Ok(conn.query_row(
            "SELECT via, created_at FROM tokens WHERE id=? AND COALESCE(revoked_at,'')=''",
            [p.id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?)
    }) else {
        return;
    };
    let agent_scope = p.scopes.iter().any(|scope| {
        matches!(scope.as_str(), "admin" | "transcript:read")
            || ["memory:", "commitments:", "project:"]
                .iter()
                .any(|prefix| scope.starts_with(prefix))
    });
    if via.starts_with("pair-link:") || (via != "admin-api" && !agent_scope) {
        return;
    }
    let key = marker(p.id, &created_at);
    if matches!(s.store.get_kv(&key), Ok(None)) {
        let _ = s.store.set_kv(&key, "1");
    }
}

pub fn observe(s: &AppState, p: &Principal, tool: &str, result: &Value, connection: bool) {
    let now = chrono::Utc::now().to_rfc3339();
    let mut map = s.activity.current.lock().unwrap();
    let row = map.entry(p.id).or_default();
    let first = connection && row.last_connected.is_none();
    if connection {
        row.last_connected = Some(now.clone());
    }
    let any = |key: &str| result[key].as_array().is_some_and(|v| !v.is_empty());
    match tool {
        "report" => {
            row.last_report_received = Some(now.clone());
            // A write-only receipt intentionally omits the stored material.
            // An idempotent retry did not persist a new turn.
            if result["ok"] == true
                && result["duplicate"] == false
                && result["material_id"].is_string()
            {
                row.last_report_persisted =
                    Some(result["received_at"].as_str().unwrap_or(&now).to_owned());
            }
        }
        "get_evidence" => row.last_context_returned = Some(now),
        "get_handoff"
            if [
                "requirements",
                "decisions",
                "recent_progress",
                "verification",
                "failed_attempts",
                "completed",
                "next",
                "suggestions",
                "blockers",
                "goal",
                "recent_turns",
            ]
            .iter()
            .any(|key| any(key))
                || result
                    .get("organized_summary")
                    .is_some_and(|v| !v.is_null()) =>
        {
            row.last_context_returned = Some(now)
        }
        "query_facts" | "recall" | "search_memories" | "search_transcript"
            if any("hits") || any("items") || any("user_inputs") =>
        {
            row.last_search_hit = Some(now.clone());
            row.last_context_returned = Some(now);
        }
        "ack_sync_status" => {
            row.client_acknowledged_policy = result["policy_version"].as_str().map(String::from);
            if result["session_index_complete"] == true {
                row.client_acknowledged_index = Some(now);
            }
        }
        _ => {}
    }
    drop(map);
    if first {
        remember(s, p);
    }
}

pub async fn status(State(s): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = resolve_owner_auth(&s, &headers, false) {
        return resp;
    }
    let Ok(tokens) = s.store.list_tokens() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // An absent marker is unknown, including grants issued by earlier versions.
    let Ok(seen) = s.store.with_conn(|conn| {
        let mut stmt = conn.prepare("SELECT key FROM app_kv WHERE key GLOB 'agent.connected.*'")?;
        let keys = stmt.query_map([], |row| row.get::<_, String>(0))?;
        Ok(keys.collect::<Result<HashSet<_>, _>>()?)
    }) else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    // Pre-upgrade reports have an authenticated source and server receipt time.
    // Only read attribution metadata, once per process, never a conversation body.
    let reports = s.activity.previous_reports.get_or_init(|| {
        s.store
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT t.id, t.created_at FROM agent_changes c
                 JOIN tokens t ON t.id = CAST(substr(c.source,7) AS INTEGER)
                 WHERE c.operation='report' AND c.source='agent:' || t.id
                   AND c.at >= t.created_at AND COALESCE(t.revoked_at,'')=''",
                )?;
                let keys =
                    stmt.query_map([], |r| Ok(marker(r.get(0)?, &r.get::<_, String>(1)?)))?;
                Ok(keys.collect::<Result<HashSet<_>, _>>()?)
            })
            .unwrap_or_default()
    });
    let map = s.activity.current.lock().unwrap();
    let agents = tokens
        .iter()
        .map(|token| {
            let observed = map.get(&token.id).cloned().unwrap_or_default();
            let key = marker(token.id, &token.created_at);
            let connected =
                observed.last_connected.is_some() || seen.contains(&key) || reports.contains(&key);
            json!({
                "token_id":token.id,"name":token.name,"client":token.client,
                "authorized":token.revoked_at.is_none() && !token.scopes.is_empty(),
                "observed":observed, "connection_seen":connected,
                "client_read":"unknown","adoption":"unknown","history_coverage":"unknown"
            })
        })
        .collect::<Vec<_>>();
    (
        [("cache-control", "no-store")],
        Json(json!({"window":"current_process","agents":agents})),
    )
        .into_response()
}
