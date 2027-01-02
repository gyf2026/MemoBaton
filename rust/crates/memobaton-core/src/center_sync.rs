//! Multi-center Stage 1B (config sync, incremental sync, auto-merge) and Stage 1D
//! (3-node relay, member gossip/removal propagation, capability negotiation).
//!
//! Design boundaries (D1–D7):
//! - Zero raw audio/media bytes ever enter `center_sync_log` or normal exchange payloads.
//! - Synced `segments` are inserted with `audio_id = NULL` (never queued for ASR) plus a
//!   `center_remote_media_refs` pointer referencing the holding center.
//! - Tombstones always take precedence over upserts so returning offline peers never resurrect deletions.
//! - Plaintext LLM API keys never enter SQLite, `center_sync_log`, backups, or logs.
//! - Remote `localhost`/`127.0.0.1` LLM endpoints are never copied to other centers.
//! - Local config conflicts are backed up to `center_config_backups` before applying group values.

use crate::centers::{get_group, list_members, CenterError};
use crate::llm::{self, is_loopback_url, LlmConfig};
use crate::store::{to_iso, Store};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const DEFAULT_EXPORT_LIMIT: usize = 100;
pub const KV_CENTER_SHARE_LLM_CREDS: &str = "center.sync.share_llm_credentials";
pub const KV_CENTER_LLM_DISABLED: &str = "center.sync.llm_explicitly_disabled";

pub const ALL_SUPPORTED_KINDS: &[&str] = &[
    "project",
    "project_binding",
    "material",
    "todo",
    "fact",
    "fact_edit",
    "memory",
    "segment",
    "person",
    "glossary",
    "profile_fact",
    "config",
    "group_agent",
    "agent_attachment",
];

pub const CENTER_CAPABILITIES: &[&str] = &[
    "stage_1a_status",
    "stage_1b_sync",
    "stage_1d_relay",
    "stage_2_organize",
    "stage_3_media",
];

pub const CENTER_SYNC_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS center_sync_log (
    local_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    origin_member_id TEXT NOT NULL,
    origin_seq INTEGER NOT NULL,
    entity_kind TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    op TEXT NOT NULL CHECK (op IN ('upsert', 'delete')),
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(origin_member_id, origin_seq)
);
CREATE INDEX IF NOT EXISTS idx_center_sync_log_origin ON center_sync_log(origin_member_id, origin_seq);

CREATE TABLE IF NOT EXISTS center_sync_snapshots (
    entity_kind TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    PRIMARY KEY(entity_kind, entity_id)
);

CREATE TABLE IF NOT EXISTS center_origin_kind_watermarks (
    peer_member_id TEXT NOT NULL,
    origin_member_id TEXT NOT NULL,
    entity_kind TEXT NOT NULL,
    acked_origin_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(peer_member_id, origin_member_id, entity_kind)
);
CREATE INDEX IF NOT EXISTS idx_center_sync_log_origin_kind_seq
    ON center_sync_log(origin_member_id, entity_kind, origin_seq);

CREATE TABLE IF NOT EXISTS center_tombstones (
    entity_kind TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    origin_member_id TEXT NOT NULL,
    deleted_at TEXT NOT NULL,
    PRIMARY KEY(entity_kind, entity_id)
);

CREATE TABLE IF NOT EXISTS center_entity_map (
    entity_kind TEXT NOT NULL,
    remote_key TEXT NOT NULL,
    local_int_id INTEGER NOT NULL,
    PRIMARY KEY(entity_kind, remote_key)
);
CREATE INDEX IF NOT EXISTS idx_center_entity_map_local
    ON center_entity_map(entity_kind, local_int_id);

CREATE TABLE IF NOT EXISTS center_remote_media_refs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    origin_member_id TEXT NOT NULL,
    remote_recording_id TEXT NOT NULL,
    remote_audio_id INTEGER,
    remote_segment_id INTEGER,
    local_segment_id INTEGER,
    local_audio_id INTEGER,
    holder_member_id TEXT NOT NULL,
    source_name TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL DEFAULT '',
    duration_s REAL NOT NULL DEFAULT 0.0,
    sha256 TEXT NOT NULL DEFAULT '',
    UNIQUE(origin_member_id, remote_recording_id, remote_segment_id)
);
CREATE INDEX IF NOT EXISTS idx_center_media_refs_local_seg ON center_remote_media_refs(local_segment_id);
CREATE INDEX IF NOT EXISTS idx_center_media_refs_local_audio ON center_remote_media_refs(local_audio_id);

CREATE TABLE IF NOT EXISTS center_config_backups (
    key TEXT PRIMARY KEY,
    backup_json TEXT NOT NULL,
    saved_at TEXT NOT NULL
);
"#;

pub fn ensure_center_sync_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(CENTER_SYNC_SCHEMA_SQL)?;
    conn.execute_batch(crate::center_agents::CENTER_AGENTS_SCHEMA_SQL)
}

pub fn clear_center_sync_tables(conn: &Connection) -> rusqlite::Result<()> {
    for tbl in [
        "center_sync_log",
        "center_sync_snapshots",
        "center_origin_watermarks",
        "center_origin_kind_watermarks",
        "center_tombstones",
        "center_entity_map",
        "center_remote_media_refs",
        "center_config_backups",
        "center_group_agents",
        "center_agent_attachments",
    ] {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
                [tbl],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            conn.execute(&format!("DELETE FROM {tbl}"), [])?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SyncChangeItem {
    pub origin_member_id: String,
    pub origin_seq: i64,
    pub entity_kind: String,
    pub entity_id: String,
    pub op: String,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemberGossip {
    pub member_id: String,
    pub instance_id: String,
    pub display_name: String,
    pub pub_key: String,
    pub status: String,
    pub member_version: i64,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default)]
    pub removed_at: Option<String>,
}

/// Carried ONLY inside the AEAD-encrypted `ExchangePayload`. Never written to SQLite sync log or backups.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SharedLlmSecret {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct CaptureStatusSnapshot {
    #[serde(default)]
    pub capture_host_connected: bool,
    pub capturing: bool,
    pub paused_intake: bool,
    pub pending_upload: u64,
    pub pending_asr: u64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApplySyncStats {
    pub applied: usize,
    pub skipped_tombstone: usize,
    pub skipped_duplicate: usize,
    pub backed_up_configs: usize,
    pub acked_origin_kinds: BTreeMap<String, i64>,
}

/// Returns `(total_business_scans, total_memories_visited)` for verifying idle poll behavior.
pub fn snapshot_scan_stats(store: &Store) -> (usize, usize) {
    (
        store
            .center_snapshot_scans
            .load(std::sync::atomic::Ordering::Relaxed),
        store
            .center_snapshot_memory_visits
            .load(std::sync::atomic::Ordering::Relaxed),
    )
}

pub fn kind_wm_key(origin_member_id: &str, entity_kind: &str) -> String {
    format!("{origin_member_id}|{entity_kind}")
}

pub fn parse_kind_wm_key(key: &str) -> Option<(&str, &str)> {
    let (origin, kind) = key.split_once('|')?;
    if origin.is_empty() || kind.is_empty() {
        return None;
    }
    Some((origin, kind))
}

fn db_change_marker(conn: &Connection) -> rusqlite::Result<(u64, i64)> {
    let data_ver: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
    Ok((conn.total_changes(), data_ver))
}

fn is_llm_disabled_locally(store: &Store) -> bool {
    if store
        .get_kv(KV_CENTER_LLM_DISABLED)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true")
    {
        return true;
    }
    matches!(llm::read_model_setting(store), Ok(llm::ModelSetting::Disabled))
}

fn canonical_memory_payload(tx: &Connection, local_id: i64) -> rusqlite::Result<Option<Value>> {
    tx.query_row(
        "SELECT s.name, s.kind, m.created_at, m.kind, m.text, m.covers_from, m.covers_to,
                m.confidence, m.title, m.details, m.edited_at, m.edited_by
         FROM memories m JOIN sources s ON s.id = m.source_id
         WHERE m.id = ?1",
        [local_id],
        |r| {
            let src_name: String = r.get(0)?;
            let src_kind: String = r.get(1)?;
            Ok(json!({
                "source": if src_name.trim().is_empty() { "synced" } else { src_name.trim() },
                "source_kind": match src_kind.as_str() {
                    "device" | "mic" | "file" | "agent" | "system" => src_kind,
                    _ => "device".to_string(),
                },
                "created_at": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "text": r.get::<_, String>(4)?,
                "covers_from": r.get::<_, Option<String>>(5)?,
                "covers_to": r.get::<_, Option<String>>(6)?,
                "confidence": r.get::<_, Option<f64>>(7)?,
                "title": r.get::<_, Option<String>>(8)?,
                "details": r.get::<_, Option<String>>(9)?,
                "edited_at": r.get::<_, Option<String>>(10)?,
                "edited_by": r.get::<_, Option<String>>(11)?,
            }))
        },
    )
    .optional()
}

fn canonical_segment_payload(
    tx: &Connection,
    local_mid: &str,
    local_id: i64,
) -> rusqlite::Result<Option<Value>> {
    let remote_ref: Option<(String, Option<i64>, String, Option<i64>, f64)> = if table_exists(tx, "center_remote_media_refs")? {
        tx.query_row(
            "SELECT holder_member_id, remote_audio_id, remote_recording_id, remote_segment_id, duration_s
             FROM center_remote_media_refs
             WHERE local_segment_id = ?1
             LIMIT 1",
            [local_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?
    } else {
        None
    };

    tx.query_row(
        "SELECT s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                seg.language, seg.text, seg.speaker, seg.speaker_label, seg.speaker_confirmed, seg.heard_by,
                a.duration_s
         FROM segments seg
         JOIN sources s ON s.id = seg.source_id
         LEFT JOIN audio a ON a.id = seg.audio_id
         WHERE seg.id = ?1",
        [local_id],
        |r| {
            let src_name: String = r.get(0)?;
            let src_kind: String = r.get(1)?;
            let audio_id: Option<i64> = r.get(2)?;
            let duration_s: Option<f64> = r.get(11)?;
            let (holder, remote_audio_id, remote_recording_id, remote_segment_id, eff_duration_s) =
                if let Some((h, raid, rrid, rsid, dur)) = &remote_ref {
                    (h.clone(), *raid, Some(rrid.clone()), rsid.unwrap_or(local_id), *dur)
                } else {
                    (
                        local_mid.to_string(),
                        audio_id,
                        audio_id.map(|id| format!("{local_mid}:audio:{id}")),
                        local_id,
                        duration_s.unwrap_or(0.0),
                    )
                };
            Ok(json!({
                "source": if src_name.trim().is_empty() { "synced" } else { src_name.trim() },
                "source_kind": match src_kind.as_str() {
                    "device" | "mic" | "file" | "agent" | "system" => src_kind,
                    _ => "device".to_string(),
                },
                "holder_member_id": holder,
                "remote_audio_id": remote_audio_id,
                "remote_recording_id": remote_recording_id,
                "remote_segment_id": remote_segment_id,
                "duration_s": eff_duration_s,
                "started_at": r.get::<_, String>(3)?,
                "ended_at": r.get::<_, String>(4)?,
                "language": r.get::<_, Option<String>>(5)?,
                "text": r.get::<_, String>(6)?,
                "speaker": r.get::<_, Option<String>>(7)?,
                "speaker_label": r.get::<_, Option<String>>(8)?,
                "speaker_confirmed": r.get::<_, i64>(9)?,
                "heard_by": r.get::<_, Option<String>>(10)?,
            }))
        },
    )
    .optional()
}

fn hash_str(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn ensure_source_id(tx: &Connection, name: &str, kind: &str) -> rusqlite::Result<i64> {
    let clean_name = if name.trim().is_empty() { "synced" } else { name.trim() };
    let clean_kind = match kind {
        "device" | "mic" | "file" | "agent" | "system" => kind,
        _ => "device",
    };
    tx.execute(
        "INSERT OR IGNORE INTO sources(name, kind) VALUES (?1, ?2)",
        params![clean_name, clean_kind],
    )?;
    tx.query_row("SELECT id FROM sources WHERE name = ?1", [clean_name], |r| r.get(0))
}

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
            [name],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

fn next_local_origin_seq(tx: &Connection, local_member_id: &str) -> rusqlite::Result<i64> {
    let max_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(origin_seq), 0) FROM center_sync_log WHERE origin_member_id = ?1",
        [local_member_id],
        |r| r.get(0),
    )?;
    Ok(max_seq + 1)
}

fn append_local_snapshot_if_changed(
    tx: &Connection,
    local_member_id: &str,
    entity_kind: &str,
    entity_id: &str,
    payload: &Value,
    now_iso: &str,
) -> rusqlite::Result<bool> {
    // Respect tombstones so deleted rows aren't re-emitted.
    let tomb: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM center_tombstones WHERE entity_kind = ?1 AND entity_id = ?2",
            params![entity_kind, entity_id],
            |r| r.get(0),
        )
        .optional()?;
    if tomb.is_some() {
        return Ok(false);
    }
    let payload_str = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    let digest = hash_str(&payload_str);
    let prev: Option<String> = tx
        .query_row(
            "SELECT content_sha256 FROM center_sync_snapshots WHERE entity_kind = ?1 AND entity_id = ?2",
            params![entity_kind, entity_id],
            |r| r.get(0),
        )
        .optional()?;
    if prev.as_deref() == Some(digest.as_str()) {
        return Ok(false);
    }
    let seq = next_local_origin_seq(tx, local_member_id)?;
    tx.execute(
        "INSERT INTO center_sync_log(origin_member_id, origin_seq, entity_kind, entity_id, op, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, 'upsert', ?5, ?6)",
        params![local_member_id, seq, entity_kind, entity_id, payload_str, now_iso],
    )?;
    tx.execute(
        "INSERT INTO center_sync_snapshots(entity_kind, entity_id, content_sha256)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(entity_kind, entity_id) DO UPDATE SET content_sha256 = excluded.content_sha256",
        params![entity_kind, entity_id, digest],
    )?;
    Ok(true)
}

/// Record a tombstone inside an existing business write transaction.
/// No-op for single-center installs (zero overhead). Scrubs prior `upsert` bodies in-place
/// so newly joining peers never receive deleted plaintext while preserving monotonic `origin_seq`.
pub(crate) fn record_tombstone_tx(
    tx: &Connection,
    entity_kind: &str,
    entity_id: &str,
) -> rusqlite::Result<bool> {
    if !table_exists(tx, "center_group")?
        || !table_exists(tx, "center_tombstones")?
        || !table_exists(tx, "center_sync_log")?
    {
        return Ok(false);
    }
    let Some(local_mid) = tx
        .query_row("SELECT local_member_id FROM center_group WHERE id = 1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    else {
        return Ok(false);
    };
    let now_iso = to_iso(Utc::now());
    tx.execute(
        "INSERT INTO center_tombstones(entity_kind, entity_id, origin_member_id, deleted_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(entity_kind, entity_id) DO UPDATE SET
            origin_member_id = excluded.origin_member_id,
            deleted_at = excluded.deleted_at",
        params![entity_kind, entity_id, local_mid, now_iso],
    )?;
    // Scrub prior upsert payloads in-place so deleted text is gone and origin_seq never shrinks.
    tx.execute(
        "UPDATE center_sync_log SET op = 'delete', payload_json = '{}'
         WHERE entity_kind = ?1 AND entity_id = ?2 AND op = 'upsert'",
        params![entity_kind, entity_id],
    )?;
    let seq = next_local_origin_seq(tx, &local_mid)?;
    tx.execute(
        "INSERT INTO center_sync_log(origin_member_id, origin_seq, entity_kind, entity_id, op, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, 'delete', '{}', ?5)",
        params![local_mid, seq, entity_kind, entity_id, now_iso],
    )?;
    if table_exists(tx, "center_sync_snapshots")? {
        tx.execute(
            "DELETE FROM center_sync_snapshots WHERE entity_kind = ?1 AND entity_id = ?2",
            params![entity_kind, entity_id],
        )?;
    }
    tx.execute(
        "UPDATE center_group SET state_seq = state_seq + 1, last_state_summary = ?1, updated_at = ?2 WHERE id = 1",
        params![format!("delete:{entity_kind}"), now_iso],
    )?;
    Ok(true)
}

/// Record a tombstone for an integer-keyed entity (`memory` or `segment`) inside a transaction
/// and clean up its `center_entity_map` (and `center_remote_media_refs` for segments).
/// Never fabricates a predictable local-ID tombstone for rows that were never synced out,
/// preventing SQLite rowid reuse from blocking future new records.
pub(crate) fn record_int_entity_tombstone_tx(
    tx: &Connection,
    entity_kind: &str,
    local_int_id: i64,
) -> rusqlite::Result<bool> {
    if !table_exists(tx, "center_group")? {
        return Ok(false);
    }
    let has_group: Option<i64> = tx
        .query_row("SELECT 1 FROM center_group WHERE id = 1", [], |r| r.get(0))
        .optional()?;
    if has_group.is_none() {
        return Ok(false);
    }
    let mapped_key: Option<String> = if table_exists(tx, "center_entity_map")? {
        tx.query_row(
            "SELECT remote_key FROM center_entity_map WHERE entity_kind = ?1 AND local_int_id = ?2 LIMIT 1",
            params![entity_kind, local_int_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let recorded = if let Some(ref entity_id) = mapped_key {
        record_tombstone_tx(tx, entity_kind, entity_id)?
    } else {
        false
    };
    if table_exists(tx, "center_entity_map")? {
        tx.execute(
            "DELETE FROM center_entity_map WHERE entity_kind = ?1 AND local_int_id = ?2",
            params![entity_kind, local_int_id],
        )?;
    }
    if entity_kind == "segment" && table_exists(tx, "center_remote_media_refs")? {
        tx.execute(
            "DELETE FROM center_remote_media_refs WHERE local_segment_id = ?1",
            [local_int_id],
        )?;
    }
    Ok(recorded)
}

/// Explicitly record a tombstone for a deleted entity (empty payload, never leaks deleted text).
pub fn record_local_tombstone(
    store: &Store,
    entity_kind: &str,
    entity_id: &str,
) -> Result<bool, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    if get_group(store)?.is_none() {
        return Ok(false);
    }
    store
        .with_conn_mut(|conn| {
            ensure_center_sync_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let ok = record_tombstone_tx(&tx, entity_kind, entity_id)?;
            tx.commit()?;
            Ok(ok)
        })
        .map_err(Into::into)
}

/// Idempotently snapshot all local shareable entities into `center_sync_log`.
/// Only records new/modified entities since last snapshot (O(delta)). Never includes raw media bytes or API keys.
pub fn snapshot_local_state_into_log(store: &Store) -> Result<usize, CenterError> {
    if store.read_only {
        return Ok(0);
    }
    let Some(group) = get_group(store)? else {
        return Ok(0);
    };
    let local_mid = group.local_member_id;
    let now_iso = to_iso(Utc::now());

    let count = store.with_conn_mut(|conn| {
        ensure_center_sync_schema(conn)?;
        let cur_marker = db_change_marker(conn)?;
        if *store.center_snapshot_marker.lock().unwrap() == Some(cur_marker) {
            return Ok(0);
        }
        store
            .center_snapshot_scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut emitted = 0usize;

        // 1. Projects
        if table_exists(&tx, "projects")? {
            let mut stmt = tx.prepare(
                "SELECT id, display_name, status, manual_notes, manual_override, created_at, updated_at FROM projects",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let val = json!({
                        "id": id,
                        "display_name": r.get::<_, String>(1)?,
                        "status": r.get::<_, String>(2)?,
                        "manual_notes": r.get::<_, String>(3)?,
                        "manual_override": r.get::<_, i64>(4)?,
                        "created_at": r.get::<_, String>(5)?,
                        "updated_at": r.get::<_, String>(6)?,
                    });
                    Ok((id, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "project", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 2. Project bindings
        if table_exists(&tx, "project_bindings")? {
            let mut stmt = tx.prepare(
                "SELECT project_id, kind, value, normalized, device_id, confirmed, created_at FROM project_bindings",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let pid: String = r.get(0)?;
                    let kind: String = r.get(1)?;
                    let value: String = r.get(2)?;
                    let normalized: String = r.get(3)?;
                    let device_id: String = r.get(4)?;
                    let key = format!("{pid}|{kind}|{normalized}|{device_id}");
                    let val = json!({
                        "project_id": pid,
                        "kind": kind,
                        "value": value,
                        "normalized": normalized,
                        "device_id": device_id,
                        "confirmed": r.get::<_, i64>(5)?,
                        "created_at": r.get::<_, String>(6)?,
                    });
                    Ok((key, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "project_binding", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 3. Agent materials
        if table_exists(&tx, "agent_materials")? {
            let mut stmt = tx.prepare(
                "SELECT id, scope, source, description, session_id, message_id, turn, occurred_at, received_at FROM agent_materials",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let val = json!({
                        "id": id,
                        "scope": r.get::<_, String>(1)?,
                        "source": r.get::<_, String>(2)?,
                        "description": r.get::<_, Option<String>>(3)?,
                        "session_id": r.get::<_, String>(4)?,
                        "message_id": r.get::<_, Option<String>>(5)?,
                        "turn": r.get::<_, Option<String>>(6)?,
                        "occurred_at": r.get::<_, Option<String>>(7)?,
                        "received_at": r.get::<_, String>(8)?,
                    });
                    Ok((id, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "material", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 4. Agent todos (all versions preserved)
        if table_exists(&tx, "agent_todos")? {
            let mut stmt = tx.prepare(
                "SELECT id, version, scope, source, material_id, item FROM agent_todos",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let ver: i64 = r.get(1)?;
                    let key = format!("{id}#{ver}");
                    let val = json!({
                        "id": id,
                        "version": ver,
                        "scope": r.get::<_, String>(2)?,
                        "source": r.get::<_, String>(3)?,
                        "material_id": r.get::<_, Option<String>>(4)?,
                        "item": r.get::<_, String>(5)?,
                    });
                    Ok((key, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "todo", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 5. Agent facts & fact edits (corrections)
        if table_exists(&tx, "agent_facts")? {
            let mut stmt = tx.prepare(
                "SELECT id, material_id, type, topic_key, condition_key, statement, event_at FROM agent_facts",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let val = json!({
                        "id": id,
                        "material_id": r.get::<_, String>(1)?,
                        "type": r.get::<_, String>(2)?,
                        "topic_key": r.get::<_, String>(3)?,
                        "condition_key": r.get::<_, String>(4)?,
                        "statement": r.get::<_, String>(5)?,
                        "event_at": r.get::<_, Option<String>>(6)?,
                    });
                    Ok((id, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "fact", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }
        if table_exists(&tx, "agent_fact_edits")? {
            let mut stmt = tx.prepare(
                "SELECT fact_id, version, actor, at, reason, statement, state FROM agent_fact_edits",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let fid: String = r.get(0)?;
                    let ver: i64 = r.get(1)?;
                    let key = format!("{fid}#{ver}");
                    let val = json!({
                        "fact_id": fid,
                        "version": ver,
                        "actor": r.get::<_, String>(2)?,
                        "at": r.get::<_, String>(3)?,
                        "reason": r.get::<_, String>(4)?,
                        "statement": r.get::<_, String>(5)?,
                        "state": r.get::<_, String>(6)?,
                    });
                    Ok((key, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "fact_edit", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 6. Memories (non-reusable UUID sync identity stored in center_entity_map; edits on imported rows sync back)
        if table_exists(&tx, "memories")? {
            let mut stmt = tx.prepare(
                "SELECT m.id, em.remote_key
                 FROM memories m
                 LEFT JOIN center_entity_map em
                   ON em.entity_kind = 'memory' AND em.local_int_id = m.id
                 ORDER BY m.id ASC",
            )?;
            let rows: Vec<(i64, Option<String>)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            store
                .center_snapshot_memory_visits
                .fetch_add(rows.len(), std::sync::atomic::Ordering::Relaxed);
            for (local_id, existing_key) in rows {
                let mapped_key = match existing_key {
                    Some(k) => k,
                    None => {
                        let k = format!("{local_mid}:mem:{}", crate::store::generate_uuid_v4());
                        tx.execute(
                            "INSERT INTO center_entity_map(entity_kind, remote_key, local_int_id)
                             VALUES ('memory', ?1, ?2)",
                            params![k, local_id],
                        )?;
                        k
                    }
                };
                if let Some(val) = canonical_memory_payload(&tx, local_id)? {
                    if append_local_snapshot_if_changed(&tx, &local_mid, "memory", &mapped_key, &val, &now_iso)? {
                        emitted += 1;
                    }
                }
            }
        }

        // 7. Transcript segments (non-reusable UUID sync identity; metadata ref only, 0 bytes of raw WAV)
        if table_exists(&tx, "segments")? {
            let mut stmt = tx.prepare(
                "SELECT seg.id, em.remote_key
                 FROM segments seg
                 LEFT JOIN center_entity_map em
                   ON em.entity_kind = 'segment' AND em.local_int_id = seg.id
                 ORDER BY seg.id ASC",
            )?;
            let rows: Vec<(i64, Option<String>)> = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (local_id, existing_key) in rows {
                let mapped_key = match existing_key {
                    Some(k) => k,
                    None => {
                        let k = format!("{local_mid}:seg:{}", crate::store::generate_uuid_v4());
                        tx.execute(
                            "INSERT INTO center_entity_map(entity_kind, remote_key, local_int_id)
                             VALUES ('segment', ?1, ?2)",
                            params![k, local_id],
                        )?;
                        k
                    }
                };
                if let Some(val) = canonical_segment_payload(&tx, &local_mid, local_id)? {
                    if append_local_snapshot_if_changed(&tx, &local_mid, "segment", &mapped_key, &val, &now_iso)? {
                        emitted += 1;
                    }
                }
            }
        }

        // 8. People notes, glossary, profile facts
        if table_exists(&tx, "people_notes")? {
            let mut stmt = tx.prepare("SELECT name, aliases_json, note, confirmed, updated_at FROM people_notes")?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let name: String = r.get(0)?;
                    let val = json!({
                        "name": name,
                        "aliases_json": r.get::<_, String>(1)?,
                        "note": r.get::<_, String>(2)?,
                        "confirmed": r.get::<_, i64>(3)?,
                        "updated_at": r.get::<_, String>(4)?,
                    });
                    Ok((name, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "person", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }
        if table_exists(&tx, "glossary_terms")? {
            let mut stmt = tx.prepare("SELECT term, aliases_json, note, updated_at FROM glossary_terms")?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let term: String = r.get(0)?;
                    let val = json!({
                        "term": term,
                        "aliases_json": r.get::<_, String>(1)?,
                        "note": r.get::<_, String>(2)?,
                        "updated_at": r.get::<_, String>(3)?,
                    });
                    Ok((term, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "glossary", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }
        if table_exists(&tx, "user_profile_facts")? {
            let mut stmt = tx.prepare(
                "SELECT source, source_label, category, fact_key, statement, confirmed, created_at, updated_at FROM user_profile_facts",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let src: String = r.get(0)?;
                    let cat: String = r.get(2)?;
                    let fk: String = r.get(3)?;
                    let key = format!("{src}|{cat}|{fk}");
                    let val = json!({
                        "source": src,
                        "source_label": r.get::<_, String>(1)?,
                        "category": cat,
                        "fact_key": fk,
                        "statement": r.get::<_, String>(4)?,
                        "confirmed": r.get::<_, i64>(5)?,
                        "created_at": r.get::<_, String>(6)?,
                        "updated_at": r.get::<_, String>(7)?,
                    });
                    Ok((key, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "profile_fact", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 9. Shareable config (rules only — LLM credentials travel strictly via encrypted opt-in `SharedLlmSecret`)
        if let Some((rules_raw, rules_updated_at)) = tx
            .query_row(
                "SELECT value, updated_at FROM app_kv WHERE key = ?1",
                [crate::rules::KV_RULES_CONFIG],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if let Ok(rules_val) = serde_json::from_str::<Value>(&rules_raw) {
                let payload = json!({
                    "key": crate::rules::KV_RULES_CONFIG,
                    "value": rules_val,
                    "updated_at": rules_updated_at,
                });
                if append_local_snapshot_if_changed(&tx, &local_mid, "config", crate::rules::KV_RULES_CONFIG, &payload, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        // 10. Unified group Agents & attachments (zero raw tokens/secrets ever enter sync log).
        let local_inst = tx
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?1",
                [crate::store::KV_INSTANCE_ID],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_default();
        let local_hub_name = tx
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?1",
                [crate::center_agents::KV_HUB_NAME],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "MemoBaton".to_string());
        let _ = crate::center_agents::ensure_local_agent_registrations_tx(
            &tx,
            &local_mid,
            &local_inst,
            &local_hub_name,
        )?;
        if table_exists(&tx, "center_group_agents")? {
            let mut stmt = tx.prepare(
                "SELECT agent_id, name, display_name, description, client, scopes_json,
                        allowed_sources_json, sync_policy_json, status, policy_version,
                        updated_at, updated_by_member_id
                 FROM center_group_agents",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let scopes_raw: String = r.get(5)?;
                    let sources_raw: Option<String> = r.get(6)?;
                    let policy_raw: Option<String> = r.get(7)?;
                    let scopes: Vec<String> = serde_json::from_str(&scopes_raw).unwrap_or_default();
                    let allowed_sources: Option<Vec<String>> =
                        sources_raw.as_deref().and_then(|s| serde_json::from_str(s).ok());
                    let sync_policy: Option<Value> =
                        policy_raw.as_deref().and_then(|s| serde_json::from_str(s).ok());
                    let val = json!({
                        "agent_id": id,
                        "name": r.get::<_, String>(1)?,
                        "display_name": r.get::<_, String>(2)?,
                        "description": r.get::<_, String>(3)?,
                        "client": r.get::<_, String>(4)?,
                        "scopes": scopes,
                        "allowed_sources": allowed_sources,
                        "sync_policy": sync_policy,
                        "status": r.get::<_, String>(8)?,
                        "policy_version": r.get::<_, i64>(9)?,
                        "updated_at": r.get::<_, String>(10)?,
                        "updated_by_member_id": r.get::<_, String>(11)?,
                    });
                    Ok((id, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "group_agent", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }
        if table_exists(&tx, "center_agent_attachments")? {
            let mut stmt = tx.prepare(
                "SELECT attachment_id, agent_id, member_id, instance_id, center_name,
                        token_name, client, via, status, applied_status,
                        applied_policy_version, last_seen_at, updated_at
                 FROM center_agent_attachments",
            )?;
            let rows: Vec<(String, Value)> = stmt
                .query_map([], |r| {
                    let id: String = r.get(0)?;
                    let val = json!({
                        "attachment_id": id,
                        "agent_id": r.get::<_, String>(1)?,
                        "member_id": r.get::<_, String>(2)?,
                        "instance_id": r.get::<_, String>(3)?,
                        "center_name": r.get::<_, String>(4)?,
                        "token_name": r.get::<_, String>(5)?,
                        "client": r.get::<_, String>(6)?,
                        "via": r.get::<_, String>(7)?,
                        "status": r.get::<_, String>(8)?,
                        "applied_status": r.get::<_, String>(9)?,
                        "applied_policy_version": r.get::<_, i64>(10)?,
                        "last_seen_at": r.get::<_, Option<String>>(11)?,
                        "updated_at": r.get::<_, String>(12)?,
                    });
                    Ok((id, val))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, val) in rows {
                if append_local_snapshot_if_changed(&tx, &local_mid, "agent_attachment", &id, &val, &now_iso)? {
                    emitted += 1;
                }
            }
        }

        if emitted > 0 {
            tx.execute(
                "UPDATE center_group SET state_seq = state_seq + 1, last_state_summary = ?1, updated_at = ?2 WHERE id = 1",
                params![format!("snapshot:{emitted}"), now_iso],
            )?;
        }
        tx.commit()?;
        let after_marker = db_change_marker(conn)?;
        *store.center_snapshot_marker.lock().unwrap() = Some(after_marker);
        Ok(emitted)
    })?;

    Ok(count)
}

/// Returns pending outgoing change count for a given peer (filtered by peer's supported kinds when known).
pub fn pending_count_for_peer_kinds(
    store: &Store,
    peer_member_id: &str,
    supported_kinds: Option<&[String]>,
) -> Result<usize, CenterError> {
    let allowed_kinds: Option<Vec<String>> = supported_kinds.map(|list| {
        list.iter()
            .filter(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            .cloned()
            .collect()
    });
    if matches!(allowed_kinds.as_deref(), Some([])) {
        return Ok(0);
    }
    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            let mut sql_params: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(peer_member_id.to_string())];
            let kind_clause = if let Some(ref kinds) = allowed_kinds {
                let mut placeholders = Vec::with_capacity(kinds.len());
                for k in kinds {
                    sql_params.push(rusqlite::types::Value::Text(k.clone()));
                    placeholders.push(format!("?{}", sql_params.len()));
                }
                format!(" AND l.entity_kind IN ({})", placeholders.join(", "))
            } else {
                String::new()
            };
            let sql = format!(
                "SELECT COUNT(*) FROM center_sync_log l
                 LEFT JOIN center_origin_kind_watermarks w
                   ON w.peer_member_id = ?1
                  AND w.origin_member_id = l.origin_member_id
                  AND w.entity_kind = l.entity_kind
                 WHERE l.origin_member_id <> ?1
                   AND l.origin_seq > COALESCE(w.acked_origin_seq, 0){kind_clause}"
            );
            let count: i64 =
                conn.query_row(&sql, rusqlite::params_from_iter(sql_params), |r| r.get(0))?;
            Ok(count.max(0) as usize)
        })
        .map_err(Into::into)
}

/// Returns pending outgoing change count for a given peer (for honest UI status).
pub fn pending_count_for_peer(store: &Store, peer_member_id: &str) -> Result<usize, CenterError> {
    pending_count_for_peer_kinds(store, peer_member_id, None)
}

/// Returns current local watermarks keyed by `"{origin_member_id}|{entity_kind}"`.
pub fn local_origin_kind_watermarks(store: &Store) -> Result<BTreeMap<String, i64>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            let mut stmt = conn.prepare(
                "SELECT origin_member_id, entity_kind, MAX(origin_seq)
                 FROM center_sync_log
                 GROUP BY origin_member_id, entity_kind",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    let origin: String = r.get(0)?;
                    let kind: String = r.get(1)?;
                    let seq: i64 = r.get(2)?;
                    Ok((kind_wm_key(&origin, &kind), seq))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows.into_iter().collect())
        })
        .map_err(Into::into)
}

/// Record peer-acknowledged `(origin_member_id, entity_kind)` watermarks.
/// Returns the number of watermark entries strictly advanced (0 on idle no-op).
pub fn record_peer_kind_watermarks(
    store: &Store,
    peer_member_id: &str,
    acked_origin_kinds: &BTreeMap<String, i64>,
) -> Result<usize, CenterError> {
    if acked_origin_kinds.is_empty() {
        return Ok(0);
    }
    store
        .with_conn_mut_preserving_snapshot_marker(|conn| {
            ensure_center_sync_schema(conn)?;
            let tx = conn.transaction()?;
            let mut advanced = 0usize;
            for (k, seq) in acked_origin_kinds {
                let Some((origin, kind)) = parse_kind_wm_key(k) else {
                    continue;
                };
                if *seq <= 0 {
                    continue;
                }
                let prev: i64 = tx
                    .query_row(
                        "SELECT acked_origin_seq FROM center_origin_kind_watermarks
                         WHERE peer_member_id = ?1 AND origin_member_id = ?2 AND entity_kind = ?3",
                        params![peer_member_id, origin, kind],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0);
                if *seq <= prev {
                    continue;
                }
                tx.execute(
                    "INSERT INTO center_origin_kind_watermarks(peer_member_id, origin_member_id, entity_kind, acked_origin_seq)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(peer_member_id, origin_member_id, entity_kind) DO UPDATE SET
                        acked_origin_seq = MAX(acked_origin_seq, excluded.acked_origin_seq)",
                    params![peer_member_id, origin, kind, seq],
                )?;
                advanced += 1;
            }
            if advanced > 0 {
                tx.commit()?;
            }
            Ok(advanced)
        })
        .map_err(Into::into)
}

/// Export up to `limit` changes for `peer_member_id`, strictly ordered by
/// `(origin_member_id, origin_seq)` with SQL-side watermark filtering so cross-batch
/// exports and rolling-upgrade `supported_kinds` filtering never skip records.
pub fn export_changes_for_peer(
    store: &Store,
    peer_member_id: &str,
    peer_kind_watermarks: &BTreeMap<String, i64>,
    supported_kinds: Option<&[String]>,
    limit: usize,
) -> Result<(Vec<SyncChangeItem>, bool), CenterError> {
    let lim = limit.clamp(1, 200);
    if !peer_kind_watermarks.is_empty() {
        let _ = record_peer_kind_watermarks(store, peer_member_id, peer_kind_watermarks)?;
    }
    let allowed_kinds: Option<Vec<String>> = supported_kinds.map(|list| {
        list.iter()
            .filter(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            .cloned()
            .collect()
    });
    if matches!(allowed_kinds.as_deref(), Some([])) {
        return Ok((Vec::new(), false));
    }

    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            let mut sql_params: Vec<rusqlite::types::Value> =
                vec![rusqlite::types::Value::Text(peer_member_id.to_string())];
            let kind_clause = if let Some(ref kinds) = allowed_kinds {
                let mut placeholders = Vec::with_capacity(kinds.len());
                for k in kinds {
                    sql_params.push(rusqlite::types::Value::Text(k.clone()));
                    placeholders.push(format!("?{}", sql_params.len()));
                }
                format!(" AND l.entity_kind IN ({})", placeholders.join(", "))
            } else {
                String::new()
            };
            let fetch_limit = (lim + 1) as i64;
            sql_params.push(rusqlite::types::Value::Integer(fetch_limit));
            let lim_placeholder = sql_params.len();
            let sql = format!(
                "SELECT l.origin_member_id, l.origin_seq, l.entity_kind, l.entity_id, l.op, l.payload_json, l.created_at
                 FROM center_sync_log l
                 LEFT JOIN center_origin_kind_watermarks w
                   ON w.peer_member_id = ?1
                  AND w.origin_member_id = l.origin_member_id
                  AND w.entity_kind = l.entity_kind
                 WHERE l.origin_member_id <> ?1
                   AND l.origin_seq > COALESCE(w.acked_origin_seq, 0){kind_clause}
                 ORDER BY l.origin_member_id ASC, l.origin_seq ASC
                 LIMIT ?{lim_placeholder}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut out = stmt
                .query_map(rusqlite::params_from_iter(sql_params), |r| {
                    let payload_raw: String = r.get(5)?;
                    Ok(SyncChangeItem {
                        origin_member_id: r.get(0)?,
                        origin_seq: r.get(1)?,
                        entity_kind: r.get(2)?,
                        entity_id: r.get(3)?,
                        op: r.get(4)?,
                        payload: serde_json::from_str(&payload_raw).unwrap_or(Value::Null),
                        created_at: r.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let has_more = out.len() > lim;
            if has_more {
                out.truncate(lim);
            }
            Ok((out, has_more))
        })
        .map_err(Into::into)
}

fn apply_delete_tx(tx: &Connection, item: &SyncChangeItem) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO center_tombstones(entity_kind, entity_id, origin_member_id, deleted_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(entity_kind, entity_id) DO UPDATE SET origin_member_id = excluded.origin_member_id, deleted_at = excluded.deleted_at",
        params![item.entity_kind, item.entity_id, item.origin_member_id, item.created_at],
    )?;
    // Scrub prior upsert payloads in-place so relaying to newly joined peers never leaks deleted bodies.
    tx.execute(
        "UPDATE center_sync_log SET op = 'delete', payload_json = '{}'
         WHERE entity_kind = ?1 AND entity_id = ?2 AND op = 'upsert'",
        params![item.entity_kind, item.entity_id],
    )?;
    tx.execute(
        "DELETE FROM center_sync_snapshots WHERE entity_kind = ?1 AND entity_id = ?2",
        params![item.entity_kind, item.entity_id],
    )?;
    match item.entity_kind.as_str() {
        "project" => {
            tx.execute("DELETE FROM projects WHERE id = ?1", [&item.entity_id])?;
        }
        "material" => {
            tx.execute("UPDATE agent_todos SET material_id = NULL WHERE material_id = ?1", [&item.entity_id])?;
            tx.execute("DELETE FROM agent_fact_edits WHERE fact_id IN (SELECT id FROM agent_facts WHERE material_id = ?1)", [&item.entity_id])?;
            tx.execute("DELETE FROM agent_facts WHERE material_id = ?1", [&item.entity_id])?;
            tx.execute("DELETE FROM agent_materials WHERE id = ?1", [&item.entity_id])?;
        }
        "memory" => {
            if let Some(lid) = tx
                .query_row(
                    "SELECT local_int_id FROM center_entity_map WHERE entity_kind = 'memory' AND remote_key = ?1",
                    [&item.entity_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            {
                tx.execute("DELETE FROM memories WHERE id = ?1", [lid])?;
                tx.execute(
                    "DELETE FROM center_entity_map WHERE entity_kind = 'memory' AND remote_key = ?1",
                    [&item.entity_id],
                )?;
            }
        }
        "segment" => {
            if let Some(lid) = tx
                .query_row(
                    "SELECT local_int_id FROM center_entity_map WHERE entity_kind = 'segment' AND remote_key = ?1",
                    [&item.entity_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
            {
                tx.execute("DELETE FROM segments WHERE id = ?1", [lid])?;
                tx.execute("DELETE FROM center_remote_media_refs WHERE local_segment_id = ?1", [lid])?;
                tx.execute(
                    "DELETE FROM center_entity_map WHERE entity_kind = 'segment' AND remote_key = ?1",
                    [&item.entity_id],
                )?;
            }
        }
        "person" => {
            tx.execute("DELETE FROM people_notes WHERE name = ?1", [&item.entity_id])?;
        }
        "glossary" => {
            tx.execute("DELETE FROM glossary_terms WHERE term = ?1", [&item.entity_id])?;
        }
        "profile_fact" => {
            let mut parts = item.entity_id.splitn(3, '|');
            if let (Some(src), Some(cat), Some(fk)) = (parts.next(), parts.next(), parts.next()) {
                tx.execute(
                    "DELETE FROM user_profile_facts WHERE source = ?1 AND category = ?2 AND fact_key = ?3",
                    params![src, cat, fk],
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn apply_upsert_tx(
    tx: &Connection,
    local_mid: &str,
    item: &SyncChangeItem,
    backed_up: &mut usize,
) -> rusqlite::Result<Option<i64>> {
    let mut local_int_id: Option<i64> = None;
    let p = &item.payload;
    let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("");
    let opt_s = |k: &str| p.get(k).and_then(Value::as_str);
    let i64_or = |k: &str, d: i64| p.get(k).and_then(Value::as_i64).unwrap_or(d);

    match item.entity_kind.as_str() {
        "project" if table_exists(tx, "projects")? => {
            tx.execute(
                "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                    display_name = CASE WHEN excluded.updated_at >= projects.updated_at THEN excluded.display_name ELSE projects.display_name END,
                    status = CASE WHEN excluded.updated_at >= projects.updated_at THEN excluded.status ELSE projects.status END,
                    manual_notes = CASE WHEN excluded.manual_notes <> '' AND excluded.updated_at >= projects.updated_at THEN excluded.manual_notes ELSE projects.manual_notes END,
                    manual_override = MAX(projects.manual_override, excluded.manual_override),
                    updated_at = MAX(projects.updated_at, excluded.updated_at)",
                params![
                    s("id"),
                    s("display_name"),
                    s("status"),
                    s("manual_notes"),
                    i64_or("manual_override", 0),
                    s("created_at"),
                    s("updated_at"),
                ],
            )?;
        }
        "project_binding" if table_exists(tx, "project_bindings")? => {
            tx.execute(
                "INSERT OR IGNORE INTO project_bindings(project_id, kind, value, normalized, device_id, confirmed, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    s("project_id"),
                    s("kind"),
                    s("value"),
                    s("normalized"),
                    s("device_id"),
                    i64_or("confirmed", 0),
                    s("created_at"),
                ],
            )?;
        }
        "material" if table_exists(tx, "agent_materials")? => {
            tx.execute(
                "INSERT OR IGNORE INTO agent_materials(id, scope, source, description, session_id, message_id, turn, occurred_at, received_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    s("id"),
                    s("scope"),
                    s("source"),
                    opt_s("description"),
                    s("session_id"),
                    opt_s("message_id"),
                    opt_s("turn"),
                    opt_s("occurred_at"),
                    s("received_at"),
                ],
            )?;
        }
        "todo" if table_exists(tx, "agent_todos")? => {
            // Avoid FK failure when the referenced material was deleted by a tombstone or not yet delivered.
            let mat_id = opt_s("material_id").filter(|mid| {
                tx.query_row("SELECT 1 FROM agent_materials WHERE id = ?1", [mid], |_| Ok(()))
                    .optional()
                    .ok()
                    .flatten()
                    .is_some()
            });
            tx.execute(
                "INSERT OR IGNORE INTO agent_todos(id, version, scope, source, material_id, item)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    s("id"),
                    i64_or("version", 1),
                    s("scope"),
                    s("source"),
                    mat_id,
                    s("item"),
                ],
            )?;
        }
        "fact" if table_exists(tx, "agent_facts")? => {
            let mat_exists = tx
                .query_row("SELECT 1 FROM agent_materials WHERE id = ?1", [s("material_id")], |_| Ok(()))
                .optional()?
                .is_some();
            if !mat_exists {
                return Ok(None);
            }
            tx.execute(
                "INSERT OR IGNORE INTO agent_facts(id, material_id, type, topic_key, condition_key, statement, event_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    s("id"),
                    s("material_id"),
                    s("type"),
                    s("topic_key"),
                    s("condition_key"),
                    s("statement"),
                    opt_s("event_at"),
                ],
            )?;
        }
        "fact_edit" if table_exists(tx, "agent_fact_edits")? => {
            let fact_exists = tx
                .query_row("SELECT 1 FROM agent_facts WHERE id = ?1", [s("fact_id")], |_| Ok(()))
                .optional()?
                .is_some();
            if !fact_exists {
                return Ok(None);
            }
            tx.execute(
                "INSERT OR IGNORE INTO agent_fact_edits(fact_id, version, actor, at, reason, statement, state)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    s("fact_id"),
                    i64_or("version", 1),
                    s("actor"),
                    s("at"),
                    s("reason"),
                    s("statement"),
                    s("state"),
                ],
            )?;
        }
        "memory" if table_exists(tx, "memories")? => {
            let source_id = ensure_source_id(tx, s("source"), s("source_kind"))?;
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT local_int_id FROM center_entity_map WHERE entity_kind = 'memory' AND remote_key = ?1",
                    [&item.entity_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(lid) = existing {
                let incoming_edited = opt_s("edited_at").unwrap_or("");
                let (cur_created_at, cur_text, cur_edited): (String, String, Option<String>) = tx
                    .query_row(
                        "SELECT created_at, text, edited_at FROM memories WHERE id = ?1",
                        [lid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                    .unwrap_or_default();
                let cur_edited_s = cur_edited.as_deref().unwrap_or("");
                let apply_incoming = if incoming_edited != cur_edited_s {
                    incoming_edited > cur_edited_s
                } else {
                    (s("created_at"), s("text")) < (cur_created_at.as_str(), cur_text.as_str())
                };
                if apply_incoming {
                    tx.execute(
                        "UPDATE memories SET created_at = ?1, text = ?2, title = ?3, details = ?4, edited_at = ?5, edited_by = ?6 WHERE id = ?7",
                        params![
                            s("created_at"),
                            s("text"),
                            opt_s("title"),
                            opt_s("details"),
                            opt_s("edited_at"),
                            opt_s("edited_by"),
                            lid
                        ],
                    )?;
                }
                local_int_id = Some(lid);
            } else {
                tx.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, covers_from, covers_to, confidence, title, details, edited_at, edited_by)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        source_id,
                        s("created_at"),
                        s("kind"),
                        s("text"),
                        opt_s("covers_from"),
                        opt_s("covers_to"),
                        p.get("confidence").and_then(Value::as_f64),
                        opt_s("title"),
                        opt_s("details"),
                        opt_s("edited_at"),
                        opt_s("edited_by"),
                    ],
                )?;
                let lid = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO center_entity_map(entity_kind, remote_key, local_int_id) VALUES ('memory', ?1, ?2)",
                    params![item.entity_id, lid],
                )?;
                local_int_id = Some(lid);
            }
        }
        "segment" if table_exists(tx, "segments")? => {
            // Synced transcript segments NEVER attach a local audio_id or enter audio_transcription_queue!
            let source_id = ensure_source_id(tx, s("source"), s("source_kind"))?;
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT local_int_id FROM center_entity_map WHERE entity_kind = 'segment' AND remote_key = ?1",
                    [&item.entity_id],
                    |r| r.get(0),
                )
                .optional()?;
            let incoming_confirmed = i64_or("speaker_confirmed", 0);
            let local_seg_id = if let Some(lid) = existing {
                let cur_confirmed: i64 = tx
                    .query_row("SELECT speaker_confirmed FROM segments WHERE id = ?1", [lid], |r| r.get(0))
                    .optional()?
                    .unwrap_or(0);
                // Allow updating speaker when incoming confirmation is >= local (human re-corrections sync back).
                if incoming_confirmed >= cur_confirmed {
                    tx.execute(
                        "UPDATE segments SET text = ?1, speaker = ?2, speaker_label = ?3, speaker_confirmed = MAX(speaker_confirmed, ?4) WHERE id = ?5",
                        params![
                            s("text"),
                            opt_s("speaker"),
                            opt_s("speaker_label"),
                            incoming_confirmed,
                            lid
                        ],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE segments SET text = ?1 WHERE id = ?2",
                        params![s("text"), lid],
                    )?;
                }
                lid
            } else {
                tx.execute(
                    "INSERT INTO segments(source_id, audio_id, started_at, ended_at, language, text, speaker, speaker_label, speaker_confirmed, heard_by)
                     VALUES (?1, NULL, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        source_id,
                        s("started_at"),
                        s("ended_at"),
                        opt_s("language"),
                        s("text"),
                        opt_s("speaker"),
                        opt_s("speaker_label"),
                        incoming_confirmed,
                        opt_s("heard_by"),
                    ],
                )?;
                let lid = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO center_entity_map(entity_kind, remote_key, local_int_id) VALUES ('segment', ?1, ?2)",
                    params![item.entity_id, lid],
                )?;
                lid
            };
            local_int_id = Some(local_seg_id);
            if let Some(rec_id) = opt_s("remote_recording_id") {
                let holder = opt_s("holder_member_id").unwrap_or(&item.origin_member_id);
                // Guard against creating a self-pointing remote media ref when edits bounce back to the holder.
                if holder != local_mid {
                    let remote_audio_id = p.get("remote_audio_id").and_then(Value::as_i64);
                    let remote_seg_id = p.get("remote_segment_id").and_then(Value::as_i64);
                    tx.execute(
                        "INSERT INTO center_remote_media_refs(
                            origin_member_id, remote_recording_id, remote_audio_id, remote_segment_id,
                            local_segment_id, local_audio_id, holder_member_id, source_name, started_at, duration_s
                         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9)
                         ON CONFLICT(origin_member_id, remote_recording_id, remote_segment_id) DO UPDATE SET
                            local_segment_id = excluded.local_segment_id",
                        params![
                            item.origin_member_id,
                            rec_id,
                            remote_audio_id,
                            remote_seg_id,
                            local_seg_id,
                            holder,
                            s("source"),
                            s("started_at"),
                            p.get("duration_s").and_then(Value::as_f64).unwrap_or(0.0),
                        ],
                    )?;
                }
            }
        }
        "person" if table_exists(tx, "people_notes")? => {
            tx.execute(
                "INSERT INTO people_notes(name, aliases_json, note, confirmed, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(name) DO UPDATE SET
                    aliases_json = CASE WHEN excluded.updated_at >= people_notes.updated_at THEN excluded.aliases_json ELSE people_notes.aliases_json END,
                    note = CASE WHEN excluded.updated_at >= people_notes.updated_at THEN excluded.note ELSE people_notes.note END,
                    confirmed = MAX(people_notes.confirmed, excluded.confirmed),
                    updated_at = MAX(people_notes.updated_at, excluded.updated_at)",
                params![
                    s("name"),
                    s("aliases_json"),
                    s("note"),
                    i64_or("confirmed", 1),
                    s("updated_at"),
                ],
            )?;
        }
        "glossary" if table_exists(tx, "glossary_terms")? => {
            tx.execute(
                "INSERT INTO glossary_terms(term, aliases_json, note, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(term) DO UPDATE SET
                    aliases_json = CASE WHEN excluded.updated_at >= glossary_terms.updated_at THEN excluded.aliases_json ELSE glossary_terms.aliases_json END,
                    note = CASE WHEN excluded.updated_at >= glossary_terms.updated_at THEN excluded.note ELSE glossary_terms.note END,
                    updated_at = MAX(glossary_terms.updated_at, excluded.updated_at)",
                params![s("term"), s("aliases_json"), s("note"), s("updated_at")],
            )?;
        }
        "profile_fact" if table_exists(tx, "user_profile_facts")? => {
            tx.execute(
                "INSERT INTO user_profile_facts(source, source_label, category, fact_key, statement, confirmed, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(source, category, fact_key) DO UPDATE SET
                    statement = CASE WHEN excluded.confirmed >= user_profile_facts.confirmed AND excluded.updated_at >= user_profile_facts.updated_at THEN excluded.statement ELSE user_profile_facts.statement END,
                    confirmed = MAX(user_profile_facts.confirmed, excluded.confirmed),
                    updated_at = MAX(user_profile_facts.updated_at, excluded.updated_at)",
                params![
                    s("source"),
                    s("source_label"),
                    s("category"),
                    s("fact_key"),
                    s("statement"),
                    i64_or("confirmed", 0),
                    s("created_at"),
                    s("updated_at"),
                ],
            )?;
        }
        "config" => {
            let key = s("key");
            // Never overwrite `llm.config` through plain config metadata sync: it would wipe
            // local `secret_ref` or silently enable outbound cloud calls without receiver opt-in.
            // Encrypted LLM credential sharing goes exclusively through `apply_shared_llm_secret`.
            if key == crate::rules::KV_RULES_CONFIG {
                let existing: Option<(String, String)> = tx
                    .query_row("SELECT value, updated_at FROM app_kv WHERE key = ?1", [key], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?;
                let incoming_at = opt_s("updated_at").unwrap_or(&item.created_at);
                let new_val = serde_json::to_string(p.get("value").unwrap_or(&Value::Null))
                    .unwrap_or_else(|_| "{}".into());
                if let Some((ref old_val, ref old_at)) = existing {
                    if incoming_at < old_at.as_str() {
                        return Ok(None);
                    }
                    if old_val != &new_val {
                        tx.execute(
                            "INSERT OR IGNORE INTO center_config_backups(key, backup_json, saved_at) VALUES (?1, ?2, ?3)",
                            params![key, old_val, incoming_at],
                        )?;
                        *backed_up += 1;
                    }
                }
                tx.execute(
                    "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![key, new_val, incoming_at],
                )?;
            }
        }
        "group_agent" => {
            crate::center_agents::apply_synced_group_agent_tx(tx, local_mid, p, &item.created_at)?;
        }
        "agent_attachment" => {
            crate::center_agents::apply_synced_agent_attachment_tx(tx, local_mid, p, &item.created_at)?;
        }
        _ => {}
    }
    Ok(local_int_id)
}

/// Apply incoming batch inside a single `BEGIN IMMEDIATE` transaction.
/// Deletes run FIRST within the batch and tombstones block resurrection. Accepted items are
/// stored in `center_sync_log` with their original `(origin_member_id, origin_seq)` for relay.
/// Items whose `entity_kind` is not in `local_supported_kinds` are ignored without advancing ack.
pub fn apply_incoming_changes(
    store: &Store,
    changes: &[SyncChangeItem],
) -> Result<ApplySyncStats, CenterError> {
    if store.read_only || changes.is_empty() {
        return Ok(ApplySyncStats::default());
    }
    let Some(group) = get_group(store)? else {
        return Ok(ApplySyncStats::default());
    };
    let local_mid = group.local_member_id;
    let supported: BTreeSet<String> = crate::centers::local_supported_kinds(store)
        .into_iter()
        .collect();

    let mut ordered: Vec<&SyncChangeItem> = changes.iter().collect();
    // Apply deletes first, then group agent permission/revocation updates, then other upserts.
    ordered.sort_by_key(|c| {
        let prio = if c.op == "delete" {
            0
        } else if matches!(c.entity_kind.as_str(), "group_agent" | "agent_attachment") {
            1
        } else {
            2
        };
        (prio, c.origin_seq)
    });

    let mut touched_group_agent = false;
    let stats = store
        .with_conn_mut_preserving_snapshot_marker(|conn| {
            ensure_center_sync_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut stats = ApplySyncStats::default();

            for item in ordered {
                if item.origin_member_id == local_mid {
                    continue;
                }
                if !supported.contains(item.entity_kind.as_str()) {
                    // Do not persist or acknowledge unsupported kinds so rolling upgrades catch up cleanly.
                    continue;
                }
                let kind_key = kind_wm_key(&item.origin_member_id, &item.entity_kind);
                let kind_entry = stats.acked_origin_kinds.entry(kind_key).or_insert(0);
                if item.origin_seq > *kind_entry {
                    *kind_entry = item.origin_seq;
                }

                let inserted = tx.execute(
                    "INSERT OR IGNORE INTO center_sync_log(origin_member_id, origin_seq, entity_kind, entity_id, op, payload_json, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        item.origin_member_id,
                        item.origin_seq,
                        item.entity_kind,
                        item.entity_id,
                        item.op,
                        if item.op == "delete" {
                            "{}".to_string()
                        } else {
                            serde_json::to_string(&item.payload).unwrap_or_else(|_| "{}".into())
                        },
                        item.created_at,
                    ],
                )?;
                if inserted == 0 {
                    stats.skipped_duplicate += 1;
                    continue;
                }

                if item.op == "delete" {
                    apply_delete_tx(&tx, item)?;
                    stats.applied += 1;
                } else {
                    let tomb: Option<i64> = tx
                        .query_row(
                            "SELECT 1 FROM center_tombstones WHERE entity_kind = ?1 AND entity_id = ?2",
                            params![item.entity_kind, item.entity_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if tomb.is_some() {
                        // Also scrub any incoming upsert payload blocked by a tombstone.
                        tx.execute(
                            "UPDATE center_sync_log SET op = 'delete', payload_json = '{}'
                             WHERE origin_member_id = ?1 AND origin_seq = ?2",
                            params![item.origin_member_id, item.origin_seq],
                        )?;
                        stats.skipped_tombstone += 1;
                        continue;
                    }
                    let applied_local_id =
                        apply_upsert_tx(&tx, &local_mid, item, &mut stats.backed_up_configs)?;
                    let canonical_snap = match (item.entity_kind.as_str(), applied_local_id) {
                        ("memory", Some(lid)) => canonical_memory_payload(&tx, lid)?,
                        ("segment", Some(lid)) => canonical_segment_payload(&tx, &local_mid, lid)?,
                        _ => None,
                    };
                    let snap_str = match canonical_snap {
                        Some(val) => serde_json::to_string(&val).unwrap_or_else(|_| "{}".into()),
                        None => serde_json::to_string(&item.payload).unwrap_or_else(|_| "{}".into()),
                    };
                    tx.execute(
                        "INSERT INTO center_sync_snapshots(entity_kind, entity_id, content_sha256)
                         VALUES (?1, ?2, ?3)
                         ON CONFLICT(entity_kind, entity_id) DO UPDATE SET content_sha256 = excluded.content_sha256",
                        params![item.entity_kind, item.entity_id, hash_str(&snap_str)],
                    )?;
                    if matches!(item.entity_kind.as_str(), "group_agent" | "agent_attachment") {
                        touched_group_agent = true;
                    }
                    stats.applied += 1;
                }
            }
            tx.commit()?;
            Ok(stats)
        })
        .map_err(CenterError::from)?;
    if touched_group_agent {
        *store.center_snapshot_marker.lock().unwrap() = None;
    }
    Ok(stats)
}

/// Build member gossip list so Stage 1D removal propagates across A↔B↔C.
pub fn build_member_gossip(store: &Store) -> Result<Vec<MemberGossip>, CenterError> {
    Ok(list_members(store)?
        .into_iter()
        .map(|m| MemberGossip {
            member_id: m.member_id,
            instance_id: m.instance_id,
            display_name: m.display_name,
            pub_key: m.pub_key,
            status: m.status,
            member_version: m.member_version,
            addresses: m.addresses,
            removed_at: m.removed_at,
        })
        .collect())
}

/// Apply incoming member gossip. Removals unconditionally win over stale active records.
pub fn apply_member_gossip(store: &Store, gossip: &[MemberGossip]) -> Result<(), CenterError> {
    for g in gossip {
        if g.status == "removed" {
            let _ = crate::centers::remove_member(store, &g.member_id);
        }
    }
    Ok(())
}

/// Load non-loopback shareable LLM secret if user explicitly opted into sharing credentials.
pub fn load_shareable_llm_secret(store: &Store) -> Option<SharedLlmSecret> {
    let share_enabled = store
        .get_kv(KV_CENTER_SHARE_LLM_CREDS)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    if !share_enabled || is_llm_disabled_locally(store) {
        return None;
    }
    let cfg = match llm::read_model_setting(store) {
        Ok(llm::ModelSetting::Saved(c)) => c,
        _ => return None,
    };
    let url = cfg.effective_base_url();
    if !cfg.is_configured() || cfg.api_key.trim().is_empty() || is_loopback_url(&url) {
        return None;
    }
    Some(SharedLlmSecret {
        provider: cfg.provider,
        base_url: url,
        model: cfg.model,
        api_key: cfg.api_key,
    })
}

/// Save received encrypted LLM secret into `.secrets/` via existing `llm::save_llm_config`.
/// Never writes plaintext API keys to SQLite, refuses loopback URLs, respects explicit disable
/// (both center flag and `ModelSetting::Disabled`), and requires explicit receiver opt-in before
/// enabling outbound cloud calls or overwriting an existing config.
pub fn apply_shared_llm_secret(store: &Store, secret: &SharedLlmSecret) -> Result<bool, CenterError> {
    if is_llm_disabled_locally(store)
        || is_loopback_url(&secret.base_url)
        || secret.api_key.trim().is_empty()
    {
        return Ok(false);
    }
    let receiver_opt_in = store
        .get_kv(KV_CENTER_SHARE_LLM_CREDS)
        .ok()
        .flatten()
        .is_some_and(|v| v == "true");
    if !receiver_opt_in {
        return Ok(false);
    }
    let cfg = LlmConfig {
        provider: secret.provider.clone(),
        base_url: secret.base_url.clone(),
        model: secret.model.clone(),
        api_key: secret.api_key.clone(),
        consent: true,
    };
    if cfg.validate().is_err() {
        return Ok(false);
    }
    match llm::read_model_setting(store)? {
        llm::ModelSetting::Disabled => Ok(false),
        llm::ModelSetting::Saved(existing) => {
            if existing.provider == cfg.provider
                && existing.effective_base_url() == cfg.effective_base_url()
                && existing.model == cfg.model
                && existing.api_key == cfg.api_key
                && existing.consent == cfg.consent
            {
                return Ok(false);
            }
            let now_iso = to_iso(Utc::now());
            let (keep_prev_secret, backup_exists_secret) = store.with_conn_mut(|conn| {
                ensure_center_sync_schema(conn)?;
                if let Some(old_val) = conn
                    .query_row(
                        "SELECT value FROM app_kv WHERE key = ?1",
                        [crate::store::KV_LLM_CONFIG],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                {
                    if !old_val.trim().is_empty() {
                        conn.execute(
                            "INSERT OR IGNORE INTO center_config_backups(key, backup_json, saved_at) VALUES (?1, ?2, ?3)",
                            params![crate::store::KV_LLM_CONFIG, old_val, now_iso],
                        )?;
                    }
                    let backup_sid = conn
                        .query_row(
                            "SELECT backup_json FROM center_config_backups WHERE key = ?1",
                            [crate::store::KV_LLM_CONFIG],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()?
                        .and_then(|s| llm::extract_secret_id(&s));
                    let cur_sid = llm::extract_secret_id(&old_val);
                    let keep = cur_sid.is_some() && cur_sid == backup_sid;
                    return Ok((keep, backup_sid));
                }
                Ok((false, None))
            })?;
            // Only keep the previous `.secrets/` file when it is still referenced by the pre-merge backup.
            // Intermediate replaced credentials are cleaned up automatically by `save_llm_config`.
            let _ = backup_exists_secret;
            if keep_prev_secret {
                llm::save_llm_config_preserving_previous_secret(store, &cfg)?;
            } else {
                llm::save_llm_config(store, Some(&cfg))?;
            }
            Ok(true)
        }
        llm::ModelSetting::Unset => {
            llm::save_llm_config(store, Some(&cfg))?;
            Ok(true)
        }
    }
}

pub fn restore_config_backup(store: &Store, key: Option<&str>) -> Result<Vec<String>, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let now_iso = to_iso(Utc::now());
    let (restored, prev_active_llm_secret, restored_llm_secret) = store
        .with_conn_mut(|conn| {
            ensure_center_sync_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let rows: Vec<(String, String)> = if let Some(k) = key {
                tx.query_row(
                    "SELECT key, backup_json FROM center_config_backups WHERE key = ?1",
                    [k],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .into_iter()
                .collect()
            } else {
                let mut stmt = tx.prepare("SELECT key, backup_json FROM center_config_backups")?;
                let collected = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            };
            let mut restored = Vec::new();
            let mut prev_active_llm_secret = None;
            let mut restored_llm_secret = None;
            for (k, val) in rows {
                if k == crate::store::KV_LLM_CONFIG {
                    let cur_raw: Option<String> = tx
                        .query_row(
                            "SELECT value FROM app_kv WHERE key = ?1",
                            [crate::store::KV_LLM_CONFIG],
                            |r| r.get(0),
                        )
                        .optional()?;
                    prev_active_llm_secret = cur_raw.as_deref().and_then(llm::extract_secret_id);
                    restored_llm_secret = llm::extract_secret_id(&val);
                }
                tx.execute(
                    "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![k, val, now_iso],
                )?;
                if k == crate::store::KV_LLM_CONFIG {
                    // Automatically opt out of LLM credential sharing when the user explicitly restores
                    // their local model config so the next sync round will not overwrite it again.
                    tx.execute(
                        "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, 'false', ?2)
                         ON CONFLICT(key) DO UPDATE SET value = 'false', updated_at = excluded.updated_at",
                        params![KV_CENTER_SHARE_LLM_CREDS, now_iso],
                    )?;
                }
                tx.execute("DELETE FROM center_config_backups WHERE key = ?1", [&k])?;
                restored.push(k);
            }
            tx.commit()?;
            Ok((restored, prev_active_llm_secret, restored_llm_secret))
        })?;
    if let Some(old_sid) = prev_active_llm_secret {
        if restored_llm_secret.as_deref() != Some(old_sid.as_str()) {
            // Only remove the replaced credential file after confirming the restored config reads cleanly.
            if matches!(llm::read_model_setting(store), Ok(llm::ModelSetting::Saved(_))) {
                let _ = llm::remove_secret_by_id(store, &old_sid);
            }
        }
    }
    Ok(restored)
}

pub fn list_config_backups(store: &Store) -> Result<Vec<String>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            let mut stmt = conn.prepare("SELECT key FROM center_config_backups ORDER BY key ASC")?;
            let keys = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(keys)
        })
        .map_err(Into::into)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteMediaRef {
    pub origin_member_id: String,
    pub remote_recording_id: String,
    pub remote_audio_id: Option<i64>,
    pub remote_segment_id: Option<i64>,
    pub local_segment_id: Option<i64>,
    pub holder_member_id: String,
    pub source_name: String,
    pub started_at: String,
    pub duration_s: f64,
}

pub fn lookup_remote_media_for_segment(
    store: &Store,
    local_segment_id: i64,
) -> Result<Option<RemoteMediaRef>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            Ok(conn
                .query_row(
                    "SELECT origin_member_id, remote_recording_id, remote_audio_id, remote_segment_id,
                            local_segment_id, holder_member_id, source_name, started_at, duration_s
                     FROM center_remote_media_refs
                     WHERE local_segment_id = ?1 LIMIT 1",
                    [local_segment_id],
                    |r| {
                        Ok(RemoteMediaRef {
                            origin_member_id: r.get(0)?,
                            remote_recording_id: r.get(1)?,
                            remote_audio_id: r.get(2)?,
                            remote_segment_id: r.get(3)?,
                            local_segment_id: r.get(4)?,
                            holder_member_id: r.get(5)?,
                            source_name: r.get(6)?,
                            started_at: r.get(7)?,
                            duration_s: r.get(8)?,
                        })
                    },
                )
                .optional()?)
        })
        .map_err(Into::into)
}

/// Bind newly organized memories to deterministic batch-derived sync IDs so
/// offline split-brain runs converge cleanly to a single memory per slot on reconnect.
/// No-op when not joined to a center group.
pub fn bind_batch_memory_sync_ids(
    store: &Store,
    batch_key: &str,
    local_memory_ids: &[i64],
) -> Result<(), CenterError> {
    if local_memory_ids.is_empty() || crate::centers::get_group(store)?.is_none() {
        return Ok(());
    }
    store
        .with_conn_mut(|conn| {
            ensure_center_sync_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (idx, &mem_id) in local_memory_ids.iter().enumerate() {
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT remote_key FROM center_entity_map
                         WHERE entity_kind = 'memory' AND local_int_id = ?1 LIMIT 1",
                        [mem_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if existing.is_none() {
                    let key = format!("org:voice:{batch_key}:{idx}");
                    tx.execute(
                        "INSERT OR IGNORE INTO center_entity_map(entity_kind, remote_key, local_int_id)
                         VALUES ('memory', ?1, ?2)",
                        params![key, mem_id],
                    )?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .map_err(CenterError::from)
}

/// Resolve or allocate group-stable sync IDs for local integer entity IDs.
/// Returns empty vec when not joined so standalone centers never touch `center_entity_map`.
pub fn ensure_sync_ids_for_local_entities(
    store: &Store,
    entity_kind: &str,
    local_ids: &[i64],
) -> Result<Vec<String>, CenterError> {
    if local_ids.is_empty() {
        return Ok(Vec::new());
    }
    let Some(group) = crate::centers::get_group(store)? else {
        return Ok(Vec::new());
    };
    let local_mid = group.local_member_id;
    let prefix = match entity_kind {
        "memory" => "mem",
        "segment" => "seg",
        other => other,
    };
    store
        .with_conn_mut(|conn| {
            ensure_center_sync_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut out = Vec::with_capacity(local_ids.len());
            for &local_id in local_ids {
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT remote_key FROM center_entity_map
                         WHERE entity_kind = ?1 AND local_int_id = ?2 LIMIT 1",
                        params![entity_kind, local_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let key = match existing {
                    Some(k) => k,
                    None => {
                        let k = format!("{local_mid}:{prefix}:{}", crate::store::generate_uuid_v4());
                        tx.execute(
                            "INSERT INTO center_entity_map(entity_kind, remote_key, local_int_id)
                             VALUES (?1, ?2, ?3)",
                            params![entity_kind, k, local_id],
                        )?;
                        k
                    }
                };
                out.push(key);
            }
            tx.commit()?;
            Ok(out)
        })
        .map_err(Into::into)
}

/// Look up holder member IDs for local segments backed by remote media references.
pub fn remote_media_holder_map(
    store: &Store,
    local_segment_ids: &[i64],
) -> Result<std::collections::HashMap<i64, String>, CenterError> {
    let mut map = std::collections::HashMap::new();
    if local_segment_ids.is_empty() {
        return Ok(map);
    }
    store
        .with_conn(|conn| {
            if !table_exists(conn, "center_remote_media_refs")? {
                return Ok(());
            }
            for &seg_id in local_segment_ids {
                if let Some(holder) = conn
                    .query_row(
                        "SELECT holder_member_id FROM center_remote_media_refs
                         WHERE local_segment_id = ?1 AND remote_audio_id IS NOT NULL LIMIT 1",
                        [seg_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                {
                    map.insert(seg_id, holder);
                }
            }
            Ok(())
        })
        .map_err(CenterError::from)?;
    Ok(map)
}

pub fn list_remote_media_refs(store: &Store) -> Result<Vec<RemoteMediaRef>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_center_sync_schema(conn)?;
            let mut stmt = conn.prepare(
                "SELECT origin_member_id, remote_recording_id, remote_audio_id, remote_segment_id,
                        local_segment_id, holder_member_id, source_name, started_at, duration_s
                 FROM center_remote_media_refs ORDER BY id DESC LIMIT 200",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(RemoteMediaRef {
                        origin_member_id: r.get(0)?,
                        remote_recording_id: r.get(1)?,
                        remote_audio_id: r.get(2)?,
                        remote_segment_id: r.get(3)?,
                        local_segment_id: r.get(4)?,
                        holder_member_id: r.get(5)?,
                        source_name: r.get(6)?,
                        started_at: r.get(7)?,
                        duration_s: r.get(8)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{LlmConfig, ModelSetting};

    #[test]
    fn p1_llm_config_backup_restore_usable_and_skip_identical_resave() {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-llm-restore-{}-{}",
            std::process::id(),
            crate::store::generate_uuid_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir, false).unwrap();

        // Save receiver's original config and confirm it is usable.
        llm::save_llm_config(
            &store,
            Some(&LlmConfig {
                provider: "openai".into(),
                base_url: "https://own-llm.example.com/v1".into(),
                model: "own-model".into(),
                api_key: "sk-own-789".into(),
                consent: true,
            }),
        )
        .unwrap();
        store.set_kv(KV_CENTER_SHARE_LLM_CREDS, "true").unwrap();

        let incoming = SharedLlmSecret {
            provider: "openai".into(),
            base_url: "https://shared-llm.example.com/v1".into(),
            model: "gpt-shared".into(),
            api_key: "sk-shared-456".into(),
        };
        assert!(apply_shared_llm_secret(&store, &incoming).unwrap());

        // Count `.secrets/` files after receiving shared config.
        let secrets_dir = store.db_path.with_file_name(".secrets");
        let count_after_apply = std::fs::read_dir(&secrets_dir).unwrap().count();
        assert_eq!(count_after_apply, 2, "original secret must be preserved alongside shared secret");

        // Applying identical shared config again must be a complete no-op.
        assert!(!apply_shared_llm_secret(&store, &incoming).unwrap());
        let count_after_repeat = std::fs::read_dir(&secrets_dir).unwrap().count();
        assert_eq!(count_after_repeat, 2, "identical config must not create new secret files");

        // Verify zero plaintext API keys in SQLite (`app_kv`, `center_config_backups`, `center_sync_log`).
        let leaked: i64 = store
            .with_conn(|c| {
                let l1: i64 = c.query_row(
                    "SELECT COUNT(*) FROM app_kv WHERE value LIKE '%sk-own-789%' OR value LIKE '%sk-shared-456%'",
                    [],
                    |r| r.get(0),
                )?;
                let l2: i64 = c.query_row(
                    "SELECT COUNT(*) FROM center_config_backups WHERE backup_json LIKE '%sk-own-789%' OR backup_json LIKE '%sk-shared-456%'",
                    [],
                    |r| r.get(0),
                )?;
                let l3: i64 = c.query_row(
                    "SELECT COUNT(*) FROM center_sync_log WHERE payload_json LIKE '%sk-own-789%' OR payload_json LIKE '%sk-shared-456%'",
                    [],
                    |r| r.get(0),
                )?;
                Ok(l1 + l2 + l3)
            })
            .unwrap();
        assert_eq!(leaked, 0);

        // Restore backup and verify the ORIGINAL config and API key are actually usable again!
        let restored_keys = restore_config_backup(&store, Some(crate::store::KV_LLM_CONFIG)).unwrap();
        assert_eq!(restored_keys, vec![crate::store::KV_LLM_CONFIG.to_string()]);
        match llm::read_model_setting(&store).unwrap() {
            ModelSetting::Saved(cfg) => {
                assert_eq!(cfg.model, "own-model");
                assert_eq!(cfg.effective_base_url(), "https://own-llm.example.com/v1");
                assert_eq!(cfg.api_key, "sk-own-789");
                assert!(cfg.consent);
            }
            ModelSetting::Unset => panic!("expected usable restored Saved model config, got Unset"),
            ModelSetting::Disabled => panic!("expected usable restored Saved model config, got Disabled"),
        }
        // Replaced shared secret file is cleaned up after successful restore verification.
        let count_after_restore = std::fs::read_dir(&secrets_dir).unwrap().count();
        assert_eq!(count_after_restore, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
