//! Multi-center Stage 2 organizer batch coordination (ask-before-run, announce-started, reuse-completed).
//!
//! No leader election, no leases, no external scheduler:
//! - Deterministic `batch_key` hashes `(scope_kind, scope_id, sorted item_ids, rules_version)`.
//! - Before running LLM, query reachable active peers. If completed -> reuse (0 LLM calls).
//!   If fresh `started` (TTL 120s) -> skip. If none/expired/offline -> record `started` and run locally.
//! - Offline split-brain converges deterministically on the same `batch_key` with zero extra LLM calls.

use crate::centers::CenterError;
use crate::store::{to_iso, Store};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub enum OrganizeCoordOutcome {
    RunLocally,
    ReusedCompleted(Value),
    SkippedInProgress(String),
}

pub type CoordFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Decouples core organizer loops from server HTTP/peer RPCs.
pub trait OrganizeCoordinator: Send + Sync {
    fn pre_sync(&self) -> CoordFuture<'_, ()>;
    fn check_batch<'a>(
        &'a self,
        batch_key: &'a str,
        scope_kind: &'a str,
        scope_id: &'a str,
    ) -> CoordFuture<'a, OrganizeCoordOutcome>;
    fn finish_batch<'a>(
        &'a self,
        batch_key: &'a str,
        scope_kind: &'a str,
        scope_id: &'a str,
        result: Value,
    ) -> CoordFuture<'a, ()>;
}

pub const ORGANIZE_CLAIM_TTL_SECS: i64 = 120;

pub const CENTER_ORGANIZE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS center_organize_claims (
    batch_key TEXT PRIMARY KEY,
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('started', 'completed', 'failed')),
    owner_member_id TEXT NOT NULL,
    result_json TEXT,
    started_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
"#;

pub fn ensure_center_organize_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(CENTER_ORGANIZE_SCHEMA_SQL)
}

pub fn clear_center_organize_tables(conn: &Connection) -> rusqlite::Result<()> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='center_organize_claims' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_some() {
        conn.execute("DELETE FROM center_organize_claims", [])?;
    }
    Ok(())
}

pub fn compute_batch_key(
    scope_kind: &str,
    scope_id: &str,
    item_ids: &[String],
    rules_version: &str,
) -> String {
    let mut sorted = item_ids.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut h = Sha256::new();
    h.update(scope_kind.as_bytes());
    h.update(b"|");
    h.update(scope_id.as_bytes());
    h.update(b"|");
    h.update(rules_version.as_bytes());
    h.update(b"|");
    for id in sorted {
        h.update(id.as_bytes());
        h.update(b",");
    }
    hex::encode(h.finalize())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OrganizeClaimRecord {
    pub batch_key: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub status: String,
    pub owner_member_id: String,
    #[serde(default)]
    pub result: Option<Value>,
    pub started_at: String,
    pub updated_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum OrganizeCoordRequest {
    Query { batch_key: String },
    AnnounceStarted {
        batch_key: String,
        scope_kind: String,
        scope_id: String,
        owner_member_id: String,
    },
    AnnounceCompleted {
        batch_key: String,
        scope_kind: String,
        scope_id: String,
        owner_member_id: String,
        result: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrganizeCoordResponse {
    pub ok: bool,
    pub claim: Option<OrganizeClaimRecord>,
}

fn parse_iso(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

pub fn is_claim_fresh_started(claim: &OrganizeClaimRecord, now: DateTime<Utc>) -> bool {
    claim.status == "started" && parse_iso(&claim.expires_at).is_some_and(|exp| exp > now)
}

pub fn get_claim(store: &Store, batch_key: &str) -> Result<Option<OrganizeClaimRecord>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_center_organize_schema(conn)?;
            Ok(conn
                .query_row(
                    "SELECT batch_key, scope_kind, scope_id, status, owner_member_id, result_json,
                            started_at, updated_at, expires_at
                     FROM center_organize_claims WHERE batch_key = ?1",
                    [batch_key],
                    |r| {
                        let res_raw: Option<String> = r.get(5)?;
                        Ok(OrganizeClaimRecord {
                            batch_key: r.get(0)?,
                            scope_kind: r.get(1)?,
                            scope_id: r.get(2)?,
                            status: r.get(3)?,
                            owner_member_id: r.get(4)?,
                            result: res_raw.and_then(|s| serde_json::from_str(&s).ok()),
                            started_at: r.get(6)?,
                            updated_at: r.get(7)?,
                            expires_at: r.get(8)?,
                        })
                    },
                )
                .optional()?)
        })
        .map_err(Into::into)
}

pub fn mark_started(
    store: &Store,
    batch_key: &str,
    scope_kind: &str,
    scope_id: &str,
    owner_member_id: &str,
) -> Result<OrganizeClaimRecord, CenterError> {
    let now = Utc::now();
    let now_iso = to_iso(now);
    let exp_iso = to_iso(now + Duration::seconds(ORGANIZE_CLAIM_TTL_SECS));
    store.with_conn_mut(|conn| {
        ensure_center_organize_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Never overwrite an already-completed claim with `started`.
        tx.execute(
            "INSERT INTO center_organize_claims(batch_key, scope_kind, scope_id, status, owner_member_id, result_json, started_at, updated_at, expires_at)
             VALUES (?1, ?2, ?3, 'started', ?4, NULL, ?5, ?5, ?6)
             ON CONFLICT(batch_key) DO UPDATE SET
                status = CASE WHEN center_organize_claims.status = 'completed' THEN 'completed' ELSE 'started' END,
                owner_member_id = CASE WHEN center_organize_claims.status = 'completed' THEN center_organize_claims.owner_member_id ELSE excluded.owner_member_id END,
                updated_at = excluded.updated_at,
                expires_at = excluded.expires_at",
            params![batch_key, scope_kind, scope_id, owner_member_id, now_iso, exp_iso],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    get_claim(store, batch_key)?.ok_or_else(|| CenterError::Store("claim missing".into()))
}

pub fn mark_completed(
    store: &Store,
    batch_key: &str,
    scope_kind: &str,
    scope_id: &str,
    owner_member_id: &str,
    result: &Value,
) -> Result<OrganizeClaimRecord, CenterError> {
    let now_iso = to_iso(Utc::now());
    let res_json = serde_json::to_string(result).unwrap_or_else(|_| "{}".into());
    store.with_conn_mut(|conn| {
        ensure_center_organize_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // First writer wins deterministically on split-brain completion so both converge to one result.
        tx.execute(
            "INSERT INTO center_organize_claims(batch_key, scope_kind, scope_id, status, owner_member_id, result_json, started_at, updated_at, expires_at)
             VALUES (?1, ?2, ?3, 'completed', ?4, ?5, ?6, ?6, ?6)
             ON CONFLICT(batch_key) DO UPDATE SET
                status = 'completed',
                owner_member_id = CASE WHEN center_organize_claims.status = 'completed' THEN center_organize_claims.owner_member_id ELSE excluded.owner_member_id END,
                result_json = CASE WHEN center_organize_claims.status = 'completed' THEN center_organize_claims.result_json ELSE excluded.result_json END,
                updated_at = excluded.updated_at",
            params![batch_key, scope_kind, scope_id, owner_member_id, res_json, now_iso],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    get_claim(store, batch_key)?.ok_or_else(|| CenterError::Store("claim missing".into()))
}

pub fn handle_coord_request(
    store: &Store,
    req: &OrganizeCoordRequest,
) -> Result<OrganizeCoordResponse, CenterError> {
    let claim = match req {
        OrganizeCoordRequest::Query { batch_key } => get_claim(store, batch_key)?,
        OrganizeCoordRequest::AnnounceStarted {
            batch_key,
            scope_kind,
            scope_id,
            owner_member_id,
        } => Some(mark_started(store, batch_key, scope_kind, scope_id, owner_member_id)?),
        OrganizeCoordRequest::AnnounceCompleted {
            batch_key,
            scope_kind,
            scope_id,
            owner_member_id,
            result,
        } => Some(mark_completed(store, batch_key, scope_kind, scope_id, owner_member_id, result)?),
    };
    Ok(OrganizeCoordResponse { ok: true, claim })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::rand::{SecureRandom, SystemRandom};
    use serde_json::json;

    #[test]
    fn deterministic_batch_key_and_first_completed_wins() {
        let k1 = compute_batch_key("project", "p1", &["m2".into(), "m1".into()], "v1");
        let k2 = compute_batch_key("project", "p1", &["m1".into(), "m2".into()], "v1");
        assert_eq!(k1, k2);

        let mut b = [0u8; 6];
        SystemRandom::new().fill(&mut b).unwrap();
        let dir = std::env::temp_dir().join(format!("memobaton-org-coord-{}", hex::encode(b)));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir, false).unwrap();

        let started = mark_started(&store, &k1, "project", "p1", "peer-a").unwrap();
        assert!(is_claim_fresh_started(&started, Utc::now()));

        let c1 = mark_completed(&store, &k1, "project", "p1", "peer-a", &json!({"summary": "first"})).unwrap();
        assert_eq!(c1.status, "completed");

        // Second completion on same batch_key preserves first result (split-brain convergence).
        let c2 = mark_completed(&store, &k1, "project", "p1", "peer-b", &json!({"summary": "second"})).unwrap();
        assert_eq!(c2.owner_member_id, "peer-a");
        assert_eq!(c2.result.unwrap()["summary"], "first");

        // Late `started` never overwrites `completed`.
        let c3 = mark_started(&store, &k1, "project", "p1", "peer-b").unwrap();
        assert_eq!(c3.status, "completed");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
