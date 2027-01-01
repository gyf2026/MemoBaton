//! Operational state: health alerts, admin audit log, device registry,
//! listening pause, and voiceprint provider contract & storage.

use crate::store::{generate_uuid_v4, to_iso, Store, StoreError};
use chrono::{Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

pub const KV_LISTENING_PAUSED: &str = "recording.paused";
pub const KV_LISTENING_PAUSED_REASON: &str = "recording.paused_reason";

pub const OPS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS health_alerts (
    id TEXT PRIMARY KEY,
    code TEXT NOT NULL,
    severity TEXT NOT NULL CHECK(severity IN ('info','warning','error')),
    message TEXT NOT NULL,
    detail_json TEXT NOT NULL DEFAULT '{}',
    status TEXT NOT NULL CHECK(status IN ('active','acked','snoozed','resolved')),
    version INTEGER NOT NULL DEFAULT 1,
    snoozed_until TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    resolved_at TEXT
);

CREATE TABLE IF NOT EXISTS admin_audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    detail TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    source_name TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('active','removed')),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    removed_at TEXT
);

CREATE TABLE IF NOT EXISTS voiceprint_profiles (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL UNIQUE,
    provider TEXT NOT NULL,
    embedding_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

-- The primary sample follows explicit profile replacement.
CREATE TABLE IF NOT EXISTS voiceprint_samples (
    profile_id TEXT PRIMARY KEY REFERENCES voiceprint_profiles(id) ON DELETE CASCADE,
    source TEXT,
    device_kind TEXT,
    pcm BLOB NOT NULL
);

-- A reviewed additional sample is individually addressable and is removed
-- with its parent. Never include pending or rejected audio in this table.
CREATE TABLE IF NOT EXISTS voiceprint_additions (
    id TEXT PRIMARY KEY,
    profile_id TEXT NOT NULL REFERENCES voiceprint_profiles(id) ON DELETE CASCADE,
    source TEXT NOT NULL,
    device_kind TEXT NOT NULL,
    created_at TEXT NOT NULL,
    provider TEXT NOT NULL,
    embedding_json TEXT NOT NULL,
    pcm BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS voiceprint_additions_profile ON voiceprint_additions(profile_id,created_at,id);

CREATE TABLE IF NOT EXISTS pending_voiceprints (
    id TEXT PRIMARY KEY,
    segment_id INTEGER,
    candidate_label TEXT NOT NULL DEFAULT '',
    confidence REAL,
    status TEXT NOT NULL CHECK(status IN ('pending','confirmed','rejected')),
    resolved_label TEXT,
    created_at TEXT NOT NULL,
    resolved_at TEXT
);

-- Device samples never enter the recording or memory pipelines. Keep attribution
-- for the review history after the private sample itself has been consumed.
CREATE TABLE IF NOT EXISTS pending_voice_samples (
    pending_id TEXT PRIMARY KEY REFERENCES pending_voiceprints(id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK(length(trim(source)) > 0),
    device_kind TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    recording_id TEXT,
    pcm BLOB,
    UNIQUE(source, recording_id)
);
"#;

pub fn ensure_ops_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(OPS_SCHEMA_SQL)
}

fn open_conn(store: &Store, write: bool) -> Result<Connection, StoreError> {
    if write && store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let conn = Connection::open_with_flags(&store.db_path, flags)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    if write {
        ensure_ops_schema(&conn)?;
    }
    Ok(conn)
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, StoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?",
            params![table],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

// ---------------------------------------------------------------------------
// Health Alerts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HealthAlert {
    pub id: String,
    pub code: String,
    pub severity: String,
    pub message: String,
    pub detail_json: String,
    pub status: String,
    pub version: i64,
    pub snoozed_until: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub resolved_at: Option<String>,
}

fn map_health_alert(r: &rusqlite::Row<'_>) -> rusqlite::Result<HealthAlert> {
    Ok(HealthAlert {
        id: r.get(0)?,
        code: r.get(1)?,
        severity: r.get(2)?,
        message: r.get(3)?,
        detail_json: r.get(4)?,
        status: r.get(5)?,
        version: r.get(6)?,
        snoozed_until: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        resolved_at: r.get(10)?,
    })
}

/// Evaluate current health signals, upsert active alerts (bumping `version`),
/// expire elapsed snoozes, and mark cleared alerts as `resolved`.
pub fn evaluate_health(
    store: &Store,
    low_power: bool,
    failed_transcriptions: usize,
    organizer_error: Option<&str>,
    db_check_ok: bool,
) -> Result<Vec<HealthAlert>, StoreError> {
    let mut conn = open_conn(store, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now_dt = Utc::now();
    let now = to_iso(now_dt);

    let org_err = organizer_error.map(str::trim).filter(|s| !s.is_empty());
    let checks: Vec<(&str, &str, bool, String, String)> = vec![
        (
            "db_integrity",
            "error",
            !db_check_ok,
            "Database integrity check failed".to_string(),
            json!({ "db_check_ok": db_check_ok }).to_string(),
        ),
        (
            "transcription_failures",
            "warning",
            failed_transcriptions > 0,
            format!("{failed_transcriptions} transcription job(s) failed"),
            json!({ "failed_transcriptions": failed_transcriptions }).to_string(),
        ),
        (
            "organizer_error",
            "warning",
            org_err.is_some(),
            org_err
                .map(|e| format!("Organizer error: {e}"))
                .unwrap_or_default(),
            json!({ "error": org_err }).to_string(),
        ),
        (
            "low_power",
            "info",
            low_power,
            "Device running in low-power mode".to_string(),
            json!({ "low_power": low_power }).to_string(),
        ),
    ];

    for (id, severity, triggered, message, detail_json) in checks {
        let existing: Option<(String, i64, String, String, Option<String>)> = tx
            .query_row(
                "SELECT status, version, message, detail_json, snoozed_until
                 FROM health_alerts WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;

        if triggered {
            match existing {
                None => {
                    tx.execute(
                        "INSERT INTO health_alerts(
                            id, code, severity, message, detail_json, status, version,
                            snoozed_until, created_at, updated_at, resolved_at
                         ) VALUES (?1, ?1, ?2, ?3, ?4, 'active', 1, NULL, ?5, ?5, NULL)",
                        params![id, severity, message, detail_json, now],
                    )?;
                }
                Some((status, version, prev_msg, prev_detail, snoozed_until)) => {
                    let snooze_expired = status == "snoozed"
                        && snoozed_until
                            .as_deref()
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                            .is_some_and(|dt| dt.with_timezone(&Utc) <= now_dt);
                    if status == "resolved" || snooze_expired {
                        tx.execute(
                            "UPDATE health_alerts
                             SET severity = ?1, message = ?2, detail_json = ?3,
                                 status = 'active', version = ?4, snoozed_until = NULL,
                                 updated_at = ?5, resolved_at = NULL
                             WHERE id = ?6",
                            params![severity, message, detail_json, version + 1, now, id],
                        )?;
                    } else if prev_msg != message || prev_detail != detail_json {
                        tx.execute(
                            "UPDATE health_alerts
                             SET severity = ?1, message = ?2, detail_json = ?3,
                                 version = ?4, updated_at = ?5
                             WHERE id = ?6",
                            params![severity, message, detail_json, version + 1, now, id],
                        )?;
                    }
                }
            }
        } else if let Some((status, version, _, _, _)) = existing {
            if status != "resolved" {
                tx.execute(
                    "UPDATE health_alerts
                     SET status = 'resolved', version = ?1, snoozed_until = NULL,
                         updated_at = ?2, resolved_at = ?2
                     WHERE id = ?3",
                    params![version + 1, now, id],
                )?;
            }
        }
    }

    let mut stmt = tx.prepare(
        "SELECT id, code, severity, message, detail_json, status, version,
                snoozed_until, created_at, updated_at, resolved_at
         FROM health_alerts
         WHERE status != 'resolved'
         ORDER BY updated_at DESC, id ASC",
    )?;
    let alerts = stmt
        .query_map([], map_health_alert)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    tx.commit()?;
    Ok(alerts)
}

pub fn list_health_alerts(
    store: &Store,
    include_resolved: bool,
) -> Result<Vec<HealthAlert>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "health_alerts")? {
        return Ok(Vec::new());
    }
    let sql = if include_resolved {
        "SELECT id, code, severity, message, detail_json, status, version,
                snoozed_until, created_at, updated_at, resolved_at
         FROM health_alerts
         ORDER BY updated_at DESC, id ASC"
    } else {
        "SELECT id, code, severity, message, detail_json, status, version,
                snoozed_until, created_at, updated_at, resolved_at
         FROM health_alerts
         WHERE status != 'resolved'
         ORDER BY updated_at DESC, id ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let alerts = stmt
        .query_map([], map_health_alert)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(alerts)
}

/// Acknowledge or snooze a health alert using optimistic version checking.
pub fn respond_health_alert(
    store: &Store,
    id: &str,
    expected_version: i64,
    action: &str,
    snooze_minutes: Option<i64>,
) -> Result<HealthAlert, StoreError> {
    let mut conn = open_conn(store, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<HealthAlert> = tx
        .query_row(
            "SELECT id, code, severity, message, detail_json, status, version,
                    snoozed_until, created_at, updated_at, resolved_at
             FROM health_alerts WHERE id = ?1",
            params![id],
            map_health_alert,
        )
        .optional()?;
    let Some(alert) = current else {
        return Err(StoreError::Io(format!("health alert not found: {id}")));
    };
    if alert.version != expected_version {
        return Err(StoreError::Sqlite(format!(
            "conflict: health alert version mismatch (expected {expected_version}, actual {})",
            alert.version
        )));
    }
    let now_dt = Utc::now();
    let now = to_iso(now_dt);
    let next_version = alert.version + 1;
    let (next_status, snoozed_until) = match action {
        "ack" => ("acked", None),
        "snooze" => {
            let mins = snooze_minutes.unwrap_or(60).clamp(1, 10_080);
            let until = to_iso(now_dt + ChronoDuration::minutes(mins));
            ("snoozed", Some(until))
        }
        other => {
            return Err(StoreError::Io(format!(
                "invalid health alert action '{other}'; expected ack or snooze"
            )));
        }
    };

    tx.execute(
        "UPDATE health_alerts
         SET status = ?1, version = ?2, snoozed_until = ?3, updated_at = ?4
         WHERE id = ?5 AND version = ?6",
        params![
            next_status,
            next_version,
            snoozed_until,
            now,
            id,
            expected_version
        ],
    )?;

    let updated = tx.query_row(
        "SELECT id, code, severity, message, detail_json, status, version,
                snoozed_until, created_at, updated_at, resolved_at
         FROM health_alerts WHERE id = ?1",
        params![id],
        map_health_alert,
    )?;
    tx.commit()?;
    Ok(updated)
}

// ---------------------------------------------------------------------------
// Admin Audit Log
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditEntry {
    pub id: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub detail: String,
    pub created_at: String,
}

pub fn append_audit_log(
    store: &Store,
    actor: &str,
    action: &str,
    target: &str,
    detail: &str,
) -> Result<i64, StoreError> {
    let conn = open_conn(store, true)?;
    let now = to_iso(Utc::now());
    conn.execute(
        "INSERT INTO admin_audit_log(actor, action, target, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor, action, target, detail, now],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn list_audit_log(
    store: &Store,
    limit: usize,
    offset: usize,
) -> Result<Vec<AuditEntry>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "admin_audit_log")? {
        return Ok(Vec::new());
    }
    let clamped = limit.clamp(1, 500) as i64;
    let mut stmt = conn.prepare(
        "SELECT id, actor, action, target, detail, created_at
         FROM admin_audit_log
         ORDER BY id DESC
         LIMIT ?1 OFFSET ?2",
    )?;
    let rows = stmt
        .query_map(params![clamped, offset as i64], |r| {
            Ok(AuditEntry {
                id: r.get(0)?,
                actor: r.get(1)?,
                action: r.get(2)?,
                target: r.get(3)?,
                detail: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ---------------------------------------------------------------------------
// Device Registry
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceRecord {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub source_name: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub removed_at: Option<String>,
}

fn map_device(r: &rusqlite::Row<'_>) -> rusqlite::Result<DeviceRecord> {
    Ok(DeviceRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        source_name: r.get(3)?,
        status: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
        removed_at: r.get(7)?,
    })
}

pub fn register_device(
    store: &Store,
    id: &str,
    name: &str,
    kind: &str,
    source_name: &str,
) -> Result<DeviceRecord, StoreError> {
    let id = id.trim();
    let name = name.trim();
    let kind = kind.trim();
    let source_name = source_name.trim();
    if id.starts_with("pair:") {
        return Err(StoreError::Io("配对设备编号由后端生成".into()));
    }
    if id.is_empty() || name.is_empty() || source_name.is_empty() {
        return Err(StoreError::Io(
            "device id, name, and source_name must not be empty".into(),
        ));
    }
    let conn = open_conn(store, true)?;
    let now = to_iso(Utc::now());
    conn.execute(
        "INSERT INTO devices(id, name, kind, source_name, status, created_at, updated_at, removed_at)
         VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?5, NULL)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name,
             kind = excluded.kind,
             source_name = excluded.source_name,
             status = 'active',
             updated_at = excluded.updated_at,
             removed_at = NULL",
        params![id, name, kind, source_name, now],
    )?;
    let rec = conn.query_row(
        "SELECT id, name, kind, source_name, status, created_at, updated_at, removed_at
         FROM devices WHERE id = ?1",
        params![id],
        map_device,
    )?;
    Ok(rec)
}

pub fn list_devices(store: &Store) -> Result<Vec<DeviceRecord>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "devices")? {
        return Ok(Vec::new());
    }
    // The claimed token is the device identity. Never infer it from a
    // display name or duplicate its revocation state in the devices table.
    let mut sql = String::from("SELECT id, name, kind, source_name, status, created_at, updated_at, removed_at FROM devices");
    if table_exists(&conn, "pairing_links")? {
        sql.push_str(" UNION ALL SELECT 'pair:'||p.id, coalesce(nullif(t.display_name,''),t.name),
            CASE WHEN EXISTS(SELECT 1 FROM json_each(t.scopes) WHERE value IN ('admin','owner'))
              THEN 'mobile_management' ELSE 'mobile_client' END,
            t.name, CASE WHEN nullif(t.revoked_at,'') IS NULL THEN 'active' ELSE 'removed' END,
            t.created_at, coalesce(nullif(t.revoked_at,''),t.created_at), nullif(t.revoked_at,'')
            FROM pairing_links p JOIN tokens t ON t.id=p.claimed_token_id AND t.created_at=p.claimed_at
            WHERE p.purpose='mobile_client' AND t.via='pair-link:mobile_client'");
    }
    sql.push_str(" ORDER BY created_at ASC, id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map([], map_device)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn rename_device(
    store: &Store,
    id: &str,
    name: &str,
) -> Result<Option<DeviceRecord>, StoreError> {
    let id = id.trim();
    let name = name.trim();
    if id.is_empty() || name.is_empty() || name.chars().count() > 64 {
        return Err(StoreError::Io("设备名称不能为空且不超过 64 字".into()));
    }
    let conn = open_conn(store, true)?;
    if let Some(link) = id.strip_prefix("pair:") {
        let tid: Option<i64> = conn
            .query_row(
                "SELECT t.id FROM tokens t
                 WHERE t.via='pair-link:mobile_client' AND nullif(t.revoked_at,'') IS NULL
                 AND EXISTS(SELECT 1 FROM pairing_links p WHERE p.id=?1 AND p.purpose='mobile_client'
                     AND p.claimed_token_id=t.id AND p.claimed_at=t.created_at)",
                params![link],
                |r| r.get(0),
            )
            .optional()?;
        let Some(tid) = tid else {
            return Ok(None);
        };
        conn.execute(
            "UPDATE tokens SET display_name = ?1 WHERE id = ?2",
            params![name, tid],
        )?;
        drop(conn);
        return Ok(list_devices(store)?.into_iter().find(|d| d.id == id));
    }
    let now = to_iso(Utc::now());
    let changed = conn.execute(
        "UPDATE devices SET name = ?1, updated_at = ?2 WHERE id = ?3 AND removed_at IS NULL",
        params![name, now, id],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    let rec = conn.query_row(
        "SELECT id, name, kind, source_name, status, created_at, updated_at, removed_at
         FROM devices WHERE id = ?1",
        params![id],
        map_device,
    )?;
    Ok(Some(rec))
}

pub fn remove_device(store: &Store, id: &str) -> Result<bool, StoreError> {
    let mut conn = open_conn(store, true)?;
    let now = to_iso(Utc::now());
    if let Some(link) = id.strip_prefix("pair:") {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let target: Option<(i64, String)> = tx
            .query_row(
                "SELECT t.id, t.scopes FROM tokens t
                 WHERE t.via='pair-link:mobile_client' AND nullif(t.revoked_at,'') IS NULL
                 AND EXISTS(SELECT 1 FROM pairing_links p WHERE p.id=?1 AND p.purpose='mobile_client'
                     AND p.claimed_token_id=t.id AND p.claimed_at=t.created_at)",
                params![link],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((tid, raw_scopes)) = target else {
            return Ok(false);
        };
        let require_token = match tx
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?1",
                params![crate::store::KV_REQUIRE_TOKEN],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            None => false,
            Some(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0"),
        };
        let target_is_owner = serde_json::from_str::<Vec<String>>(&raw_scopes)
            .map(|sc| sc.iter().any(|s| s == "owner" || s == "admin"))
            .unwrap_or(false);
        if require_token && target_is_owner {
            let mut stmt = tx.prepare(
                "SELECT id, scopes FROM tokens WHERE revoked_at IS NULL OR revoked_at = ''",
            )?;
            let other_owner_exists = stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .filter_map(Result::ok)
                .any(|(other_id, sc)| {
                    other_id != tid
                        && serde_json::from_str::<Vec<String>>(&sc)
                            .map(|list| list.iter().any(|s| s == "owner" || s == "admin"))
                            .unwrap_or(false)
                });
            drop(stmt);
            if !other_owner_exists {
                return Err(StoreError::LastOwnerToken);
            }
        }
        let changed = tx.execute(
            "UPDATE tokens SET revoked_at=?1 WHERE id=?2 AND nullif(revoked_at,'') IS NULL",
            params![now, tid],
        )?;
        tx.commit()?;
        return Ok(changed > 0);
    }
    let changed = conn.execute(
        "UPDATE devices
         SET status = 'removed', updated_at = ?1, removed_at = ?1
         WHERE id = ?2 AND status != 'removed'",
        params![now, id],
    )?;
    Ok(changed > 0)
}

/// Fail-closed check: returns `true` only if an active (non-removed) device
/// matches `id_or_source` by `id` or `source_name`.
pub fn is_device_allowed(store: &Store, id_or_source: &str) -> bool {
    let Ok(conn) = open_conn(store, false) else {
        return false;
    };
    if !matches!(table_exists(&conn, "devices"), Ok(true)) {
        return false;
    }
    conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM devices
            WHERE (id = ?1 OR source_name = ?1) AND status = 'active'
        )",
        params![id_or_source],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Listening Pause
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListeningStatus {
    pub paused: bool,
    pub reason: Option<String>,
}

pub fn get_listening_status(store: &Store) -> Result<ListeningStatus, StoreError> {
    let paused = store
        .get_kv(KV_LISTENING_PAUSED)?
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
        .unwrap_or(false);
    let reason = store
        .get_kv(KV_LISTENING_PAUSED_REASON)?
        .filter(|s| !s.trim().is_empty());
    Ok(ListeningStatus {
        paused,
        reason: if paused { reason } else { None },
    })
}

pub fn set_listening_paused(
    store: &Store,
    paused: bool,
    reason: Option<&str>,
) -> Result<ListeningStatus, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    store.set_kv(KV_LISTENING_PAUSED, if paused { "true" } else { "false" })?;
    let clean_reason = if paused {
        reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    } else {
        None
    };
    store.set_kv(
        KV_LISTENING_PAUSED_REASON,
        clean_reason.as_deref().unwrap_or(""),
    )?;
    Ok(ListeningStatus {
        paused,
        reason: clean_reason,
    })
}

// ---------------------------------------------------------------------------
// Voiceprint Provider Contract & Storage
// ---------------------------------------------------------------------------

pub trait VoiceprintProvider: Send + Sync {
    fn diarization_loaded(&self) -> bool {
        false
    }
    /// Optional neural diarization. Local speaker IDs and recording-relative milliseconds.
    fn diarize(&self, _pcm: &[u8]) -> Option<Vec<(usize, usize, i32)>> {
        None
    }
    /// Embeddings are comparable only within a model, even at equal dimensions.
    fn model_key(&self) -> String {
        self.name().to_owned()
    }
    fn name(&self) -> &str;
    fn is_available(&self) -> bool;
    fn is_loaded(&self) -> bool;
    fn unload(&self);
    fn asset_bytes(&self) -> u64;
    fn enroll_pcm(&self, pcm_s16le: &[u8]) -> Result<Vec<f32>, String>;
    fn identify_pcm(
        &self,
        pcm_s16le: &[u8],
        profiles: &[(String, Vec<f32>)],
    ) -> Result<Option<(String, f32)>, String>;
}

/// Honest default provider when no local voiceprint model is installed.
pub struct UninstalledVoiceprintProvider;

impl VoiceprintProvider for UninstalledVoiceprintProvider {
    fn name(&self) -> &str {
        "uninstalled"
    }

    fn is_available(&self) -> bool {
        false
    }

    fn is_loaded(&self) -> bool {
        false
    }

    fn unload(&self) {}

    fn asset_bytes(&self) -> u64 {
        0
    }

    fn enroll_pcm(&self, _pcm_s16le: &[u8]) -> Result<Vec<f32>, String> {
        Err("voiceprint model not installed (missing_dependency)".into())
    }

    fn identify_pcm(
        &self,
        _pcm_s16le: &[u8],
        _profiles: &[(String, Vec<f32>)],
    ) -> Result<Option<(String, f32)>, String> {
        Err("voiceprint model not installed (missing_dependency)".into())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceprintSample {
    pub id: String,
    pub source: Option<String>,
    pub device_kind: Option<String>,
    pub created_at: String,
}

/// Public voiceprint profile view (never exposes raw embedding vector).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceprintProfile {
    pub id: String,
    pub label: String,
    pub provider: String,
    pub embedding_dim: usize,
    #[serde(default)]
    pub has_sample: bool,
    #[serde(default)]
    pub samples: Vec<VoiceprintSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingVoiceprint {
    /// Only the resolution response reports whether this action added new audio.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub duplicate_clip: bool,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub segment_id: Option<i64>,
    pub candidate_label: String,
    pub confidence: Option<f32>,
    pub status: String,
    pub resolved_label: Option<String>,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

pub fn list_voiceprint_profiles(store: &Store) -> Result<Vec<VoiceprintProfile>, StoreError> {
    let mut conn = open_conn(store, false)?;
    let tx = conn.transaction()?;
    read_profiles(&tx)
}

fn read_profiles(conn: &Connection) -> Result<Vec<VoiceprintProfile>, StoreError> {
    if !table_exists(conn, "voiceprint_profiles")? {
        return Ok(Vec::new());
    }
    let sql = if table_exists(conn, "voiceprint_samples")? {
        "SELECT p.id,p.label,p.provider,p.embedding_json,p.created_at,p.updated_at,
                s.profile_id IS NOT NULL,s.source,s.device_kind
         FROM voiceprint_profiles p LEFT JOIN voiceprint_samples s ON p.id=s.profile_id
         ORDER BY p.created_at,p.id"
    } else {
        "SELECT id,label,provider,embedding_json,created_at,updated_at,0,NULL,NULL
         FROM voiceprint_profiles ORDER BY created_at,id"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt
        .query_map([], |r| {
            let emb_raw: String = r.get(3)?;
            let embedding_dim = serde_json::from_str::<Vec<f32>>(&emb_raw)
                .map(|v| v.len())
                .unwrap_or(0);
            Ok(VoiceprintProfile {
                id: r.get(0)?,
                label: r.get(1)?,
                provider: r
                    .get::<_, String>(2)?
                    .split('@')
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                embedding_dim,
                has_sample: r.get(6)?,
                samples: Vec::new(),
                source: r.get(7)?,
                device_kind: r.get(8)?,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut additions = if table_exists(conn, "voiceprint_additions")? {
        Some(conn.prepare(
            "SELECT id, source, device_kind, created_at FROM voiceprint_additions
            WHERE profile_id=?1 ORDER BY created_at,id",
        )?)
    } else {
        None
    };
    for row in &mut rows {
        if row.has_sample {
            row.samples.push(VoiceprintSample {
                id: row.id.clone(),
                source: row.source.clone(),
                device_kind: row.device_kind.clone(),
                created_at: row.created_at.clone(),
            });
        }
        if let Some(stmt) = additions.as_mut() {
            for extra in stmt.query_map([&row.id], |r| {
                Ok(VoiceprintSample {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    device_kind: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })? {
                row.samples.push(extra?);
            }
        }
    }
    Ok(rows)
}

/// Load `(label, embedding)` pairs for passing directly to `VoiceprintProvider::identify_pcm`.
pub fn load_voiceprint_embeddings(store: &Store) -> Result<Vec<(String, Vec<f32>)>, StoreError> {
    compatible_voiceprints(store, None)
}

/// Recompute only incompatible vectors from confirmed local samples. Never
/// hold a database transaction during inference, or undo a concurrent edit.
pub fn matching_voiceprints(
    store: &Store,
    provider: &dyn VoiceprintProvider,
    key: &str,
) -> Result<Vec<(String, Vec<f32>)>, StoreError> {
    let conn = open_conn(store, false)?;
    if !store.read_only && table_exists(&conn, "voiceprint_samples")? {
        let mut stmt = conn.prepare(
            "SELECT id, provider, updated_at FROM voiceprint_profiles WHERE provider<>?1
             UNION ALL SELECT id, provider, created_at FROM voiceprint_additions WHERE provider<>?1",
        )?;
        let stale = stmt
            .query_map([key], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, prior, updated) in stale {
            let Some(pcm) = voiceprint_profile_pcm(store, &id)? else {
                continue;
            };
            let Ok((computed_key, vector)) = voice_embedding(provider, &pcm) else {
                continue;
            };
            if computed_key != key {
                break;
            }
            let json =
                serde_json::to_string(&vector).map_err(|e| StoreError::Sqlite(e.to_string()))?;
            let sql = if id.starts_with("vs_") {
                "UPDATE voiceprint_additions SET provider=?1, embedding_json=?2
                 WHERE id=?3 AND provider=?4 AND created_at=?5 AND pcm=?6"
            } else {
                "UPDATE voiceprint_profiles SET provider=?1, embedding_json=?2
                 WHERE id=?3 AND provider=?4 AND updated_at=?5
                 AND EXISTS(SELECT 1 FROM voiceprint_samples WHERE profile_id=?3 AND pcm=?6)"
            };
            open_conn(store, true)?.execute(sql, params![key, json, id, prior, updated, pcm])?;
        }
    }
    compatible_voiceprints(store, Some(key))
}

fn compatible_voiceprints(
    store: &Store,
    model_key: Option<&str>,
) -> Result<Vec<(String, Vec<f32>)>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "voiceprint_profiles")? {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT label, embedding_json FROM voiceprint_profiles WHERE ?1 IS NULL OR provider=?1",
    );
    if table_exists(&conn, "voiceprint_additions")? {
        sql.push_str(
            " UNION ALL SELECT p.label,a.embedding_json FROM voiceprint_additions a
            JOIN voiceprint_profiles p ON p.id=a.profile_id WHERE ?1 IS NULL OR a.provider=?1",
        );
    }
    sql.push_str(" ORDER BY label ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map([model_key], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (label, emb_raw) in rows {
        let emb: Vec<f32> = serde_json::from_str(&emb_raw)
            .map_err(|e| StoreError::Sqlite(format!("corrupt voiceprint embedding: {e}")))?;
        out.push((label, emb));
    }
    Ok(out)
}

pub fn enroll_voiceprint(
    store: &Store,
    provider: &dyn VoiceprintProvider,
    label: &str,
    pcm_s16le: &[u8],
) -> Result<VoiceprintProfile, StoreError> {
    enroll_profile(store, provider, label, pcm_s16le, None, None, false)
}

/// Owner enrollment from an existing recording must retain its actual source.
pub fn enroll_owner_voiceprint(
    store: &Store,
    provider: &dyn VoiceprintProvider,
    label: &str,
    pcm: &[u8],
    source: Option<&str>,
    device_kind: Option<&str>,
    create_only: bool,
) -> Result<VoiceprintProfile, StoreError> {
    validate_signal(pcm)?;
    enroll_profile(store, provider, label, pcm, source, device_kind, create_only)
}

fn insert_addition(
    tx: &Connection,
    target: &str,
    source: &str,
    kind: &str,
    key: &str,
    embedding: &[f32],
    pcm: &[u8],
) -> Result<bool, StoreError> {
    // Both callers hold an IMMEDIATE transaction through this check and insert.
    let duplicate: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM voiceprint_samples WHERE profile_id=?1 AND pcm=?2
         UNION ALL SELECT 1 FROM voiceprint_additions WHERE profile_id=?1 AND pcm=?2)",
        params![target, pcm], |r| r.get(0),
    )?;
    if duplicate {
        return Ok(false);
    }
    let now = to_iso(Utc::now());
    let vector = serde_json::to_string(embedding).map_err(|e| StoreError::Sqlite(e.to_string()))?;
    tx.execute(
        "INSERT INTO voiceprint_additions(id,profile_id,source,device_kind,created_at,provider,embedding_json,pcm)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![format!("vs_{}",generate_uuid_v4()),target,source,kind,now,key,vector,pcm],
    )?;
    tx.execute(
        "UPDATE voiceprint_profiles SET updated_at=?1 WHERE id=?2",
        params![now, target],
    )?;
    Ok(true)
}

pub fn append_owner_clip(
    store: &Store,
    provider: &dyn VoiceprintProvider,
    label: &str,
    target: &str,
    pcm: &[u8],
) -> Result<VoiceprintProfile, StoreError> {
    if pcm.len() > 15 * 32000 {
        return Err(StoreError::Io("invalid_audio: clip too long".into()));
    }
    validate_signal(pcm)?;
    let (key, embedding) = voice_embedding(provider, pcm)?;
    let mut conn = open_conn(store, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    check_profile_target(&tx, label, Some(target))?;
    if !insert_addition(&tx, target, "recording", "segment", &key, &embedding, pcm)? {
        return Err(StoreError::Sqlite("conflict: duplicate clip".into()));
    }
    let profile = read_profiles(&tx)?.into_iter().find(|p| p.id == target)
        .ok_or_else(|| StoreError::Sqlite("conflict: missing profile".into()))?;
    tx.commit()?;
    Ok(profile)
}

fn enroll_profile(
    store: &Store,
    provider: &dyn VoiceprintProvider,
    label: &str,
    pcm_s16le: &[u8],
    source: Option<&str>,
    device_kind: Option<&str>,
    create_only: bool,
) -> Result<VoiceprintProfile, StoreError> {
    let label = label.trim();
    if label.is_empty() {
        return Err(StoreError::Io("voiceprint label must not be empty".into()));
    }
    let (key, embedding) = voice_embedding(provider, pcm_s16le)?;
    let mut conn = open_conn(store, true)?;
    let tx = conn.transaction()?;
    if create_only {
        check_profile_target(&tx, label, None)?;
    }
    let id = save_profile(&tx, &key, label, &embedding, pcm_s16le, source, device_kind)?;
    let profile = read_profiles(&tx)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| StoreError::Sqlite("voiceprint missing after enrollment".into()))?;
    tx.commit()?;
    Ok(profile)
}

fn voice_embedding(
    provider: &dyn VoiceprintProvider,
    pcm_s16le: &[u8],
) -> Result<(String, Vec<f32>), StoreError> {
    let key = provider.model_key();
    // Keep turn extraction separate. For a reference sample, pool the
    // voiced windows instead of letting pauses dominate the embedding.
    const WINDOW: usize = 48_000; // 1.5 seconds
    const HOP: usize = 16_000;
    let embedding = if pcm_s16le.len() <= WINDOW {
        provider.enroll_pcm(pcm_s16le).map_err(StoreError::Io)?
    } else {
        let windows = pcm_s16le
            .windows(WINDOW)
            .step_by(HOP)
            .map(|window| {
                let power = window
                    .chunks_exact(2)
                    .map(|b| {
                        let x = f64::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0;
                        x * x
                    })
                    .sum::<f64>();
                (window, (power / (WINDOW / 2) as f64).sqrt())
            })
            .collect::<Vec<_>>();
        let peak = windows
            .iter()
            .map(|(_, energy)| *energy)
            .fold(0.0, f64::max);
        if peak < 0.0015 {
            return Err(StoreError::Io(
                "invalid_audio: no usable voice signal".into(),
            ));
        }
        let threshold = (peak * 0.30).clamp(0.001, 0.008);
        let mut sum = Vec::new();
        for (window, _) in windows
            .into_iter()
            .filter(|(_, energy)| *energy >= threshold)
        {
            let vector = provider.enroll_pcm(window).map_err(StoreError::Io)?;
            if sum.is_empty() {
                sum.resize(vector.len(), 0.0f32);
            }
            if vector.is_empty() || vector.len() != sum.len() {
                return Err(StoreError::Io("invalid voiceprint dimension".into()));
            }
            for (total, x) in sum.iter_mut().zip(vector) {
                *total += x;
            }
        }
        let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
        if !norm.is_finite() || norm < 1e-8 {
            return Err(StoreError::Io("invalid voiceprint signal".into()));
        }
        sum.into_iter().map(|x| x / norm).collect()
    };
    if embedding.is_empty() || embedding.iter().any(|x| !x.is_finite()) {
        return Err(StoreError::Io(
            "voiceprint provider returned invalid embedding".into(),
        ));
    }
    // Capture the model identity before taking the SQLite writer lock. If
    // resources changed midway, never store an embedding under the new key.
    if key.is_empty() || provider.model_key() != key {
        return Err(StoreError::Sqlite(
            "conflict: voiceprint model changed during enrollment".into(),
        ));
    }
    Ok((key, embedding))
}

fn save_profile(
    conn: &rusqlite::Transaction<'_>,
    model_key: &str,
    label: &str,
    embedding: &[f32],
    pcm: &[u8],
    source: Option<&str>,
    device_kind: Option<&str>,
) -> Result<String, StoreError> {
    let emb_json =
        serde_json::to_string(&embedding).map_err(|e| StoreError::Sqlite(e.to_string()))?;

    let now = to_iso(Utc::now());
    let new_id = format!("vp_{}", generate_uuid_v4());
    conn.execute(
        "INSERT INTO voiceprint_profiles(id, label, provider, embedding_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT(label) DO UPDATE SET
             provider = excluded.provider,
             embedding_json = excluded.embedding_json,
             updated_at = excluded.updated_at",
        params![new_id, label, model_key, emb_json, now],
    )?;
    let id: String = conn.query_row(
        "SELECT id FROM voiceprint_profiles WHERE label = ?1",
        params![label],
        |r| r.get(0),
    )?;
    conn.execute(
        "INSERT INTO voiceprint_samples(profile_id,source,device_kind,pcm)
         VALUES (?1,?2,?3,?4)
         ON CONFLICT(profile_id) DO UPDATE SET source=excluded.source,
             device_kind=excluded.device_kind,pcm=excluded.pcm",
        params![id, source, device_kind, pcm],
    )?;
    crate::voice_context::ensure_person_exists_in_tx(conn, label)?;
    Ok(id)
}

pub fn voiceprint_profile_pcm(store: &Store, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
    let conn = open_conn(store, false)?;
    if id.starts_with("vs_") && table_exists(&conn, "voiceprint_additions")? {
        return Ok(conn
            .query_row(
                "SELECT pcm FROM voiceprint_additions WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?);
    }
    if !table_exists(&conn, "voiceprint_samples")? {
        return Ok(None);
    }
    Ok(conn
        .query_row(
            "SELECT s.pcm FROM voiceprint_samples s JOIN voiceprint_profiles p ON p.id=s.profile_id
         WHERE p.id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn forget_voiceprint(store: &Store, id_or_label: &str) -> Result<bool, StoreError> {
    let mut conn = open_conn(store, true)?;
    if id_or_label.starts_with("vs_") && id_or_label.len() == 39 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE voiceprint_profiles SET updated_at=?1 WHERE id=(
            SELECT profile_id FROM voiceprint_additions WHERE id=?2)",
            params![to_iso(Utc::now()), id_or_label],
        )?;
        let removed = tx.execute(
            "DELETE FROM voiceprint_additions WHERE id=?1",
            [id_or_label],
        )?;
        tx.commit()?;
        return Ok(removed > 0);
    }
    // Prefer the exact id. A different profile may have that id as its label.
    // Foreign-key cascading removes its sample in the same SQLite statement.
    let changed = conn.execute(
        "DELETE FROM voiceprint_profiles WHERE id = (
             SELECT id FROM voiceprint_profiles WHERE id=?1 OR (label=?1 AND ?1 NOT GLOB 'vp_????????-????-????-????-????????????')
             ORDER BY (id=?1) DESC LIMIT 1
         )",
        params![id_or_label],
    )?;
    Ok(changed > 0)
}

pub fn create_pending_voiceprint(
    store: &Store,
    segment_id: Option<i64>,
    candidate_label: &str,
    confidence: Option<f32>,
) -> Result<PendingVoiceprint, StoreError> {
    let conn = open_conn(store, true)?;
    insert_pending(&conn, segment_id, candidate_label, confidence)
}

fn insert_pending(
    conn: &Connection,
    segment_id: Option<i64>,
    candidate_label: &str,
    confidence: Option<f32>,
) -> Result<PendingVoiceprint, StoreError> {
    let id = format!("pvp_{}", generate_uuid_v4());
    let now = to_iso(Utc::now());
    let label = candidate_label.trim().to_string();
    conn.execute(
        "INSERT INTO pending_voiceprints(id, segment_id, candidate_label, confidence, status, resolved_label, created_at, resolved_at)
         VALUES (?1, ?2, ?3, ?4, 'pending', NULL, ?5, NULL)",
        params![id, segment_id, label, confidence, now],
    )?;
    Ok(PendingVoiceprint {
        duplicate_clip: false,
        id,
        segment_id,
        source: None,
        device_kind: None,
        duration_ms: None,
        candidate_label: label,
        confidence,
        status: "pending".to_string(),
        resolved_label: None,
        created_at: now,
        resolved_at: None,
    })
}

/// Accept raw mono 16 kHz signed little-endian PCM only. An energy check on
/// 20 ms windows rejects silence, constant DC offsets and isolated clicks.
/// This is not a speech classifier. Identification still needs the provider.
fn validate_voice_sample(pcm: &[u8]) -> Result<i64, StoreError> {
    const BYTES_PER_MS: usize = 32;
    if !(3000 * BYTES_PER_MS..=120000 * BYTES_PER_MS).contains(&pcm.len())
        || pcm.len() % 2 != 0
        || (pcm.starts_with(b"RIFF") && &pcm[8..12] == b"WAVE")
    {
        return Err(StoreError::Io(
            "invalid_audio: expected 3–120 seconds of raw PCM16LE mono at 16 kHz".into(),
        ));
    }
    validate_signal(pcm)?;
    Ok((pcm.len() / BYTES_PER_MS) as i64)
}

fn validate_signal(pcm: &[u8]) -> Result<(), StoreError> {
    const BYTES_PER_MS: usize = 32;
    let active = pcm
        .chunks_exact(20 * BYTES_PER_MS)
        .filter(|window| {
            let (sum, squares) =
                window
                    .chunks_exact(2)
                    .fold((0i64, 0i64), |(sum, squares), sample| {
                        let x = i16::from_le_bytes([sample[0], sample[1]]) as i64;
                        (sum + x, squares + x * x)
                    });
            const N: i64 = 320;
            squares * N - sum * sum >= (N * 32).pow(2)
        })
        .take(5)
        .count();
    if active < 5 {
        return Err(StoreError::Io(
            "invalid_audio: silent or too little signal".into(),
        ));
    }
    Ok(())
}

pub fn save_pending_voice_sample(
    store: &Store,
    source: &str,
    device_kind: &str,
    pcm: &[u8],
) -> Result<PendingVoiceprint, StoreError> {
    receive_voice_sample(store, source, device_kind, pcm, None)
}

pub fn receive_voice_sample(
    store: &Store,
    source: &str,
    device_kind: &str,
    pcm: &[u8],
    recording_id: Option<&str>,
) -> Result<PendingVoiceprint, StoreError> {
    if recording_id.is_some_and(|id| !crate::audio::is_valid_recording_id(id)) {
        return Err(StoreError::Io("invalid recording-id".into()));
    }
    let source = source.trim();
    let device_kind = device_kind.trim();
    if [source, device_kind]
        .iter()
        .any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
    {
        return Err(StoreError::Io("invalid device source or kind".into()));
    }
    let duration_ms = validate_voice_sample(pcm)?;
    let mut conn = open_conn(store, true)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // An acknowledged retry must never resurrect a resolved sample or replace its audio.
    if let Some(key) = recording_id {
        let existing = tx
            .query_row(
                &format!("{PENDING_SELECT} WHERE s.source=?1 AND s.recording_id=?2"),
                params![source, key],
                map_pending_voiceprint,
            )
            .optional()?;
        if let Some(row) = existing {
            if row.device_kind.as_deref() == Some(device_kind)
                && sample_pcm(&tx, &row.id)?.as_deref() == Some(pcm)
            {
                return Ok(row);
            }
            return Err(StoreError::Sqlite(
                "conflict: sample changed or resolved".into(),
            ));
        }
    }
    let mut record = insert_pending(&tx, None, "", None)?;
    tx.execute(
        "INSERT INTO pending_voice_samples(pending_id,source,device_kind,duration_ms,pcm,recording_id)
        VALUES (?1,?2,?3,?4,?5,?6)",
        params![record.id, source, device_kind, duration_ms, pcm, recording_id],
    )?;
    tx.commit()?;
    record.source = Some(source.to_owned());
    record.device_kind = Some(device_kind.to_owned());
    record.duration_ms = Some(duration_ms);
    Ok(record)
}

pub fn pending_voice_sample_pcm(store: &Store, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "pending_voice_samples")? {
        return Ok(None);
    }
    sample_pcm(&conn, id)
}

fn sample_pcm(conn: &Connection, id: &str) -> Result<Option<Vec<u8>>, StoreError> {
    Ok(conn.query_row(
        "SELECT s.pcm FROM pending_voice_samples s JOIN pending_voiceprints p ON p.id=s.pending_id
         WHERE p.id=?1 AND p.status='pending' AND s.pcm IS NOT NULL",
        [id], |r|r.get(0)
    ).optional()?)
}

const PENDING_SELECT: &str = "SELECT p.id,p.segment_id,p.candidate_label,p.confidence,p.status,
        p.resolved_label,p.created_at,p.resolved_at,s.source,s.device_kind,s.duration_ms
        FROM pending_voiceprints p LEFT JOIN pending_voice_samples s ON s.pending_id=p.id";

pub fn voice_sample_by_id(store: &Store, id: &str) -> Result<Option<PendingVoiceprint>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "pending_voice_samples")? {
        return Ok(None);
    }
    Ok(conn.query_row(
        &format!("{PENDING_SELECT} WHERE s.pending_id=?1"),
        [id],
        map_pending_voiceprint,
    ).optional()?)
}

pub fn list_pending_voiceprints(
    store: &Store,
    include_resolved: bool,
) -> Result<Vec<PendingVoiceprint>, StoreError> {
    let conn = open_conn(store, false)?;
    if !table_exists(&conn, "pending_voiceprints")? {
        return Ok(Vec::new());
    }
    let select = if table_exists(&conn, "pending_voice_samples")? {
        PENDING_SELECT
    } else {
        // Read-only stores cannot initialize missing tables.
        "SELECT p.id,p.segment_id,p.candidate_label,p.confidence,p.status,
         p.resolved_label,p.created_at,p.resolved_at,NULL,NULL,NULL FROM pending_voiceprints p"
    };
    let seg_guard = if table_exists(&conn, "segments")? {
        " AND (p.segment_id IS NULL OR EXISTS(SELECT 1 FROM segments seg WHERE seg.id = p.segment_id))"
    } else {
        ""
    };
    let mut stmt = conn.prepare(&format!(
        "{select} WHERE (?1 OR p.status='pending'){seg_guard} ORDER BY p.created_at,p.id"
    ))?;
    let rows = stmt
        .query_map([include_resolved], map_pending_voiceprint)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn resolve_pending_voiceprint(
    store: &Store,
    id: &str,
    action: &str,
    speaker_label: Option<&str>,
) -> Result<PendingVoiceprint, StoreError> {
    resolve_pending_with_provider(
        store,
        id,
        action,
        speaker_label,
        &UninstalledVoiceprintProvider,
        None,
    )
}

fn check_profile_target(
    conn: &Connection,
    label: &str,
    target_profile_id: Option<&str>,
) -> Result<(), StoreError> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM voiceprint_profiles WHERE label=?1",
            [label],
            |r| r.get(0),
        )
        .optional()?;
    if existing.as_deref() != target_profile_id {
        return Err(StoreError::Sqlite(
            "conflict: matching profile id required for an existing voiceprint".into(),
        ));
    }
    Ok(())
}

pub fn resolve_pending_with_provider(
    store: &Store,
    id: &str,
    action: &str,
    speaker_label: Option<&str>,
    provider: &dyn VoiceprintProvider,
    target_profile_id: Option<&str>,
) -> Result<PendingVoiceprint, StoreError> {
    let mut conn = open_conn(store, true)?;
    let mut pending = conn
        .query_row(
            &format!("{PENDING_SELECT} WHERE p.id=?1"),
            [id],
            map_pending_voiceprint,
        )
        .optional()?
        .ok_or_else(|| StoreError::Io(format!("pending voiceprint not found: {id}")))?;
    let conflict =
        || StoreError::Sqlite("conflict: pending voiceprint already resolved or changed".into());
    if pending.status != "pending" {
        return Err(conflict());
    }
    let device = pending.source.is_some();
    let append = action == "append";
    if append && (!device || target_profile_id.is_none()) {
        return Err(StoreError::Io(
            "append requires a device sample and append_profile_id".into(),
        ));
    }
    let mut sample = None;
    let label = match action {
        "reject" => None,
        "confirm" | "append" => {
            let label = speaker_label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    (!device && !pending.candidate_label.trim().is_empty())
                        .then_some(pending.candidate_label.as_str())
                })
                .ok_or_else(|| {
                    StoreError::Io("speaker_label is required to confirm pending voiceprint".into())
                })?;
            if device {
                check_profile_target(&conn, label, target_profile_id)?;
                if !provider.is_available() {
                    return Err(StoreError::Io(
                        "missing_dependency: voiceprint provider unavailable".into(),
                    ));
                }
                // Do not hold the SQLite writer lock while loading/running the model.
                let pcm = sample_pcm(&conn, id)?.ok_or_else(conflict)?;
                validate_voice_sample(&pcm)?;
                let embedding = voice_embedding(provider, &pcm)?;
                sample = Some((pcm, embedding));
            }
            Some(label.to_owned())
        }
        _ => {
            return Err(StoreError::Io(
                "invalid pending voiceprint action; expected confirm, append or reject".into(),
            ))
        }
    };
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = to_iso(Utc::now());
    let status = if label.is_some() {
        "confirmed"
    } else {
        "rejected"
    };
    if tx.execute(
        "UPDATE pending_voiceprints SET status=?1,resolved_label=?2,resolved_at=?3 WHERE id=?4 AND status='pending'",
        params![status,label,now,id])? != 1 {
        return Err(conflict());
    }
    if device {
        if let (Some(label), Some((pcm, (key, embedding)))) = (label.as_deref(), sample) {
            check_profile_target(&tx, label, target_profile_id)?;
            if tx.execute(
                "UPDATE pending_voice_samples SET pcm=NULL WHERE pending_id=?1 AND pcm=?2",
                params![id, pcm],
            )? != 1
            {
                return Err(conflict());
            }
            if append {
                let target = target_profile_id.ok_or_else(conflict)?;
                // Confirm the receipt and release its PCM even when already enrolled.
                pending.duplicate_clip = !insert_addition(&tx, target, pending.source.as_deref().ok_or_else(conflict)?,
                    pending.device_kind.as_deref().ok_or_else(conflict)?, &key, &embedding, &pcm)?;
            } else {
                save_profile(
                    &tx,
                    &key,
                    label,
                    &embedding,
                    &pcm,
                    pending.source.as_deref(),
                    pending.device_kind.as_deref(),
                )?;
            }
        } else {
            tx.execute(
                "UPDATE pending_voice_samples SET pcm=NULL WHERE pending_id=?1",
                [id],
            )?;
        }
    } else if let (Some(seg_id), Some(label)) = (pending.segment_id, label.as_deref()) {
        // A late suggestion must not overwrite an owner's correction or claim
        // success after its original segment was removed.
        if tx.execute(
            "UPDATE segments SET speaker_label=?1,speaker_confirmed=1 WHERE id=?2 AND speaker_confirmed=0",
            params![label, seg_id],
        )? != 1 {return Err(conflict());}
        crate::voice_context::ensure_person_exists_in_tx(&tx, label)?;
    }
    tx.commit()?;
    pending.status = status.to_owned();
    pending.resolved_label = label;
    pending.resolved_at = Some(now);
    Ok(pending)
}

fn map_pending_voiceprint(r: &rusqlite::Row<'_>) -> rusqlite::Result<PendingVoiceprint> {
    Ok(PendingVoiceprint {
        duplicate_clip: false,
        id: r.get(0)?,
        segment_id: r.get(1)?,
        candidate_label: r.get(2)?,
        confidence: r.get(3)?,
        status: r.get(4)?,
        resolved_label: r.get(5)?,
        created_at: r.get(6)?,
        resolved_at: r.get(7)?,
        source: r.get(8)?,
        device_kind: r.get(9)?,
        duration_ms: r.get(10)?,
    })
}
