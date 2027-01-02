//! Unified group Agent management for joined multi-center groups.
//!
//! Design boundaries:
//! - Only active when the center is joined in a center group (single-center installs are untouched).
//! - Shared across the group: stable `agent_id`, name/display_name/description, category scopes,
//!   allowed_sources, sync_policy, status (`active` | `paused` | `revoked`), and attachment metadata.
//! - Local-only per hub: bearer token hashes/secrets, OAuth credentials, and device keys.
//! - Existing local tokens are never auto-merged by name; reusing an Agent identity requires an
//!   explicit `agent_id`.
//! - Synced policies can never escalate an Agent to `owner` or `admin`.

use crate::center_sync::ensure_center_sync_schema;
use crate::centers::{get_group, CenterError};
use crate::store::{
    generate_uuid_v4, parse_scopes, revoke_token_by_id_tx, set_token_paused_tx, to_iso,
    valid_grant, Store, KV_INSTANCE_ID, KV_TOKEN_SOURCES_PREFIX,
};
use crate::access::normalize_allowed_sources;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const KV_HUB_NAME: &str = "hub.name";

pub const CENTER_AGENTS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS center_group_agents (
    agent_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    display_name TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    client TEXT NOT NULL DEFAULT '',
    scopes_json TEXT NOT NULL,
    allowed_sources_json TEXT,
    sync_policy_json TEXT,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'revoked')),
    policy_version INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL,
    updated_by_member_id TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS center_agent_attachments (
    attachment_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL,
    member_id TEXT NOT NULL,
    instance_id TEXT NOT NULL,
    center_name TEXT NOT NULL DEFAULT '',
    local_token_id INTEGER,
    token_name TEXT NOT NULL DEFAULT '',
    client TEXT NOT NULL DEFAULT '',
    via TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'revoked')),
    applied_status TEXT NOT NULL DEFAULT 'active' CHECK (applied_status IN ('active', 'revoked')),
    applied_policy_version INTEGER NOT NULL DEFAULT 0,
    last_seen_at TEXT,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_center_agent_attachments_agent
    ON center_agent_attachments(agent_id);
CREATE INDEX IF NOT EXISTS idx_center_agent_attachments_member_token
    ON center_agent_attachments(member_id, local_token_id);
"#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupAgentRecord {
    pub agent_id: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub client: String,
    pub scopes: Vec<String>,
    pub allowed_sources: Option<Vec<String>>,
    pub sync_policy: Option<Value>,
    pub status: String,
    pub policy_version: i64,
    pub updated_at: String,
    pub updated_by_member_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentAttachmentRecord {
    pub attachment_id: String,
    pub agent_id: String,
    pub member_id: String,
    pub instance_id: String,
    pub center_name: String,
    pub local_token_id: Option<i64>,
    pub token_name: String,
    pub client: String,
    pub via: String,
    pub status: String,
    pub applied_status: String,
    pub applied_policy_version: i64,
    pub last_seen_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct GroupAgentPatch {
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub allowed_sources: Option<Option<Vec<String>>>,
    pub sync_policy: Option<Option<Value>>,
    pub status: Option<String>,
}

/// Only Agent grants (MCP / Skill / OAuth) join `center_group_agents`.
/// Owner/admin, device/recorder, and internal `center:exchange` credentials stay excluded.
pub fn is_agent_token_row(scopes: &[String], via: &str) -> bool {
    if scopes.is_empty() {
        return false;
    }
    if scopes
        .iter()
        .any(|s| s == "owner" || s == "admin" || s == crate::centers::CENTER_EXCHANGE_SCOPE)
    {
        return false;
    }
    if via.starts_with("pair-")
        || via == "cli"
        || via == "center_member"
        || via == "center_intro"
        || via.starts_with("center_")
    {
        return false;
    }
    if scopes.len() == 1 && matches!(scopes[0].as_str(), "audio:upload" | "transcript:write") {
        return false;
    }
    true
}

fn has_privileged_scope(scopes: &[String]) -> bool {
    scopes.iter().any(|s| {
        matches!(
            s.trim(),
            "owner"
                | "admin"
                | "agent:shared"
                | "memory:report"
                | "memory:cross_source"
                | "center:exchange"
        )
    })
}

fn token_sync_policy_key(token_id: i64) -> String {
    format!("agent.sync_policy.{token_id}")
}

fn token_paused_key(token_id: i64) -> String {
    format!("{}{token_id}", crate::store::KV_TOKEN_PAUSED_PREFIX)
}

fn read_kv_opt(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT value FROM app_kv WHERE key = ?1", [key], |r| r.get(0))
        .optional()
}

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        [name],
        |_| Ok(true),
    )
    .optional()
    .map(|o| o.unwrap_or(false))
}

fn read_local_meta(tx: &Connection) -> (String, String) {
    let inst = read_kv_opt(tx, KV_INSTANCE_ID)
        .ok()
        .flatten()
        .unwrap_or_default();
    let name = read_kv_opt(tx, KV_HUB_NAME)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "MemoBaton".to_string());
    (inst, name)
}

fn read_agent_tx(tx: &Connection, agent_id: &str) -> rusqlite::Result<Option<GroupAgentRecord>> {
    tx.query_row(
        "SELECT agent_id, name, display_name, description, client, scopes_json,
                allowed_sources_json, sync_policy_json, status, policy_version,
                updated_at, updated_by_member_id
         FROM center_group_agents WHERE agent_id = ?1",
        [agent_id],
        row_to_group_agent,
    )
    .optional()
}

fn row_to_group_agent(r: &rusqlite::Row<'_>) -> rusqlite::Result<GroupAgentRecord> {
    let scopes_raw: String = r.get(5)?;
    let sources_raw: Option<String> = r.get(6)?;
    let policy_raw: Option<String> = r.get(7)?;
    Ok(GroupAgentRecord {
        agent_id: r.get(0)?,
        name: r.get(1)?,
        display_name: r.get(2)?,
        description: r.get(3)?,
        client: r.get(4)?,
        scopes: parse_scopes(&scopes_raw),
        allowed_sources: sources_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
            .and_then(|v| normalize_allowed_sources(Some(v))),
        sync_policy: policy_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok()),
        status: r.get(8)?,
        policy_version: r.get(9)?,
        updated_at: r.get(10)?,
        updated_by_member_id: r.get(11)?,
    })
}

fn row_to_attachment(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentAttachmentRecord> {
    Ok(AgentAttachmentRecord {
        attachment_id: r.get(0)?,
        agent_id: r.get(1)?,
        member_id: r.get(2)?,
        instance_id: r.get(3)?,
        center_name: r.get(4)?,
        local_token_id: r.get(5)?,
        token_name: r.get(6)?,
        client: r.get(7)?,
        via: r.get(8)?,
        status: r.get(9)?,
        applied_status: r.get(10)?,
        applied_policy_version: r.get(11)?,
        last_seen_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

/// Ensure every active local Agent token has a group agent identity & attachment.
/// Never auto-merges by name; performs zero writes when everything is already registered.
pub(crate) fn ensure_local_agent_registrations_tx(
    tx: &Connection,
    local_member_id: &str,
    local_instance_id: &str,
    local_center_name: &str,
) -> rusqlite::Result<usize> {
    if !table_exists(tx, "center_group_agents")? || !table_exists(tx, "tokens")? {
        return Ok(0);
    }
    let now_iso = to_iso(Utc::now());
    let mut changed = 0usize;

    // 1. Reconcile any locally revoked token whose attachment is still active.
    let mut rev_stmt = tx.prepare(
        "SELECT a.attachment_id, a.local_token_id
         FROM center_agent_attachments a
         JOIN tokens t ON t.id = a.local_token_id
         WHERE a.member_id = ?1
           AND a.local_token_id IS NOT NULL
           AND a.status = 'active'
           AND COALESCE(t.revoked_at, '') <> ''",
    )?;
    let revoked_pairs: Vec<(String, i64)> = rev_stmt
        .query_map([local_member_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(rev_stmt);
    for (att_id, _tid) in revoked_pairs {
        tx.execute(
            "UPDATE center_agent_attachments
             SET status = 'revoked', applied_status = 'revoked', updated_at = ?1
             WHERE attachment_id = ?2",
            params![now_iso, att_id],
        )?;
        changed += 1;
    }

    // 2. Register active local Agent tokens that do not yet have any local attachment row.
    let mut stmt = tx.prepare(
        "SELECT t.id, t.name, t.scopes, COALESCE(t.client, ''), COALESCE(t.via, ''), COALESCE(t.display_name, '')
         FROM tokens t
         WHERE COALESCE(t.revoked_at, '') = ''
           AND COALESCE(t.client, '') <> 'center-member'
           AND NOT EXISTS (
               SELECT 1 FROM center_agent_attachments a
               WHERE a.member_id = ?1 AND a.local_token_id = t.id
           )
         ORDER BY t.id ASC",
    )?;
    let rows: Vec<(i64, String, String, String, String, String)> = stmt
        .query_map([local_member_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    for (tid, name, scopes_raw, client, via, display_name) in rows {
        let scopes = parse_scopes(&scopes_raw);
        if !is_agent_token_row(&scopes, &via) {
            continue;
        }
        let sources_raw = read_kv_opt(tx, &format!("{KV_TOKEN_SOURCES_PREFIX}{name}"))?;
        let policy_raw = read_kv_opt(tx, &token_sync_policy_key(tid))?;
        let paused = read_kv_opt(tx, &token_paused_key(tid))?.as_deref() == Some("true");
        let agent_id = generate_uuid_v4();
        let attachment_id = generate_uuid_v4();
        let scopes_json = serde_json::to_string(&scopes).unwrap_or_else(|_| "[]".into());
        let status = if paused { "paused" } else { "active" };

        tx.execute(
            "INSERT INTO center_group_agents(
                agent_id, name, display_name, description, client, scopes_json,
                allowed_sources_json, sync_policy_json, status, policy_version,
                updated_at, updated_by_member_id
             ) VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7, ?8, 1, ?9, ?10)",
            params![
                agent_id,
                name,
                display_name,
                client,
                scopes_json,
                sources_raw,
                policy_raw,
                status,
                now_iso,
                local_member_id,
            ],
        )?;
        tx.execute(
            "INSERT INTO center_agent_attachments(
                attachment_id, agent_id, member_id, instance_id, center_name,
                local_token_id, token_name, client, via, status, applied_status,
                applied_policy_version, last_seen_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', 'active', 1, NULL, ?10)",
            params![
                attachment_id,
                agent_id,
                local_member_id,
                local_instance_id,
                local_center_name,
                tid,
                name,
                client,
                via,
                now_iso,
            ],
        )?;
        changed += 1;
    }

    Ok(changed)
}

/// Apply a group agent's policy & status onto one local token inside the caller's transaction.
pub(crate) fn enforce_agent_policy_on_local_token_tx(
    tx: &Connection,
    local_member_id: &str,
    local_token_id: i64,
    agent: &GroupAgentRecord,
    attachment_status: &str,
    now_iso: &str,
) -> rusqlite::Result<()> {
    if agent.status == "revoked" || attachment_status == "revoked" {
        let _ = revoke_token_by_id_tx(tx, local_token_id)?;
        tx.execute(
            "UPDATE center_agent_attachments
             SET status = 'revoked', applied_status = 'revoked',
                 applied_policy_version = MAX(applied_policy_version, ?1),
                 updated_at = ?2
             WHERE member_id = ?3 AND local_token_id = ?4",
            params![agent.policy_version, now_iso, local_member_id, local_token_id],
        )?;
        return Ok(());
    }

    let existing: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT name, revoked_at FROM tokens WHERE id = ?1",
            [local_token_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((token_name, revoked_at)) = existing else {
        tx.execute(
            "UPDATE center_agent_attachments
             SET applied_status = 'revoked', status = 'revoked', updated_at = ?1
             WHERE member_id = ?2 AND local_token_id = ?3",
            params![now_iso, local_member_id, local_token_id],
        )?;
        return Ok(());
    };
    if revoked_at.as_deref().is_some_and(|s| !s.is_empty()) {
        tx.execute(
            "UPDATE center_agent_attachments
             SET applied_status = 'revoked', status = 'revoked', updated_at = ?1
             WHERE member_id = ?2 AND local_token_id = ?3",
            params![now_iso, local_member_id, local_token_id],
        )?;
        return Ok(());
    }

    // Never allow a synced agent record to grant owner/admin privileges or invalid grants.
    if has_privileged_scope(&agent.scopes)
        || agent.scopes.is_empty()
        || !valid_grant(
            agent.scopes.iter().map(String::as_str),
            agent.allowed_sources.is_some(),
        )
    {
        return Ok(());
    }

    let scopes_json = serde_json::to_string(&agent.scopes).unwrap_or_else(|_| "[]".into());
    tx.execute(
        "UPDATE tokens SET scopes = ?1, display_name = ?2 WHERE id = ?3",
        params![scopes_json, agent.display_name, local_token_id],
    )?;

    let src_key = format!("{KV_TOKEN_SOURCES_PREFIX}{token_name}");
    match &agent.allowed_sources {
        None => {
            tx.execute("DELETE FROM app_kv WHERE key = ?1", [src_key])?;
        }
        Some(list) => {
            let json = serde_json::to_string(list).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![src_key, json, now_iso],
            )?;
        }
    }

    let sp_key = token_sync_policy_key(local_token_id);
    match &agent.sync_policy {
        Some(sp) => {
            let sp_json = serde_json::to_string(sp).unwrap_or_else(|_| "{}".into());
            tx.execute(
                "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![sp_key, sp_json, now_iso],
            )?;
        }
        None => {
            tx.execute("DELETE FROM app_kv WHERE key = ?1", [sp_key])?;
        }
    }

    set_token_paused_tx(tx, local_token_id, agent.status == "paused")?;

    tx.execute(
        "UPDATE center_agent_attachments
         SET applied_policy_version = ?1, updated_at = ?2
         WHERE member_id = ?3 AND local_token_id = ?4",
        params![agent.policy_version, now_iso, local_member_id, local_token_id],
    )?;
    Ok(())
}

fn enforce_agent_on_all_local_attachments_tx(
    tx: &Connection,
    local_member_id: &str,
    agent: &GroupAgentRecord,
    now_iso: &str,
) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare(
        "SELECT local_token_id, status FROM center_agent_attachments
         WHERE agent_id = ?1 AND member_id = ?2 AND local_token_id IS NOT NULL",
    )?;
    let locals: Vec<(i64, String)> = stmt
        .query_map(params![agent.agent_id, local_member_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for (tid, att_status) in locals {
        enforce_agent_policy_on_local_token_tx(tx, local_member_id, tid, agent, &att_status, now_iso)?;
    }
    Ok(())
}

/// Apply an incoming synced `group_agent` record using monotonic `policy_version`.
/// On ties, `revoked` wins; otherwise newer `updated_at` wins.
pub(crate) fn apply_synced_group_agent_tx(
    tx: &Connection,
    local_member_id: &str,
    payload: &Value,
    created_at: &str,
) -> rusqlite::Result<()> {
    let Some(agent_id) = payload.get("agent_id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let scopes: Vec<String> = payload
        .get("scopes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if has_privileged_scope(&scopes) || scopes.is_empty() {
        return Ok(());
    }
    let status = match payload.get("status").and_then(Value::as_str).unwrap_or("active") {
        "paused" => "paused",
        "revoked" => "revoked",
        _ => "active",
    };
    let policy_version = payload.get("policy_version").and_then(Value::as_i64).unwrap_or(1);
    let updated_at = payload.get("updated_at").and_then(Value::as_str).unwrap_or(created_at);

    if let Some(existing) = read_agent_tx(tx, agent_id)? {
        if existing.status == "revoked" {
            return Ok(());
        }
        if policy_version < existing.policy_version {
            return Ok(());
        }
        if policy_version == existing.policy_version {
            if status != "revoked" && updated_at <= existing.updated_at.as_str() {
                return Ok(());
            }
        }
    }

    let allowed_sources: Option<Vec<String>> = payload
        .get("allowed_sources")
        .and_then(|v| if v.is_null() { None } else { serde_json::from_value(v.clone()).ok() })
        .and_then(|v| normalize_allowed_sources(Some(v)));
    let sync_policy = payload.get("sync_policy").filter(|v| !v.is_null()).cloned();
    let scopes_json = serde_json::to_string(&scopes).unwrap_or_else(|_| "[]".into());
    let sources_json = allowed_sources.as_ref().map(|v| serde_json::to_string(v).unwrap_or_else(|_| "[]".into()));
    let policy_json = sync_policy.as_ref().map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into()));

    let incoming = GroupAgentRecord {
        agent_id: agent_id.to_string(),
        name: payload.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
        display_name: payload.get("display_name").and_then(Value::as_str).unwrap_or("").to_string(),
        description: payload.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
        client: payload.get("client").and_then(Value::as_str).unwrap_or("").to_string(),
        scopes,
        allowed_sources,
        sync_policy,
        status: status.to_string(),
        policy_version,
        updated_at: updated_at.to_string(),
        updated_by_member_id: payload.get("updated_by_member_id").and_then(Value::as_str).unwrap_or("").to_string(),
    };

    tx.execute(
        "INSERT INTO center_group_agents(
            agent_id, name, display_name, description, client, scopes_json,
            allowed_sources_json, sync_policy_json, status, policy_version,
            updated_at, updated_by_member_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(agent_id) DO UPDATE SET
            name = excluded.name,
            display_name = excluded.display_name,
            description = excluded.description,
            client = excluded.client,
            scopes_json = excluded.scopes_json,
            allowed_sources_json = excluded.allowed_sources_json,
            sync_policy_json = excluded.sync_policy_json,
            status = excluded.status,
            policy_version = excluded.policy_version,
            updated_at = excluded.updated_at,
            updated_by_member_id = excluded.updated_by_member_id",
        params![
            incoming.agent_id,
            incoming.name,
            incoming.display_name,
            incoming.description,
            incoming.client,
            scopes_json,
            sources_json,
            policy_json,
            incoming.status,
            incoming.policy_version,
            incoming.updated_at,
            incoming.updated_by_member_id,
        ],
    )?;

    if incoming.status == "revoked" {
        tx.execute(
            "UPDATE center_agent_attachments
             SET status = 'revoked', updated_at = ?1
             WHERE agent_id = ?2 AND status <> 'revoked'",
            params![to_iso(Utc::now()), incoming.agent_id],
        )?;
    }

    let now_iso = to_iso(Utc::now());
    enforce_agent_on_all_local_attachments_tx(tx, local_member_id, &incoming, &now_iso)?;
    Ok(())
}

/// Apply an incoming synced `agent_attachment` record.
/// Preserves local `local_token_id`, treats `revoked` monotonically, and enforces local revocations immediately.
pub(crate) fn apply_synced_agent_attachment_tx(
    tx: &Connection,
    local_member_id: &str,
    payload: &Value,
    created_at: &str,
) -> rusqlite::Result<()> {
    let Some(attachment_id) = payload.get("attachment_id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let Some(agent_id) = payload.get("agent_id").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let member_id = payload.get("member_id").and_then(Value::as_str).unwrap_or("");
    let incoming_status = if payload.get("status").and_then(Value::as_str) == Some("revoked") {
        "revoked"
    } else {
        "active"
    };
    let incoming_applied_status = if payload.get("applied_status").and_then(Value::as_str) == Some("revoked") {
        "revoked"
    } else {
        "active"
    };
    let incoming_applied_ver = payload.get("applied_policy_version").and_then(Value::as_i64).unwrap_or(0);
    let updated_at = payload.get("updated_at").and_then(Value::as_str).unwrap_or(created_at);

    let existing: Option<(Option<i64>, String, String, i64)> = tx
        .query_row(
            "SELECT local_token_id, status, applied_status, applied_policy_version
             FROM center_agent_attachments WHERE attachment_id = ?1",
            [attachment_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let (local_tid, next_status, next_applied_status, next_applied_ver) = match existing {
        Some((ltid, ex_status, ex_applied_status, ex_ver)) => (
            ltid,
            if ex_status == "revoked" || incoming_status == "revoked" { "revoked" } else { "active" },
            if ex_applied_status == "revoked" || incoming_applied_status == "revoked" { "revoked" } else { "active" },
            ex_ver.max(incoming_applied_ver),
        ),
        None => (None, incoming_status, incoming_applied_status, incoming_applied_ver),
    };

    tx.execute(
        "INSERT INTO center_agent_attachments(
            attachment_id, agent_id, member_id, instance_id, center_name,
            local_token_id, token_name, client, via, status, applied_status,
            applied_policy_version, last_seen_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(attachment_id) DO UPDATE SET
            center_name = CASE WHEN excluded.center_name <> '' THEN excluded.center_name ELSE center_agent_attachments.center_name END,
            status = ?10,
            applied_status = ?11,
            applied_policy_version = ?12,
            last_seen_at = COALESCE(excluded.last_seen_at, center_agent_attachments.last_seen_at),
            updated_at = MAX(center_agent_attachments.updated_at, excluded.updated_at)",
        params![
            attachment_id,
            agent_id,
            member_id,
            payload.get("instance_id").and_then(Value::as_str).unwrap_or(""),
            payload.get("center_name").and_then(Value::as_str).unwrap_or(""),
            if member_id == local_member_id { local_tid } else { None },
            payload.get("token_name").and_then(Value::as_str).unwrap_or(""),
            payload.get("client").and_then(Value::as_str).unwrap_or(""),
            payload.get("via").and_then(Value::as_str).unwrap_or(""),
            next_status,
            next_applied_status,
            next_applied_ver,
            payload.get("last_seen_at").and_then(Value::as_str),
            updated_at,
        ],
    )?;

    if member_id == local_member_id {
        if let Some(tid) = local_tid {
            if let Some(agent) = read_agent_tx(tx, agent_id)? {
                let now_iso = to_iso(Utc::now());
                enforce_agent_policy_on_local_token_tx(tx, local_member_id, tid, &agent, next_status, &now_iso)?;
            } else if next_status == "revoked" {
                let _ = revoke_token_by_id_tx(tx, tid)?;
                tx.execute(
                    "UPDATE center_agent_attachments SET applied_status = 'revoked', updated_at = ?1 WHERE attachment_id = ?2",
                    params![to_iso(Utc::now()), attachment_id],
                )?;
            }
        }
    }
    Ok(())
}

pub fn get_group_agent(store: &Store, agent_id: &str) -> Result<Option<GroupAgentRecord>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            Ok(read_agent_tx(conn, agent_id)?)
        })
        .map_err(Into::into)
}

pub fn list_group_agents(
    store: &Store,
    local_instance_id: &str,
    local_center_name: &str,
) -> Result<Vec<(GroupAgentRecord, Vec<AgentAttachmentRecord>)>, CenterError> {
    let Some(group) = get_group(store)? else {
        return Ok(Vec::new());
    };
    let local_mid = group.local_member_id;
    store
        .with_conn_mut(|conn| {
            ensure_center_sync_schema(conn)?;
            if !store.read_only {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let _ = ensure_local_agent_registrations_tx(&tx, &local_mid, local_instance_id, local_center_name)?;
                tx.commit()?;
            }
            let mut stmt = conn.prepare(
                "SELECT agent_id, name, display_name, description, client, scopes_json,
                        allowed_sources_json, sync_policy_json, status, policy_version,
                        updated_at, updated_by_member_id
                 FROM center_group_agents
                 ORDER BY updated_at DESC, name ASC",
            )?;
            let agents: Vec<GroupAgentRecord> = stmt
                .query_map([], row_to_group_agent)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);

            let mut att_stmt = conn.prepare(
                "SELECT attachment_id, agent_id, member_id, instance_id, center_name,
                        local_token_id, token_name, client, via, status, applied_status,
                        applied_policy_version, last_seen_at, updated_at
                 FROM center_agent_attachments
                 ORDER BY updated_at ASC",
            )?;
            let mut att_map: BTreeMap<String, Vec<AgentAttachmentRecord>> = BTreeMap::new();
            for row in att_stmt.query_map([], row_to_attachment)? {
                let att = row?;
                att_map.entry(att.agent_id.clone()).or_default().push(att);
            }
            Ok(agents
                .into_iter()
                .map(|a| {
                    let atts = att_map.remove(&a.agent_id).unwrap_or_default();
                    (a, atts)
                })
                .collect())
        })
        .map_err(Into::into)
}

/// Attach a newly minted local token either to an existing group Agent (`requested_agent_id`)
/// or to a brand-new group Agent identity. No-op when not joined.
pub fn attach_local_token_to_agent(
    store: &Store,
    local_instance_id: &str,
    local_center_name: &str,
    local_token_id: i64,
    requested_agent_id: Option<&str>,
) -> Result<Option<(String, String)>, CenterError> {
    if store.read_only {
        return Ok(None);
    }
    let Some(group) = get_group(store)? else {
        return Ok(None);
    };
    let local_mid = group.local_member_id;
    let now_iso = to_iso(Utc::now());

    let mut out: Option<Result<Option<(String, String)>, CenterError>> = None;
    store.with_conn_mut(|conn| {
        ensure_center_sync_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let tok: Option<(String, String, String, String, String)> = tx
            .query_row(
                "SELECT name, scopes, COALESCE(client, ''), COALESCE(via, ''), COALESCE(display_name, '')
                 FROM tokens WHERE id = ?1",
                [local_token_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((token_name, scopes_raw, client, via, display_name)) = tok else {
            out = Some(Err(CenterError::NotFound));
            return Ok(());
        };
        let scopes = parse_scopes(&scopes_raw);
        if !is_agent_token_row(&scopes, &via) {
            out = Some(Ok(None));
            return Ok(());
        }

        let (agent_id, policy_ver) = if let Some(req_aid) = requested_agent_id.map(str::trim).filter(|s| !s.is_empty()) {
            let Some(agent) = read_agent_tx(&tx, req_aid)? else {
                out = Some(Err(CenterError::NotFound));
                return Ok(());
            };
            if agent.status == "revoked" {
                out = Some(Err(CenterError::InvalidInput("该 Agent 授权已解除，不能新增接入点".into())));
                return Ok(());
            }
            enforce_agent_policy_on_local_token_tx(&tx, &local_mid, local_token_id, &agent, "active", &now_iso)?;
            (agent.agent_id, agent.policy_version)
        } else {
            let sources_raw = read_kv_opt(&tx, &format!("{KV_TOKEN_SOURCES_PREFIX}{token_name}"))?;
            let policy_raw = read_kv_opt(&tx, &token_sync_policy_key(local_token_id))?;
            let aid = generate_uuid_v4();
            let scopes_json = serde_json::to_string(&scopes).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO center_group_agents(
                    agent_id, name, display_name, description, client, scopes_json,
                    allowed_sources_json, sync_policy_json, status, policy_version,
                    updated_at, updated_by_member_id
                 ) VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7, 'active', 1, ?8, ?9)",
                params![aid, token_name, display_name, client, scopes_json, sources_raw, policy_raw, now_iso, local_mid],
            )?;
            (aid, 1)
        };

        let attachment_id = generate_uuid_v4();
        tx.execute(
            "INSERT INTO center_agent_attachments(
                attachment_id, agent_id, member_id, instance_id, center_name,
                local_token_id, token_name, client, via, status, applied_status,
                applied_policy_version, last_seen_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', 'active', ?10, NULL, ?11)",
            params![
                attachment_id,
                agent_id,
                local_mid,
                local_instance_id,
                local_center_name,
                local_token_id,
                token_name,
                client,
                via,
                policy_ver,
                now_iso,
            ],
        )?;

        tx.commit()?;
        out = Some(Ok(Some((agent_id, attachment_id))));
        Ok(())
    })?;
    out.unwrap_or(Ok(None))
}

pub fn update_group_agent(
    store: &Store,
    agent_id: &str,
    patch: GroupAgentPatch,
) -> Result<GroupAgentRecord, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let Some(group) = get_group(store)? else {
        return Err(CenterError::InvalidInput("当前中心未加入记忆中心组网".into()));
    };
    let local_mid = group.local_member_id;
    let now_iso = to_iso(Utc::now());

    let mut out: Option<Result<GroupAgentRecord, CenterError>> = None;
    store.with_conn_mut(|conn| {
        ensure_center_sync_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut agent) = read_agent_tx(&tx, agent_id)? else {
            out = Some(Err(CenterError::NotFound));
            return Ok(());
        };
        if agent.status == "revoked" {
            if patch.status.as_deref() == Some("revoked") {
                out = Some(Ok(agent));
                return Ok(());
            }
            out = Some(Err(CenterError::InvalidInput("该 Agent 授权已解除，不能再修改".into())));
            return Ok(());
        }
        if let Some(dn) = patch.display_name {
            agent.display_name = dn.trim().to_string();
        }
        if let Some(desc) = patch.description {
            agent.description = desc.trim().to_string();
        }
        if let Some(sc) = patch.scopes {
            let cleaned: Vec<String> = sc.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            if cleaned.is_empty() || has_privileged_scope(&cleaned) {
                out = Some(Err(CenterError::InvalidInput("组内 Agent 权限无效（不支持 owner/admin）".into())));
                return Ok(());
            }
            agent.scopes = cleaned;
        }
        if let Some(src_opt) = patch.allowed_sources {
            agent.allowed_sources = normalize_allowed_sources(src_opt);
        }
        if !valid_grant(agent.scopes.iter().map(String::as_str), agent.allowed_sources.is_some()) {
            out = Some(Err(CenterError::InvalidInput("权限与来源范围组合无效".into())));
            return Ok(());
        }
        if let Some(sp_opt) = patch.sync_policy {
            agent.sync_policy = sp_opt;
        }
        if let Some(st) = patch.status {
            match st.as_str() {
                "active" | "paused" | "revoked" => agent.status = st,
                _ => {
                    out = Some(Err(CenterError::InvalidInput("无效的 Agent 状态".into())));
                    return Ok(());
                }
            }
        }
        agent.policy_version = agent.policy_version.saturating_add(1);
        agent.updated_at = now_iso.clone();
        agent.updated_by_member_id = local_mid.clone();

        let scopes_json = serde_json::to_string(&agent.scopes).unwrap_or_else(|_| "[]".into());
        let sources_json = agent.allowed_sources.as_ref().map(|v| serde_json::to_string(v).unwrap_or_else(|_| "[]".into()));
        let policy_json = agent.sync_policy.as_ref().map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into()));

        tx.execute(
            "UPDATE center_group_agents SET
                display_name = ?1, description = ?2, scopes_json = ?3,
                allowed_sources_json = ?4, sync_policy_json = ?5, status = ?6,
                policy_version = ?7, updated_at = ?8, updated_by_member_id = ?9
             WHERE agent_id = ?10",
            params![
                agent.display_name,
                agent.description,
                scopes_json,
                sources_json,
                policy_json,
                agent.status,
                agent.policy_version,
                agent.updated_at,
                agent.updated_by_member_id,
                agent.agent_id,
            ],
        )?;

        if agent.status == "revoked" {
            tx.execute(
                "UPDATE center_agent_attachments SET status = 'revoked', updated_at = ?1 WHERE agent_id = ?2 AND status <> 'revoked'",
                params![now_iso, agent.agent_id],
            )?;
        }

        enforce_agent_on_all_local_attachments_tx(&tx, &local_mid, &agent, &now_iso)?;
        tx.commit()?;
        out = Some(Ok(agent));
        Ok(())
    })?;
    out.unwrap_or(Err(CenterError::NotFound))
}

pub fn revoke_agent_attachment(
    store: &Store,
    agent_id: &str,
    attachment_id: &str,
) -> Result<AgentAttachmentRecord, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let Some(group) = get_group(store)? else {
        return Err(CenterError::InvalidInput("当前中心未加入记忆中心组网".into()));
    };
    let local_mid = group.local_member_id;
    let now_iso = to_iso(Utc::now());

    let mut out: Option<Result<AgentAttachmentRecord, CenterError>> = None;
    store.with_conn_mut(|conn| {
        ensure_center_sync_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let att: Option<AgentAttachmentRecord> = tx
            .query_row(
                "SELECT attachment_id, agent_id, member_id, instance_id, center_name,
                        local_token_id, token_name, client, via, status, applied_status,
                        applied_policy_version, last_seen_at, updated_at
                 FROM center_agent_attachments WHERE attachment_id = ?1 AND agent_id = ?2",
                params![attachment_id, agent_id],
                row_to_attachment,
            )
            .optional()?;
        let Some(mut att) = att else {
            out = Some(Err(CenterError::NotFound));
            return Ok(());
        };
        att.status = "revoked".into();
        att.updated_at = now_iso.clone();
        if att.member_id == local_mid {
            if let Some(tid) = att.local_token_id {
                let _ = revoke_token_by_id_tx(&tx, tid)?;
            }
            att.applied_status = "revoked".into();
        }
        tx.execute(
            "UPDATE center_agent_attachments
             SET status = 'revoked', applied_status = ?1, updated_at = ?2
             WHERE attachment_id = ?3",
            params![att.applied_status, now_iso, attachment_id],
        )?;
        tx.commit()?;
        out = Some(Ok(att));
        Ok(())
    })?;
    out.unwrap_or(Err(CenterError::NotFound))
}

/// Propagate an edit made via the legacy single-token `PATCH /api/admin/tokens/{id}` route
/// into the unified group Agent record when joined.
pub fn sync_local_token_edit_to_group(
    store: &Store,
    local_token_id: i64,
    sync_policy: Option<Value>,
) -> Result<(), CenterError> {
    if store.read_only {
        return Ok(());
    }
    let Some(group) = get_group(store)? else {
        return Ok(());
    };
    let local_mid = group.local_member_id;
    let found = store.with_conn_mut(|conn| {
        ensure_center_sync_schema(conn)?;
        let (inst, name) = read_local_meta(conn);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let _ = ensure_local_agent_registrations_tx(&tx, &local_mid, &inst, &name)?;
        let aid: Option<String> = tx
            .query_row(
                "SELECT agent_id FROM center_agent_attachments WHERE member_id = ?1 AND local_token_id = ?2 LIMIT 1",
                params![local_mid, local_token_id],
                |r| r.get(0),
            )
            .optional()?;
        let tok: Option<(String, String, String)> = tx
            .query_row(
                "SELECT name, scopes, COALESCE(display_name, '') FROM tokens WHERE id = ?1",
                [local_token_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let sources = if let Some((ref tname, _, _)) = tok {
            read_kv_opt(&tx, &format!("{KV_TOKEN_SOURCES_PREFIX}{tname}"))?
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        } else {
            None
        };
        tx.commit()?;
        Ok((aid, tok, sources))
    })?;
    let (Some(agent_id), Some((_, scopes_raw, display_name)), sources) = found else {
        return Ok(());
    };
    let scopes = parse_scopes(&scopes_raw);
    if has_privileged_scope(&scopes) {
        return Ok(());
    }
    let _ = update_group_agent(
        store,
        &agent_id,
        GroupAgentPatch {
            display_name: Some(display_name),
            scopes: Some(scopes),
            allowed_sources: Some(sources),
            sync_policy: sync_policy.map(Some),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Mark the local attachment revoked when a token is revoked via `POST /api/admin/tokens/revoke`.
pub fn sync_local_token_revoke_to_group(store: &Store, local_token_id: i64) -> Result<(), CenterError> {
    if store.read_only {
        return Ok(());
    }
    let Some(group) = get_group(store)? else {
        return Ok(());
    };
    let local_mid = group.local_member_id;
    let now_iso = to_iso(Utc::now());
    store
        .with_conn_mut(|conn| {
            ensure_center_sync_schema(conn)?;
            conn.execute(
                "UPDATE center_agent_attachments
                 SET status = 'revoked', applied_status = 'revoked', updated_at = ?1
                 WHERE member_id = ?2 AND local_token_id = ?3",
                params![now_iso, local_mid, local_token_id],
            )?;
            Ok(())
        })
        .map_err(Into::into)
}
