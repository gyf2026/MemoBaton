//! Persistent offline recording queue (ported from `desktop/src/queue.cjs` with SQLite journal
//! and strict instance/credential target isolation).
//!
//! Guarantees:
//! - Atomic disk writes: `.tmp` (sync_all) -> `.partial` -> `.pcm` + SQLite journal entry.
//! - Every chunk is bound to `(target_url, instance_id, credential_fingerprint, session_id, recorded_at_ms)`.
//! - Before uploading any chunk, `GET /api/instance` is preflighted (no credentials, redirects disabled)
//!   AND `X-MemoBaton-Instance-Id` is sent on `POST /api/recordings`.
//! - Any mismatch (`GET /api/instance` mismatch or HTTP 409 `instance_mismatch`) pauses the queue
//!   with `QueuePauseReason::InstanceMismatch` and NEVER delivers or deletes the chunk!
//! - Backlogged chunks from an old target are NEVER redirected to a new target when switching.
//! - Disk quota refusal never corrupts or deletes older valid pending chunks.
//! - Upload in recording order per binding. A temporary failure defers the whole tail.
//! - Permanent rejections stay on disk and do not block later clips.
//! - Exponential backoff retry + idempotent `Recording-Id` replay (`204 No Content`).

use crate::audio::{is_valid_recording_id, MAX_CLIP_BYTES, SAMPLE_WIDTH};
use crate::config::TargetBinding;
use crate::platform::SecretStore;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use thiserror::Error;

pub const MAX_QUEUE_CLIPS: usize = 360;
pub const DEFAULT_MAX_QUEUE_BYTES: u64 = 60 * 60 * 32_000; // 1 hour @ 16kHz 16-bit mono
pub const MIN_RECORDED_AT_MS: i64 = 1_577_836_800_000; // 2020-01-01T00:00:00Z
pub const INSTANCE_HEADER: &str = "x-memobaton-instance-id";
const LEGACY_INSTANCE_HEADER: &str = "x-memophin-instance-id";
pub const ERROR_HEADER: &str = "x-memobaton-error";

#[derive(Debug, Error)]
pub enum QueueError {
    #[error("invalid recording clip: {0}")]
    InvalidClip(String),
    #[error(
        "录音留存空间不足，已保留原片。请连接原目标补传，检查失败归档并腾出空间后再开始录音。"
    )]
    QueueFull,
    #[error("正在上传或处理录音，请稍后重试。")]
    Busy,
    #[error("该录音已变化或不再待传，请刷新后重新选择。")]
    Changed,
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("secret store error: {0}")]
    Secret(String),
}

#[derive(Debug, Clone)]
pub struct QueueConfig {
    pub root_dir: PathBuf,
    pub max_bytes: u64,
    pub max_clips: usize,
    pub base_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub request_timeout: Duration,
}

impl QueueConfig {
    pub fn new(root_dir: impl AsRef<Path>) -> Self {
        Self {
            root_dir: root_dir.as_ref().to_path_buf(),
            max_bytes: DEFAULT_MAX_QUEUE_BYTES,
            max_clips: MAX_QUEUE_CLIPS,
            base_backoff_ms: 5_000,
            max_backoff_ms: 300_000,
            request_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuePauseReason {
    InstanceMismatch,
    Unauthorized,
    Forbidden,
    RecordingPaused,
    RecordingDisabled,
    MissingCredential,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub recording_id: String,
    pub target_url: String,
    pub instance_id: String,
    pub credential_fingerprint: String,
    pub session_id: String,
    pub recorded_at_ms: i64,
    pub byte_len: u64,
    pub state: String,
    pub attempts: u32,
    pub next_retry_at_ms: i64,
    pub last_error: Option<String>,
    pub file_rel_path: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueStatus {
    /// Unsent clips for the selected binding and across all bindings.
    #[serde(default)]
    pub current_outstanding: usize,
    #[serde(default)]
    pub total_outstanding: usize,
    pub pending: usize,
    pub pending_bytes: u64,
    pub max_bytes: u64,
    /// Journaled PCM bytes across all bindings and states, including in-flight writes.
    #[serde(default)]
    pub retained_bytes: u64,
    #[serde(default)]
    pub max_retained_bytes: u64,
    pub failed: usize,
    pub paused_reason: Option<QueuePauseReason>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadOutcome {
    pub uploaded: usize,
    pub failed_archived: usize,
    /// Undelivered clips for this binding.
    pub remaining: usize,
    pub paused_reason: Option<QueuePauseReason>,
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
struct RuntimeState {
    paused_bindings: HashSet<String>,
    explicitly_paused: bool,
    paused_reason: Option<QueuePauseReason>,
    last_error: Option<String>,
}

struct DeliveryGuard(File);

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        // A concurrently spawned process can briefly inherit an open descriptor.
        // Release the lock here instead of waiting for the last handle to close.
        let _ = self.0.unlock();
    }
}

pub struct RecordingQueue {
    cfg: QueueConfig,
    clips_dir: PathBuf,
    failed_dir: PathBuf,
    conn: Mutex<Connection>,
    state: Mutex<RuntimeState>,
    loopback_http: reqwest::Client,
    remote_http: reqwest::Client,
}

impl RecordingQueue {
    pub fn open(cfg: QueueConfig) -> Result<Self, QueueError> {
        fs::create_dir_all(&cfg.root_dir)?;
        let clips_dir = cfg.root_dir.join("clips");
        let failed_dir = cfg.root_dir.join("failed");
        fs::create_dir_all(&clips_dir)?;
        fs::create_dir_all(&failed_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&cfg.root_dir, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&clips_dir, fs::Permissions::from_mode(0o700));
            let _ = fs::set_permissions(&failed_dir, fs::Permissions::from_mode(0o700));
        }

        let db_path = cfg.root_dir.join("queue.sqlite3");
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS queue_items (
                 recording_id TEXT PRIMARY KEY,
                 target_url TEXT NOT NULL,
                 instance_id TEXT NOT NULL,
                 credential_fingerprint TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 recorded_at_ms INTEGER NOT NULL,
                 byte_len INTEGER NOT NULL,
                 state TEXT NOT NULL,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 next_retry_at_ms INTEGER NOT NULL DEFAULT 0,
                 last_error TEXT,
                 file_rel_path TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 pcm_sha256 TEXT
             );
             CREATE INDEX IF NOT EXISTS idx_queue_target_state
                 ON queue_items(target_url, instance_id, credential_fingerprint, state, recorded_at_ms);",
        )?;

        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue_items') WHERE name='pcm_sha256')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            conn.execute("ALTER TABLE queue_items ADD COLUMN pcm_sha256 TEXT", [])?;
        }

        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('queue_items') WHERE name='manual_flush')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            conn.execute("ALTER TABLE queue_items ADD COLUMN manual_flush INTEGER NOT NULL DEFAULT 0", [])?;
        }

        let loopback_http = crate::config::http_client_builder_for_url("http://127.0.0.1")
            .timeout(cfg.request_timeout)
            .build()
            .map_err(|e| QueueError::Io(std::io::Error::other(e.to_string())))?;
        let remote_http = crate::config::http_client_builder_for_url("https://example.com")
            .timeout(cfg.request_timeout)
            .build()
            .map_err(|e| QueueError::Io(std::io::Error::other(e.to_string())))?;

        let queue = Self {
            cfg,
            clips_dir,
            failed_dir,
            conn: Mutex::new(conn),
            state: Mutex::new(RuntimeState::default()),
            loopback_http,
            remote_http,
        };
        queue.recover_on_startup()?;
        Ok(queue)
    }

    /// Recover any `.partial` files left behind by a crash and discard incomplete `.tmp` files.
    pub fn recover_on_startup(&self) -> Result<usize, QueueError> {
        let conn = self.conn.lock().unwrap();
        let mut recovered = 0usize;
        // A crash can leave any of the three names. Only a complete, verified
        // write with a saved binding can become uploadable.
        let mut stmt = conn.prepare(
            "SELECT recording_id, file_rel_path, byte_len, pcm_sha256 FROM queue_items WHERE state='writing'",
        )?;
        let writes = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, u64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        for (id, rel, len, digest) in writes {
            let path = self.clips_dir.join(rel);
            let mut complete = false;
            for candidate in [
                path.clone(),
                path.with_extension("pcm.partial"),
                path.with_extension("pcm.tmp"),
            ] {
                let meta = match candidate.symlink_metadata() {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                };
                if meta.is_file()
                    && meta.len() == len
                    && len <= MAX_CLIP_BYTES as u64
                    && hex::encode(Sha256::digest(fs::read(&candidate)?)) == digest
                {
                    if candidate != path {
                        fs::rename(candidate, &path)?;
                    }
                    complete = true;
                }
                break;
            }
            if complete {
                conn.execute(
                    "UPDATE queue_items SET state='pending' WHERE recording_id=?",
                    [&id],
                )?;
                recovered += 1;
            } else {
                conn.execute("UPDATE queue_items SET state='failed', last_error='interrupted PCM write' WHERE recording_id=?", [&id])?;
            }
        }
        for entry in fs::read_dir(&self.clips_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_dir() {
                continue;
            }
            for file in fs::read_dir(&path)? {
                let file = file?;
                if !file.file_type()?.is_file() {
                    continue;
                }
                let fp = file.path();
                let Some(name) = fp.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.ends_with(".tmp") {
                    let _ = fs::remove_file(&fp);
                } else if let Some(final_name) = name.strip_suffix(".partial") {
                    let dst = path.join(final_name);
                    if dst.exists() {
                        let _ = fs::remove_file(&fp);
                    } else {
                        fs::rename(&fp, &dst)?;
                        recovered += 1;
                    }
                }
            }
        }
        Ok(recovered)
    }

    fn partition_name(target_url: &str, instance_id: &str, cred_fp: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(target_url.as_bytes());
        hasher.update(b"\n");
        hasher.update(instance_id.as_bytes());
        hasher.update(b"\n");
        hasher.update(cred_fp.as_bytes());
        hex::encode(&hasher.finalize()[..16])
    }

    // One extra pending budget lets a full hour of new capture coexist with
    // an hour of retained failures at defaults. Never evict unsent PCM.
    fn max_retained_bytes(&self) -> u64 {
        self.cfg.max_bytes.saturating_mul(2)
    }

    fn check_capacity(&self, conn: &Connection, bytes: u64) -> Result<(), QueueError> {
        let (count, active, retained): (u64, u64, u64) = conn.query_row(
            "SELECT COUNT(*) FILTER (WHERE state IN ('pending','retryable','writing')),
                COALESCE(SUM(byte_len) FILTER (WHERE state IN ('pending','retryable','writing')), 0),
                COALESCE(SUM(byte_len), 0) FROM queue_items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if count >= self.cfg.max_clips as u64
            || active.saturating_add(bytes) > self.cfg.max_bytes
            || retained.saturating_add(bytes) > self.max_retained_bytes()
        {
            return Err(QueueError::QueueFull);
        }
        Ok(())
    }

    pub(crate) fn check_capture_capacity(&self, bytes: u64) -> Result<(), QueueError> {
        self.check_capacity(&self.conn.lock().unwrap(), bytes)
    }

    /// Persist a PCM chunk bound strictly to `target` and `session_id`.
    /// Journal the binding first, then publish the synced PCM before enabling upload.
    pub fn enqueue(
        &self,
        target: &TargetBinding,
        session_id: &str,
        recording_id: &str,
        recorded_at_ms: i64,
        pcm: &[u8],
        now_ms: i64,
    ) -> Result<QueueItem, QueueError> {
        self.enqueue_clip(target, session_id, recording_id, recorded_at_ms, pcm, now_ms, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue_clip(
        &self,
        target: &TargetBinding,
        session_id: &str,
        recording_id: &str,
        recorded_at_ms: i64,
        pcm: &[u8],
        now_ms: i64,
        manual_flush: bool,
    ) -> Result<QueueItem, QueueError> {
        if !is_valid_recording_id(recording_id) {
            return Err(QueueError::InvalidClip(
                "recording_id must be 24 lowercase hex chars".into(),
            ));
        }
        if (pcm.is_empty() && !manual_flush) || pcm.len() % SAMPLE_WIDTH != 0 || pcm.len() > MAX_CLIP_BYTES {
            return Err(QueueError::InvalidClip(format!(
                "PCM length {} must be even and in 2..={MAX_CLIP_BYTES}",
                pcm.len()
            )));
        }
        if recorded_at_ms < MIN_RECORDED_AT_MS || recorded_at_ms > now_ms + 120_000 {
            return Err(QueueError::InvalidClip(format!(
                "recorded_at_ms {recorded_at_ms} is outside accepted bounds"
            )));
        }
        if target.server_url.is_empty() || target.instance_id.is_empty() {
            return Err(QueueError::InvalidClip(
                "target binding must include server_url and instance_id".into(),
            ));
        }

        // Serialize reservation across independent host/CLI connections too.
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Idempotent replay of the exact same recording_id already queued.
        if let Some(existing) = tx.query_row(
            "SELECT recording_id, target_url, instance_id, credential_fingerprint, session_id,
                    recorded_at_ms, byte_len, state, attempts, next_retry_at_ms, last_error, file_rel_path, created_at_ms
             FROM queue_items WHERE recording_id = ?",
            params![recording_id],
            row_to_item,
        ).optional()? {
            if !matches!(existing.state.as_str(), "pending" | "retryable")
                || existing.target_url != target.server_url
                || existing.instance_id != target.instance_id
                || existing.credential_fingerprint != target.credential_fingerprint
                || existing.recorded_at_ms != recorded_at_ms
                || existing.session_id != session_id
                || fs::read(self.clips_dir.join(&existing.file_rel_path))? != pcm
            {
                return Err(QueueError::InvalidClip("conflicting recording_id".into()));
            }
            return Ok(existing);
        }

        self.check_capacity(&tx, pcm.len() as u64)?;

        let partition = Self::partition_name(
            &target.server_url,
            &target.instance_id,
            &target.credential_fingerprint,
        );
        let part_dir = self.clips_dir.join(&partition);
        fs::create_dir_all(&part_dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&part_dir, fs::Permissions::from_mode(0o700));
        }

        let filename = format!("{recorded_at_ms}-{recording_id}.pcm");
        let file_rel = format!("{partition}/{filename}");
        let final_path = self.clips_dir.join(&file_rel);
        let partial_path = part_dir.join(format!("{filename}.partial"));
        let tmp_path = part_dir.join(format!("{filename}.tmp"));

        if final_path.try_exists()? || partial_path.try_exists()? || tmp_path.try_exists()? {
            return Err(QueueError::InvalidClip(
                "recording path already exists".into(),
            ));
        }
        let byte_len = pcm.len() as u64;
        tx.execute(
            "INSERT INTO queue_items (
                recording_id, target_url, instance_id, credential_fingerprint, session_id,
                recorded_at_ms, byte_len, state, attempts, next_retry_at_ms, last_error,
                file_rel_path, created_at_ms, pcm_sha256, manual_flush
            ) VALUES (?, ?, ?, ?, ?, ?, ?, 'writing', 0, 0, NULL, ?, ?, ?, ?)",
            params![
                recording_id,
                target.server_url,
                target.instance_id,
                target.credential_fingerprint,
                session_id,
                recorded_at_ms,
                byte_len as i64,
                file_rel,
                now_ms,
                hex::encode(Sha256::digest(pcm)),
                manual_flush,
            ],
        )?;

        tx.commit()?;

        if let Err(err) = File::create_new(&tmp_path).and_then(|mut f| {
            f.write_all(pcm)?;
            f.sync_all()
        }) {
            if err.kind() != std::io::ErrorKind::AlreadyExists {
                let _ = fs::remove_file(&tmp_path);
            }
            // A failed write must not hold quota until the next startup.
            conn.execute(
                "DELETE FROM queue_items WHERE recording_id=? AND state='writing'",
                [recording_id],
            )?;
            return Err(QueueError::Io(err));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp_path, &partial_path)?;
        fs::rename(&partial_path, &final_path)?;

        conn.execute(
            "UPDATE queue_items SET state='pending' WHERE recording_id=?",
            [recording_id],
        )?;

        Ok(QueueItem {
            recording_id: recording_id.to_string(),
            target_url: target.server_url.clone(),
            instance_id: target.instance_id.clone(),
            credential_fingerprint: target.credential_fingerprint.clone(),
            session_id: session_id.to_string(),
            recorded_at_ms,
            byte_len,
            state: "pending".to_string(),
            attempts: 0,
            next_retry_at_ms: 0,
            last_error: None,
            file_rel_path: file_rel,
            created_at_ms: now_ms,
        })
    }

    pub fn list_pending(&self) -> Result<Vec<QueueItem>, QueueError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT recording_id, target_url, instance_id, credential_fingerprint, session_id,
                    recorded_at_ms, byte_len, state, attempts, next_retry_at_ms, last_error, file_rel_path, created_at_ms
             FROM queue_items WHERE state IN ('pending','retryable') ORDER BY recorded_at_ms, created_at_ms, rowid",
        )?;
        let rows = stmt.query_map([], row_to_item)?;
        let mut items = Vec::new();
        for r in rows {
            items.push(r?);
        }
        Ok(items)
    }

    pub fn list_failed(&self) -> Result<Vec<QueueItem>, QueueError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT recording_id, target_url, instance_id, credential_fingerprint, session_id,
                    recorded_at_ms, byte_len, state, attempts, next_retry_at_ms, last_error, file_rel_path, created_at_ms
             FROM queue_items WHERE state='failed' ORDER BY recorded_at_ms ASC",
        )?;
        let rows = stmt.query_map([], row_to_item)?;
        let mut items = Vec::new();
        for r in rows {
            items.push(r?);
        }
        Ok(items)
    }

    pub fn status(&self) -> Result<QueueStatus, QueueError> {
        self.status_for_target(None)
    }

    /// Read both counts in one SQLite snapshot, including during a target switch.
    pub fn status_for_target(
        &self,
        target: Option<&TargetBinding>,
    ) -> Result<QueueStatus, QueueError> {
        let conn = self.conn.lock().unwrap();
        let (pending, pending_bytes, failed, retained_bytes, current_outstanding) =
            conn.query_row(
                "SELECT COUNT(*) FILTER (WHERE state IN ('pending','retryable')),
                    COALESCE(SUM(byte_len) FILTER (WHERE state IN ('pending','retryable')), 0),
                    COUNT(*) FILTER (WHERE state='failed'),
                    COALESCE(SUM(byte_len), 0),
                    COUNT(*) FILTER (WHERE state IN ('pending','retryable') AND
                        target_url=? AND instance_id=? AND credential_fingerprint=?)
                 FROM queue_items",
                params![
                    target.map(|t| &t.server_url),
                    target.map(|t| &t.instance_id),
                    target.map(|t| &t.credential_fingerprint)
                ],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ))
                },
            )?;
        let st = self.state.lock().unwrap();
        Ok(QueueStatus {
            current_outstanding,
            total_outstanding: pending,
            pending,
            pending_bytes,
            max_bytes: self.cfg.max_bytes,
            retained_bytes,
            max_retained_bytes: self.max_retained_bytes(),
            failed,
            paused_reason: st.paused_reason.clone(),
            last_error: st.last_error.clone().or_else(|| {
                (failed > 0).then(|| format!("{failed} 段录音未上传，请检查本机失败记录"))
            }),
        })
    }

    pub fn clear_pause(&self) {
        *self.state.lock().unwrap() = RuntimeState::default();
    }

    pub fn pause(&self, reason: QueuePauseReason, message: impl Into<String>) {
        let mut st = self.state.lock().unwrap();
        st.explicitly_paused = true;
        st.paused_reason = Some(reason);
        st.last_error = Some(message.into());
    }

    fn binding_key(target: &TargetBinding) -> String {
        Self::partition_name(
            &target.server_url,
            &target.instance_id,
            &target.credential_fingerprint,
        )
    }

    fn pause_binding(
        &self,
        target: &TargetBinding,
        reason: QueuePauseReason,
        message: impl Into<String>,
    ) {
        let mut st = self.state.lock().unwrap();
        st.paused_bindings.insert(Self::binding_key(target));
        st.paused_reason = Some(reason);
        st.last_error = Some(message.into());
    }

    // The host and CLI open separate queue connections. Do not hold SQLite
    // transactions over HTTP, or the recorder could no longer enqueue audio.
    fn lock_delivery(&self) -> Result<DeliveryGuard, QueueError> {
        let file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.cfg.root_dir.join("delivery.lock"))?;
        file.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => QueueError::Busy,
            std::fs::TryLockError::Error(e) => QueueError::Io(e),
        })?;
        Ok(DeliveryGuard(file))
    }

    /// Local-only, after confirming this exact snapshot. A stale selection
    /// must never refer to the new occupant of a list position.
    pub fn discard_pending(&self, selected: &QueueItem) -> Result<(), QueueError> {
        let _delivery = self.lock_delivery()?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = tx.query_row(
            "SELECT recording_id, target_url, instance_id, credential_fingerprint, session_id,
                    recorded_at_ms, byte_len, state, attempts, next_retry_at_ms, last_error, file_rel_path, created_at_ms
             FROM queue_items WHERE recording_id=? AND state IN ('pending','retryable')",
            [&selected.recording_id], row_to_item,
        ).optional()?;
        if current.as_ref() != Some(selected) || !is_valid_recording_id(&selected.recording_id) {
            return Err(QueueError::Changed);
        }
        let partition = Self::partition_name(
            &selected.target_url,
            &selected.instance_id,
            &selected.credential_fingerprint,
        );
        let name = format!("{}-{}.pcm", selected.recorded_at_ms, selected.recording_id);
        let dir = self.clips_dir.join(&partition);
        if selected.file_rel_path != format!("{partition}/{name}")
            || dir.symlink_metadata()?.is_symlink()
        {
            return Err(QueueError::Changed);
        }
        tx.execute(
            "DELETE FROM queue_items WHERE recording_id=?",
            [&selected.recording_id],
        )?;
        fs::remove_file(dir.join(name))?;
        tx.commit()?;
        Ok(())
    }

    /// Flush pending chunks strictly belonging to `target`!
    /// Chunks bound to ANY OTHER `(target_url, instance_id, credential_fingerprint)` are skipped
    /// untouched so target switching can never misdeliver audio.
    pub async fn flush_for_target(
        &self,
        target: &TargetBinding,
        secrets: &dyn SecretStore,
        now_ms: i64,
    ) -> Result<UploadOutcome, QueueError> {
        let _delivery = self.lock_delivery()?;
        let items = self.pending_for_target(target, now_ms)?;
        self.flush_selected(target, secrets, now_ms, items, None)
            .await
    }

    pub(crate) async fn flush_due_for_target(
        &self,
        target: &TargetBinding,
        secrets: &dyn SecretStore,
        now_ms: i64,
        allowed: impl Fn() -> bool + Sync,
    ) -> Result<Option<UploadOutcome>, QueueError> {
        // Resolve the exact binding and deadlines before touching the keychain.
        let _delivery = self.lock_delivery()?;
        let items = self.pending_for_target(target, now_ms)?;
        let key = Self::binding_key(target);
        let can_send = || {
            if !allowed() {
                return false;
            }
            let st = self.state.lock().unwrap();
            !st.explicitly_paused && !st.paused_bindings.contains(&key)
        };
        if items.is_empty() || !can_send() {
            return Ok(None);
        }
        self.flush_selected(target, secrets, now_ms, items, Some(&can_send))
            .await
            .map(Some)
    }

    async fn flush_selected(
        &self,
        target: &TargetBinding,
        secrets: &dyn SecretStore,
        now_ms: i64,
        items: Vec<QueueItem>,
        automatic: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Result<UploadOutcome, QueueError> {
        let allowed = || automatic.is_none_or(|check| check());
        let mut outcome = UploadOutcome {
            uploaded: 0,
            failed_archived: 0,
            remaining: 0,
            paused_reason: None,
            last_error: None,
        };

        let token = secrets
            .get(&target.recording_secret_ref)
            .map_err(|e| QueueError::Secret(e.to_string()))?;
        let token = match token {
            Some(t) if !t.is_empty() && crate::credential_fingerprint(&t) == target.credential_fingerprint => t,
            _ => {
                // Allow unauthenticated loopback only if fingerprint explicitly indicates "none".
                if target.credential_fingerprint == "none" && crate::is_loopback_url(&target.server_url) {
                    String::new()
                } else {
                    let msg = "missing or changed recording credential in secret store";
                    self.pause_binding(target, QueuePauseReason::MissingCredential, msg);
                    outcome.paused_reason = Some(QueuePauseReason::MissingCredential);
                    outcome.last_error = Some(msg.to_string());
                    outcome.remaining = self.count_outstanding_for_target(target)?;
                    return Ok(outcome);
                }
            }
        };

        if items.is_empty() {
            outcome.remaining = self.count_outstanding_for_target(target)?;
            return Ok(outcome);
        }

        // Preflight GET /api/instance before uploading ANY chunk.
        let http = if crate::config::is_loopback_url(&target.server_url) {
            &self.loopback_http
        } else {
            &self.remote_http
        };
        let instance_url = format!("{}/api/instance", target.server_url);
        match http.get(&instance_url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                let live_id = body
                    .get("instance_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if live_id.is_empty() || live_id != target.instance_id {
                    let msg = format!(
                        "instance mismatch: expected {}, got {}",
                        target.instance_id,
                        if live_id.is_empty() { "<empty>" } else { live_id }
                    );
                    self.pause_binding(target, QueuePauseReason::InstanceMismatch, msg.clone());
                    outcome.paused_reason = Some(QueuePauseReason::InstanceMismatch);
                    outcome.last_error = Some(msg);
                    outcome.remaining = self.count_outstanding_for_target(target)?;
                    return Ok(outcome);
                }
            }
            Ok(resp) => {
                let msg = format!("instance preflight returned HTTP {}", resp.status().as_u16());
                self.bump_backoff(&items[0], now_ms, &msg)?;
                outcome.last_error = Some(msg);
                outcome.remaining = self.count_outstanding_for_target(target)?;
                return Ok(outcome);
            }
            Err(e) => {
                let msg = format!("instance preflight unreachable: {e}");
                self.bump_backoff(&items[0], now_ms, &msg)?;
                outcome.last_error = Some(msg);
                outcome.remaining = self.count_outstanding_for_target(target)?;
                return Ok(outcome);
            }
        }

        if !allowed() {
            outcome.remaining = self.count_outstanding_for_target(target)?;
            return Ok(outcome);
        }
        {
            let mut st = self.state.lock().unwrap();
            if automatic.is_none() {
                st.paused_bindings.remove(&Self::binding_key(target));
                st.explicitly_paused = false;
            }
            st.paused_reason = None;
            st.last_error = None;
        }

        for item in items {
            let file_path = self.clips_dir.join(&item.file_rel_path);
            let pcm = match fs::read(&file_path) {
                Ok(bytes) => bytes,
                Err(e) => {
                    let msg = format!("failed reading queued clip: {e}");
                    self.archive_failed(&item, &msg)?;
                    outcome.failed_archived += 1;
                    outcome.last_error = Some(msg);
                    continue;
                }
            };

            let (expected, manual_flush): (Option<String>, bool) = self.conn.lock().unwrap().query_row(
                "SELECT pcm_sha256, manual_flush FROM queue_items WHERE recording_id=?",
                [&item.recording_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if pcm.len() as u64 != item.byte_len
                || expected.is_some_and(|digest| digest != hex::encode(Sha256::digest(&pcm)))
            {
                let msg = "queued recording integrity check failed";
                self.archive_failed(&item, msg)?;
                outcome.failed_archived += 1;
                outcome.last_error = Some(msg.into());
                continue;
            }

            // Target or authorization may have changed during preflight or a previous POST.
            if !token.is_empty()
                && secrets
                    .get(&target.recording_secret_ref)
                    .map_err(|e| QueueError::Secret(e.to_string()))?
                    .as_deref()
                    != Some(token.as_str())
            {
                let msg = "missing or changed recording credential in secret store";
                self.pause_binding(target, QueuePauseReason::MissingCredential, msg);
                outcome.paused_reason = Some(QueuePauseReason::MissingCredential);
                outcome.last_error = Some(msg.into());
                break;
            }
            let mut req = http
                .post(format!("{}/api/recordings", target.server_url))
                .header("content-type", "application/octet-stream")
                .header("recording-id", &item.recording_id)
                .header("recorded-at-ms", item.recorded_at_ms.to_string())
                .header("device-now-ms", now_ms.to_string())
                .header(INSTANCE_HEADER, &item.instance_id)
                .header(LEGACY_INSTANCE_HEADER, &item.instance_id)
                .header("x-device-id", &target.device_name)
                .body(pcm);
            if manual_flush {
                req = req.header("recording-flush", "1");
            }

            if !token.is_empty() {
                req = req.bearer_auth(&token);
            }

            if !allowed() {
                break;
            }
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    let msg = format!("upload network error: {e}");
                    self.bump_backoff(&item, now_ms, &msg)?;
                    outcome.last_error = Some(msg);
                    break;
                }
            };

            let status = resp.status();
            let err_header = resp
                .headers()
                .get(ERROR_HEADER)
                .or_else(|| resp.headers().get("x-memophin-error"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            if status == reqwest::StatusCode::NO_CONTENT {
                // A failed unlink must not turn retained audio into unaccounted disk use.
                if let Err(e) = fs::remove_file(&file_path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        self.bump_backoff(&item, now_ms, &e.to_string())?;
                        return Err(e.into());
                    }
                }
                self.delete_row(&item.recording_id)?;
                outcome.uploaded += 1;
                continue;
            }

            let body_text = resp.text().await.unwrap_or_default();
            let json_code = serde_json::from_str::<serde_json::Value>(&body_text)
                .ok()
                .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(ToString::to_string))
                .unwrap_or_default();
            let code = if !json_code.is_empty() {
                json_code
            } else {
                err_header
            };

            // Critical: HTTP 409 instance_mismatch MUST pause and preserve clip!
            if status == reqwest::StatusCode::CONFLICT && code == "instance_mismatch" {
                let msg = "server reported instance_mismatch; queue paused to prevent misdelivery";
                self.pause_binding(target, QueuePauseReason::InstanceMismatch, msg);
                outcome.paused_reason = Some(QueuePauseReason::InstanceMismatch);
                outcome.last_error = Some(msg.to_string());
                break;
            }

            if matches!(status.as_u16(), 400 | 409 | 413) {
                let msg = if code.is_empty() {
                    format!("server rejected clip (HTTP {})", status.as_u16())
                } else {
                    format!("server rejected clip ({code})")
                };
                self.archive_failed(&item, &msg)?;
                outcome.failed_archived += 1;
                outcome.last_error = Some(msg);
                continue;
            }

            if status == reqwest::StatusCode::UNAUTHORIZED {
                let msg = "recording authorization expired or revoked (HTTP 401)";
                self.pause_binding(target, QueuePauseReason::Unauthorized, msg);
                outcome.paused_reason = Some(QueuePauseReason::Unauthorized);
                outcome.last_error = Some(msg.to_string());
                break;
            }

            if status == reqwest::StatusCode::FORBIDDEN {
                let msg = "recording token lacks upload permission or device revoked (HTTP 403)";
                self.pause_binding(target, QueuePauseReason::Forbidden, msg);
                outcome.paused_reason = Some(QueuePauseReason::Forbidden);
                outcome.last_error = Some(msg.to_string());
                break;
            }

            if code == "recording_paused" {
                let msg = "server paused listening";
                if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                    // The center can resume this source without a local binding change.
                    self.bump_backoff(&item, now_ms, msg)?;
                } else {
                    self.pause_binding(target, QueuePauseReason::RecordingPaused, msg);
                }
                outcome.paused_reason = Some(QueuePauseReason::RecordingPaused);
                outcome.last_error = Some(msg.to_string());
                break;
            }

            if code == "recording_disabled" {
                let msg = "server disabled capture_http";
                if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
                    self.bump_backoff(&item, now_ms, msg)?;
                } else {
                    self.pause_binding(target, QueuePauseReason::RecordingDisabled, msg);
                }
                outcome.paused_reason = Some(QueuePauseReason::RecordingDisabled);
                outcome.last_error = Some(msg.to_string());
                break;
            }

            let msg = format!(
                "temporary upload failure (HTTP {}{})",
                status.as_u16(),
                if code.is_empty() {
                    String::new()
                } else {
                    format!(", {code}")
                }
            );
            self.bump_backoff(&item, now_ms, &msg)?;
            outcome.last_error = Some(msg);
            break;
        }

        outcome.remaining = self.count_outstanding_for_target(target)?;
        Ok(outcome)
    }

    pub fn backoff_delay_ms(&self, attempts: u32) -> u64 {
        let shift = attempts.min(10);
        let mult = 1u64 << shift;
        self.cfg
            .base_backoff_ms
            .saturating_mul(mult)
            .min(self.cfg.max_backoff_ms)
    }

    fn pending_for_target(
        &self,
        target: &TargetBinding,
        now_ms: i64,
    ) -> Result<Vec<QueueItem>, QueueError> {
        let conn = self.conn.lock().unwrap();
        // Existing retryable rows use the same files, order and deadlines as
        // pending rows. Do not rewrite the journal or bypass a deferred head.
        let mut stmt = conn.prepare(
            "SELECT recording_id, target_url, instance_id, credential_fingerprint, session_id,
                    recorded_at_ms, byte_len, state, attempts, next_retry_at_ms, last_error, file_rel_path, created_at_ms
             FROM queue_items
             WHERE state IN ('pending','retryable')
               AND target_url = ?
               AND instance_id = ?
               AND credential_fingerprint = ?
             ORDER BY recorded_at_ms, created_at_ms, rowid",
        )?;
        let rows = stmt.query_map(
            params![
                target.server_url,
                target.instance_id,
                target.credential_fingerprint
            ],
            row_to_item,
        )?;
        let mut items = Vec::new();
        for row in rows {
            let item = row?;
            if item.next_retry_at_ms > now_ms {
                break;
            }
            items.push(item);
        }
        Ok(items)
    }

    fn count_outstanding_for_target(&self, target: &TargetBinding) -> Result<usize, QueueError> {
        let conn = self.conn.lock().unwrap();
        let cnt: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_items
             WHERE state IN ('pending','retryable')
               AND target_url = ?
               AND instance_id = ?
               AND credential_fingerprint = ?",
            params![
                target.server_url,
                target.instance_id,
                target.credential_fingerprint
            ],
            |r| r.get(0),
        )?;
        Ok(cnt.max(0) as usize)
    }

    fn bump_backoff(
        &self,
        item: &QueueItem,
        now_ms: i64,
        error: &str,
    ) -> Result<(), QueueError> {
        let next_retry = now_ms.saturating_add(self.backoff_delay_ms(item.attempts) as i64);
        self.conn.lock().unwrap().execute(
            "UPDATE queue_items SET attempts=?, next_retry_at_ms=?, last_error=? WHERE recording_id=?",
            params![item.attempts.saturating_add(1), next_retry, error, item.recording_id],
        )?;
        self.state.lock().unwrap().last_error = Some(error.to_string());
        Ok(())
    }

    fn archive_failed(&self, item: &QueueItem, error: &str) -> Result<(), QueueError> {
        let src = self.clips_dir.join(&item.file_rel_path);
        let dst_name = format!("{}-{}.pcm", item.recorded_at_ms, item.recording_id);
        let dst = self.failed_dir.join(&dst_name);
        if src.exists() {
            fs::rename(&src, &dst)?;
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE queue_items SET state = 'failed', last_error = ?, file_rel_path = ?
             WHERE recording_id = ?",
            params![error, dst_name, item.recording_id],
        )?;
        tracing::warn!(
            reason = error,
            "recording not uploaded; check the local failed queue"
        );
        // The pending quota limits new capture. A rejection is not a receipt,
        // so never reclaim disk by evicting older unsent audio.
        Ok(())
    }

    fn delete_row(&self, recording_id: &str) -> Result<(), QueueError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM queue_items WHERE recording_id = ?",
            params![recording_id],
        )?;
        Ok(())
    }
}

fn row_to_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<QueueItem> {
    Ok(QueueItem {
        recording_id: r.get(0)?,
        target_url: r.get(1)?,
        instance_id: r.get(2)?,
        credential_fingerprint: r.get(3)?,
        session_id: r.get(4)?,
        recorded_at_ms: r.get(5)?,
        byte_len: r.get::<_, i64>(6)?.max(0) as u64,
        state: r.get(7)?,
        attempts: r.get::<_, i64>(8)?.max(0) as u32,
        next_retry_at_ms: r.get(9)?,
        last_error: r.get(10)?,
        file_rel_path: r.get(11)?,
        created_at_ms: r.get(12)?,
    })
}
