//! SQLite store compatible with legacy Python Memophin / MemoBaton schema v38.

use crate::access::{normalize_allowed_sources, ReadPolicy, SourceFilter};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, params_from_iter, types::Value as SqlValue, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[path = "handoff.rs"]
pub mod handoff;

#[path = "voice_scenes.rs"]
pub(crate) mod voice_scenes;
#[path = "voice_history.rs"]
pub mod voice_history;

pub const SCHEMA_VERSION: i32 = 38;
pub const KV_INSTANCE_ID: &str = "core.instance_id";
pub const KV_TOKEN_PAUSED_PREFIX: &str = "token.paused.";
pub const KV_AGENT_ACCESS: &str = "access.agents";
pub const KV_REQUIRE_TOKEN: &str = "access.require_token";
pub const KV_LLM_CONFIG: &str = "llm.config";
pub const KV_LLM_BACKUP_CONFIG: &str = "llm.backup_config";
pub const KV_ORGANIZER_WATERMARKS: &str = "organizer.watermarks";
pub const KV_TODOS: &str = "core.todos";
pub const KV_TOKEN_SOURCES_PREFIX: &str = "token.sources.";

pub const SOURCE_KINDS_SQL: &str = "('device', 'mic', 'file', 'agent', 'system')";
pub const MEMORY_KINDS_SQL: &str = "('summary', 'conversation', 'observation', 'profile', 'activity')";

const INIT_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS sources (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('device', 'mic', 'file', 'agent', 'system'))
);

CREATE TABLE IF NOT EXISTS audio (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id),
    path TEXT NOT NULL,
    started_at TEXT NOT NULL,
    duration_s REAL NOT NULL,
    voice_source TEXT NOT NULL DEFAULT '',
    keep INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS recording_receipts (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    recording_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    pcm_sha256 TEXT,
    created_at TEXT NOT NULL DEFAULT '',
    audio_id INTEGER,
    deleted_at TEXT,
    PRIMARY KEY (source_id, recording_id)
);

CREATE TABLE IF NOT EXISTS audio_transcription_queue (
    audio_id INTEGER PRIMARY KEY REFERENCES audio(id) ON DELETE CASCADE,
    source_id INTEGER NOT NULL REFERENCES sources(id),
    started_at TEXT NOT NULL,
    ended_at TEXT NOT NULL,
    queued_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS audio_transcription_queue_source
    ON audio_transcription_queue(source_id, started_at, audio_id);

CREATE TABLE IF NOT EXISTS transcription_failures (
    audio_id INTEGER PRIMARY KEY REFERENCES audio(id) ON DELETE CASCADE,
    failed_at TEXT NOT NULL,
    stage TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS segments (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id),
    audio_id INTEGER REFERENCES audio(id) ON DELETE SET NULL,
    started_at TEXT NOT NULL,
    ended_at TEXT NOT NULL,
    language TEXT,
    text TEXT NOT NULL,
    speaker TEXT CHECK (speaker IN ('me', 'other')),
    speaker_label TEXT,
    speaker_confirmed INTEGER NOT NULL DEFAULT 0,
    heard_by TEXT
);

CREATE TABLE IF NOT EXISTS segment_audio_spans (
    segment_id INTEGER NOT NULL REFERENCES segments(id) ON DELETE CASCADE,
    audio_id INTEGER NOT NULL REFERENCES audio(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    offset_ms INTEGER NOT NULL,
    duration_ms INTEGER NOT NULL,
    PRIMARY KEY (segment_id, audio_id)
);

CREATE INDEX IF NOT EXISTS segment_audio_spans_audio
    ON segment_audio_spans(audio_id);

CREATE VIRTUAL TABLE IF NOT EXISTS segments_fts USING fts5(
    text, content='segments', content_rowid='id', tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS segments_ai AFTER INSERT ON segments BEGIN
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TRIGGER IF NOT EXISTS segments_ad AFTER DELETE ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;

CREATE TRIGGER IF NOT EXISTS segments_au AFTER UPDATE OF text ON segments BEGIN
    INSERT INTO segments_fts(segments_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TABLE IF NOT EXISTS memories (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources(id),
    created_at TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('summary', 'conversation', 'observation', 'profile', 'activity')),
    text TEXT NOT NULL,
    covers_from TEXT,
    covers_to TEXT,
    confidence REAL,
    title TEXT,
    details TEXT,
    edited_at TEXT,
    edited_by TEXT
);

CREATE VIRTUAL TABLE IF NOT EXISTS memories_fts USING fts5(
    text, content='memories', content_rowid='id', tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS memories_ai AFTER INSERT ON memories BEGIN
    INSERT INTO memories_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TRIGGER IF NOT EXISTS memories_ad AFTER DELETE ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;

CREATE TRIGGER IF NOT EXISTS memories_au AFTER UPDATE OF text ON memories BEGIN
    INSERT INTO memories_fts(memories_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO memories_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TABLE IF NOT EXISTS tokens (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    hash TEXT NOT NULL UNIQUE,
    scopes TEXT NOT NULL,
    created_at TEXT NOT NULL,
    revoked_at TEXT,
    client TEXT NOT NULL DEFAULT '',
    via TEXT NOT NULL DEFAULT '',
    created_by TEXT NOT NULL DEFAULT '',
    secret TEXT,
    display_name TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS app_kv (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS runtime_status (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

#[derive(Debug, Clone)]
pub enum StoreError {
    Sqlite(String),
    Io(String),
    ReadOnly,
    InvalidKind(String),
    InvalidGrant,
    LastOwnerToken,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            StoreError::Io(e) => write!(f, "io error: {e}"),
            StoreError::ReadOnly => write!(f, "database opened in read-only mode"),
            StoreError::InvalidGrant => write!(f, "invalid or conflicting token permissions"),
            StoreError::LastOwnerToken => {
                write!(f, "cannot remove owner scope from the last active owner token")
            }
            StoreError::InvalidKind(e) => write!(f, "invalid source kind: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        StoreError::Sqlite(value.to_string())
    }
}

impl From<std::io::Error> for StoreError {
    fn from(value: std::io::Error) -> Self {
        StoreError::Io(value.to_string())
    }
}

/// UTC ISO 8601 string with millisecond precision matching Python `timeutil.to_iso`.
/// Example: `2026-12-24T07:00:00.123+00:00`.
pub fn to_iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, false)
}

/// UTC ISO 8601 string with second precision matching Python `timeutil.to_user_iso`.
pub fn to_user_iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, false)
}

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// Generate a cryptographically random bearer token: `lk_<64 lowercase hex chars>`.
pub fn mint_token() -> String {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).expect("CSPRNG failure generating token");
    format!("lk_{}", hex::encode(buf))
}

/// Generate a cryptographically random UUID v4 string.
pub fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("CSPRNG failure generating UUID");
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // variant RFC 4122
    format!(
        "{}-{}-{}-{}-{}",
        hex::encode(&b[0..4]),
        hex::encode(&b[4..6]),
        hex::encode(&b[6..8]),
        hex::encode(&b[8..10]),
        hex::encode(&b[10..16])
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRecord {
    pub id: i64,
    pub name: String,
    pub scopes: Vec<String>,
    pub client: String,
    pub via: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
    pub display_name: String,
    pub allowed_sources: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairLocalResult {
    pub ready: bool,
    pub instance_id: String,
    pub console_token: String,
    pub recording_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingRecord {
    pub id: i64,
    pub source_id: i64,
    pub source: String,
    pub source_kind: String,
    pub path: String,
    pub started_at: String,
    pub duration_s: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedRecordingOutcome {
    pub ok: bool,
    pub id: i64,
    pub source: String,
    pub deleted_segments: usize,
    pub audio_file_deleted: bool,
    pub audio_file_missing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PurgedMemoryOutcome {
    pub ok: bool,
    pub deleted: bool,
    pub permanent: bool,
    pub id: String,
    pub deleted_segments: usize,
    pub deleted_audio: usize,
    pub audio_files_deleted: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordingReceiptState {
    pub digest: String,
    pub audio_id: Option<i64>,
    pub audio_path: Option<String>,
    pub deleted_at: Option<String>,
}

/// Validate a new recording destination inside `audio_dir`, even when the file does not yet exist.
/// Rejects path traversal, absolute paths, separators/backslashes, NUL bytes, and symlinks.
pub fn resolve_safe_new_audio_path(
    audio_dir: &Path,
    rel_path: &str,
) -> Result<PathBuf, &'static str> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.starts_with('/')
    {
        return Err("invalid audio path");
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(part) => clean.push(part),
            _ => return Err("path traversal rejected"),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("invalid audio path");
    }
    std::fs::create_dir_all(audio_dir).map_err(|_| "audio directory unavailable")?;
    let base_canon = audio_dir
        .canonicalize()
        .map_err(|_| "audio directory unavailable")?;
    let mut cursor = base_canon.clone();
    let parts: Vec<_> = clean.components().collect();
    for (idx, comp) in parts.iter().enumerate() {
        cursor.push(comp);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err("audio path is not a regular file");
                }
                let is_last = idx + 1 == parts.len();
                if is_last && !meta.file_type().is_file() {
                    return Err("audio path is not a regular file");
                }
                if !is_last && !meta.file_type().is_dir() {
                    return Err("audio path is not a directory");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("audio file unavailable"),
        }
    }
    if !cursor.starts_with(&base_canon) || cursor == base_canon {
        return Err("path traversal rejected");
    }
    Ok(cursor)
}

/// Validate and canonically resolve a recording's relative audio path inside `audio_dir`.
/// Returns `Ok(None)` when missing, and `Err(...)` on path traversal, symlinks, or non-regular files.
pub fn resolve_safe_audio_path(
    audio_dir: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, &'static str> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.starts_with('/')
    {
        return Err("invalid audio path");
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(part) => clean.push(part),
            _ => return Err("path traversal rejected"),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("invalid audio path");
    }
    let base_canon = match audio_dir.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("audio directory unavailable"),
    };
    let candidate = base_canon.join(&clean);
    let meta = match std::fs::symlink_metadata(&candidate) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("audio file unavailable"),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("audio path is not a regular file");
    }
    let canon = candidate
        .canonicalize()
        .map_err(|_| "audio file unavailable")?;
    if !canon.starts_with(&base_canon) || canon == base_canon {
        return Err("path traversal rejected");
    }
    Ok(Some(canon))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Principal {
    pub id: i64,
    pub name: String,
    pub scopes: Vec<String>,
    pub client: String,
    #[serde(default)]
    pub allowed_sources: Option<Vec<String>>,
}

impl Principal {
    pub fn shared_agent(&self) -> bool {
        self.scopes.iter().any(|s| s == "agent:shared")
    }

    /// 1. Projects (all projects + non-project Agent conversations).
    /// Compat: legacy `memory:read` maps to `project:read`; `memory:write` / `memory:report` map to `project:write`.
    /// Never grant read from a bare legacy `project:<id>` selector (write-only tokens also carried `project:<id>`).
    pub fn can_read_projects(&self) -> bool {
        self.is_owner()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "project:read" | "read" | "memory:read"))
    }

    pub fn can_write_projects(&self) -> bool {
        self.is_owner()
            || self.scopes.iter().any(|s| {
                matches!(s.as_str(), "project:write" | "write" | "memory:write")
                    || (self.shared_agent() && s == "memory:report")
            })
    }

    pub fn can_report(&self) -> bool {
        self.can_write_projects()
    }

    /// 2. Commitments & Todos (all project, personal, and voice todos/commitments).
    pub fn can_read_commitments(&self) -> bool {
        self.is_owner()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "commitments:read" | "read"))
    }

    pub fn can_write_commitments(&self) -> bool {
        self.is_owner()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "commitments:write" | "write"))
    }

    /// 3. Real-world Activity (unified voice timeline memories & recent focus, excluding `profile`).
    /// Never implied by `project:read` or plain legacy `memory:read`.
    pub fn can_read_activity(&self) -> bool {
        if self.is_owner() {
            return true;
        }
        if self
            .scopes
            .iter()
            .any(|s| matches!(s.as_str(), "activity:read" | "read"))
        {
            return true;
        }
        // Legacy read-compat: explicit `memory:read + memory:cross_source` (without narrow project:* lock)
        let has_legacy_cross = self.scopes.iter().any(|s| s == "memory:read")
            && self.scopes.iter().any(|s| s == "memory:cross_source")
            && !self
                .scopes
                .iter()
                .any(|s| s.starts_with("project:") && !matches!(s.as_str(), "project:read" | "project:write"));
        has_legacy_cross
    }

    pub fn can_write_activity(&self) -> bool {
        self.is_owner()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "activity:write" | "write"))
    }

    /// Raw transcript text (sub-switch under Real-world Activity). Audio files are NEVER exposed to Agents.
    pub fn can_read_transcripts(&self) -> bool {
        self.all_projects() || self.scopes.iter().any(|s| s == "transcript:read")
    }

    /// 4. Memory Profile (per-source `user_profile_facts`, synthesized `profile` summary, confirmed background notes).
    pub fn can_read_profile(&self) -> bool {
        self.is_owner()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "profile:read" | "read"))
    }

    pub fn can_write_profile(&self) -> bool {
        self.is_owner()
            || self
                .scopes
                .iter()
                .any(|s| matches!(s.as_str(), "profile:write" | "write"))
    }

    pub fn all_projects(&self) -> bool {
        self.is_owner() || self.scopes.iter().any(|s| s == "device:management")
    }

    pub fn explicit_project_ids(&self) -> Vec<&str> {
        if self.is_owner() {
            return Vec::new();
        }
        self.scopes
            .iter()
            .filter_map(|s| s.strip_prefix("project:"))
            .filter(|id| !id.is_empty() && *id != "read" && *id != "write")
            .collect()
    }

    pub fn allows_project(&self, project_id: &str) -> bool {
        if self.is_owner() {
            return true;
        }
        let explicit = self.explicit_project_ids();
        explicit.is_empty() || explicit.contains(&project_id)
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        if self.is_owner() || self.scopes.iter().any(|s| s == scope) {
            return true;
        }
        if scope.starts_with("project:") && !matches!(scope, "project:read" | "project:write") {
            return self.can_read_projects() || self.can_write_projects();
        }
        match scope {
            "read" => self.scopes.iter().any(|s| s == "read"),
            "project:read" | "memory:read" => self.can_read_projects(),
            "project:write" => self.can_write_projects(),
            "activity:read" => self.can_read_activity(),
            "activity:write" => self.can_write_activity(),
            "profile:read" => self.can_read_profile(),
            "profile:write" => self.can_write_profile(),
            "transcript:read" => self.can_read_transcripts(),
            "commitments:read" => self.can_read_commitments(),
            "commitments:write" => self.can_write_commitments(),
            "system:read" => self.can_read_system(),
            "admin" => self.scopes.iter().any(|s| s == "admin"),
            _ => false,
        }
    }

    pub fn is_owner(&self) -> bool {
        self.scopes.iter().any(|s| s == "owner" || s == "admin")
    }

    pub fn can_admin(&self) -> bool {
        self.is_owner()
    }

    /// Backwards-compatible memory read helper (true when caller has Project OR Activity OR Profile read).
    /// Callers MUST check `can_read_projects()`, `can_read_activity()`, or `can_read_profile()` for category isolation.
    pub fn can_read_memories(&self) -> bool {
        self.can_read_projects() || self.can_read_activity() || self.can_read_profile()
    }

    pub fn can_read_system(&self) -> bool {
        self.scopes.iter().any(|s| {
            matches!(
                s.as_str(),
                "owner"
                    | "admin"
                    | "read"
                    | "system:read"
                    | "project:read"
                    | "activity:read"
                    | "profile:read"
                    | "memory:read"
                    | "transcript:read"
                    | "commitments:read"
            )
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct FeedQuery {
    pub q: Option<String>,
    pub source: Option<String>,
    pub kind: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub date: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub enum FeedItem {
    Memory(MemoryItem),
    Segment(SegmentItem),
}

#[derive(Debug, Clone)]
pub struct FeedPage {
    pub items: Vec<FeedItem>,
    pub has_more: bool,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub search_mode: &'static str,
}

#[derive(Debug, Clone)]
pub struct DraftMemory {
    pub kind: String,
    pub text: String,
    pub title: Option<String>,
    pub details: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchCommitFailpoint {
    None,
    FailDraftAt(usize),
    FailWatermarkWrite,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryItem {
    pub id: i64,
    pub source: String,
    pub source_kind: String,
    pub created_at: String,
    pub kind: String,
    pub text: String,
    pub covers_from: Option<String>,
    pub covers_to: Option<String>,
    pub confidence: Option<f64>,
    pub title: Option<String>,
    pub details: Option<String>,
    pub edited_at: Option<String>,
    pub edited_by: Option<String>,
}

impl MemoryItem {
    /// Raw quotes and evidence IDs can also be embedded in organized results.
    pub fn apply_transcript_policy(&mut self, policy: &ReadPolicy) {
        if policy.can_read_transcripts && policy.can_read_admin {
            return;
        }
        self.details = self.details.as_deref().and_then(|raw| {
            let mut data = serde_json::from_str::<serde_json::Value>(raw).ok()?;
            let fields = data.as_object_mut()?;
            fields.remove("transcript_corrections");
            fields.remove("speaker_inferences");
            if policy.can_read_transcripts {
                return Some(data.to_string());
            }
            if fields.contains_key("my_todo_evidence") {
                fields.remove("my_todos");
            }
            for key in ["recordings", "segment_ids", "lines", "my_todo_evidence", "polished_transcript"] {
                fields.remove(key);
            }
            Some(data.to_string())
        });
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentItem {
    pub id: i64,
    pub source: String,
    pub source_kind: String,
    pub audio_id: Option<i64>,
    pub started_at: String,
    pub ended_at: String,
    pub language: Option<String>,
    pub text: String,
    pub speaker: Option<String>,
    pub speaker_label: Option<String>,
    #[serde(default)]
    pub speaker_confirmed: bool,
    #[serde(default)]
    pub text_corrected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_text: Option<String>,
    #[serde(default)]
    pub skipped: bool,
    pub has_audio: bool,
}

#[derive(Debug, Clone)]
pub struct PendingTranscription {
    pub audio_id: i64,
    pub source_id: i64,
    pub source_name: String,
    pub audio_path: String,
    pub started_at: String,
    pub ended_at: String,
    pub duration_s: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TableCounts {
    pub sources: i64,
    pub audio: i64,
    pub recording_receipts: i64,
    pub audio_transcription_queue: i64,
    pub transcription_failures: i64,
    pub segments: i64,
    pub memories: i64,
    pub tokens: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveRecordingOutcome {
    Saved { audio_id: i64 },
    Duplicate,
    Conflict,
}

pub struct Store {
    conn: Mutex<Connection>,
    pub(crate) center_snapshot_marker: Mutex<Option<(u64, i64)>>,
    pub(crate) center_snapshot_scans: std::sync::atomic::AtomicUsize,
    pub(crate) center_snapshot_memory_visits: std::sync::atomic::AtomicUsize,
    pub db_path: PathBuf,
    pub audio_dir: PathBuf,
    pub read_only: bool,
}

impl Store {
    /// Open or bootstrap `<data_dir>/memobaton.sqlite3`.
    ///
    /// In-place backward compatibility: if `memobaton.sqlite3` does NOT exist in
    /// `data_dir` and legacy `memophin.sqlite3` DOES exist, open `memophin.sqlite3`
    /// in-place rather than silently creating an empty database beside existing data.
    pub fn open(data_dir: impl AsRef<Path>, read_only: bool) -> Result<Self, StoreError> {
        let data_dir = data_dir.as_ref();
        let primary_db = data_dir.join(crate::DB_FILENAME);
        let legacy_db = data_dir.join(crate::LEGACY_DB_FILENAME);
        let db_path = if primary_db.exists() {
            primary_db
        } else if legacy_db.exists() {
            legacy_db
        } else {
            primary_db
        };
        let audio_dir = data_dir.join("audio");

        if !read_only {
            std::fs::create_dir_all(data_dir)?;
            std::fs::create_dir_all(&audio_dir)?;
        }

        let flags = if read_only {
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
        };

        let conn = Connection::open_with_flags(&db_path, flags)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;

        if !read_only {
            conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL;")?;
            let current_version: i32 =
                conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if current_version == 0 {
                // Fresh DB: create schema v38 compatible core tables.
                conn.execute_batch(INIT_SCHEMA_SQL)?;
                conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
            } else {
                // Existing DB (e.g. Python schema v38): only ensure app_kv / runtime_status exist
                // without altering existing table definitions or user_version.
                conn.execute_batch(
                    "CREATE TABLE IF NOT EXISTS app_kv (
                        key TEXT PRIMARY KEY,
                        value TEXT NOT NULL DEFAULT '',
                        updated_at TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS runtime_status (
                        key TEXT PRIMARY KEY,
                        value_json TEXT NOT NULL,
                        updated_at TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS transcription_failures (
                        audio_id INTEGER PRIMARY KEY REFERENCES audio(id) ON DELETE CASCADE,
                        failed_at TEXT NOT NULL,
                        stage TEXT NOT NULL
                    );",
                )?;
            }
            if has_table_inner(&conn, "recording_receipts") {
                if !handoff::has_column(&conn, "recording_receipts", "pcm_sha256")? {
                    conn.execute(
                        "ALTER TABLE recording_receipts ADD COLUMN pcm_sha256 TEXT",
                        [],
                    )?;
                }
                if !handoff::has_column(&conn, "recording_receipts", "audio_id")? {
                    conn.execute(
                        "ALTER TABLE recording_receipts ADD COLUMN audio_id INTEGER",
                        [],
                    )?;
                }
                if !handoff::has_column(&conn, "recording_receipts", "deleted_at")? {
                    conn.execute(
                        "ALTER TABLE recording_receipts ADD COLUMN deleted_at TEXT",
                        [],
                    )?;
                }
            }
            if has_table_inner(&conn, "segments") && handoff::has_column(&conn, "segments", "audio_id")? {
                conn.execute("CREATE INDEX IF NOT EXISTS segments_by_audio ON segments(audio_id)", [])?;
            }
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS recording_flushes (
                    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
                    event_id TEXT NOT NULL,
                    through_audio INTEGER NOT NULL REFERENCES audio(id) ON DELETE CASCADE,
                    pending INTEGER NOT NULL DEFAULT 1,
                    PRIMARY KEY(source_id,event_id)
                );
                CREATE INDEX IF NOT EXISTS pending_recording_flushes
                    ON recording_flushes(source_id,through_audio) WHERE pending=1;
                CREATE TABLE IF NOT EXISTS segment_edits (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    segment_id INTEGER NOT NULL,
                    previous_text TEXT NOT NULL,
                    new_text TEXT NOT NULL,
                    edited_by TEXT NOT NULL,
                    reason TEXT NOT NULL DEFAULT '',
                    edited_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS segment_edits_segment
                    ON segment_edits(segment_id, id DESC);
                CREATE TABLE IF NOT EXISTS segment_audio_spans (
                    segment_id INTEGER NOT NULL REFERENCES segments(id) ON DELETE CASCADE,
                    audio_id INTEGER NOT NULL REFERENCES audio(id) ON DELETE CASCADE,
                    seq INTEGER NOT NULL,
                    offset_ms INTEGER NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    PRIMARY KEY (segment_id, audio_id)
                );
                CREATE INDEX IF NOT EXISTS segment_audio_spans_audio
                    ON segment_audio_spans(audio_id);",
            )?;
            conn.execute_batch(handoff::SCHEMA)?;
            handoff::ensure_handoff_extras(&conn)?;
            crate::semantic::ensure_semantic_schema(&conn)?;
            crate::project_organizer::ensure_project_summary_schema(&conn)?;
            crate::ops::ensure_ops_schema(&conn)?;
            crate::profile::ensure_schema(&conn)?;
            handoff::ensure_soft_delete_schema(&conn)?;
            conn.execute_batch(crate::transcript_polish::SCHEMA)?;
            conn.execute_batch(voice_scenes::SCHEMA)?;
            conn.execute_batch(voice_history::SCHEMA)?;
            crate::pairing::ensure_pairing_schema(&conn)?;
            crate::centers::ensure_centers_schema(&conn)?;
            crate::center_sync::ensure_center_sync_schema(&conn)?;
            crate::center_organize::ensure_center_organize_schema(&conn)?;
            crate::resources::ensure_resources_schema(&conn)?;
            conn.execute(
                "INSERT OR IGNORE INTO app_kv(key, value, updated_at) VALUES('core.data_format_version', 'rust-v2', ?1)",
                params![to_iso(Utc::now())],
            )?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
            center_snapshot_marker: Mutex::new(None),
            center_snapshot_scans: std::sync::atomic::AtomicUsize::new(0),
            center_snapshot_memory_visits: std::sync::atomic::AtomicUsize::new(0),
            db_path,
            audio_dir,
            read_only,
        })
    }

    pub(crate) fn invalidate_center_snapshot_marker(&self) {
        *self.center_snapshot_marker.lock().unwrap() = None;
    }

    pub(crate) fn with_conn_mut_preserving_snapshot_marker<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let before_dv: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        let before = (conn.total_changes(), before_dv);
        let out = f(&mut conn)?;
        let after_dv: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        let after = (conn.total_changes(), after_dv);
        let mut guard = self.center_snapshot_marker.lock().unwrap();
        if *guard == Some(before) {
            *guard = Some(after);
        }
        Ok(out)
    }

    /// Run a closure with locked access to the underlying SQLite connection.
    pub fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
    }

    /// Run a closure with locked mutable access to the underlying SQLite connection.
    pub fn with_conn_mut<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        f(&mut conn)
    }

    pub fn schema_version(&self) -> Result<i32, StoreError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    pub fn journal_mode(&self) -> Result<String, StoreError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?)
    }

    pub fn counts(&self) -> Result<TableCounts, StoreError> {
        self.counts_for_policy(&ReadPolicy::anonymous_local())
    }

    pub fn counts_for_policy(&self, policy: &ReadPolicy) -> Result<TableCounts, StoreError> {
        let conn = self.conn.lock().unwrap();
        let src_filter = policy.resolve_source_filter(None);

        let count_scoped = |sql_base: &str, filter: &SourceFilter| -> i64 {
            if *filter == SourceFilter::DeniedEmpty {
                return 0;
            }
            let mut clauses: Vec<String> = Vec::new();
            let mut bind: Vec<SqlValue> = Vec::new();
            append_source_filter(filter, "s.name", &mut clauses, &mut bind);
            let sql = if clauses.is_empty() {
                sql_base.to_string()
            } else if sql_base.contains(" WHERE ") {
                format!("{sql_base} AND {}", clauses.join(" AND "))
            } else {
                format!("{sql_base} WHERE {}", clauses.join(" AND "))
            };
            conn.query_row(&sql, params_from_iter(bind), |r| r.get(0))
                .unwrap_or(0)
        };

        let has_mem_del = has_table_inner(&conn, "memory_deletions");
        let memories = if policy.can_read_memories {
            if has_mem_del {
                count_scoped(
                    "SELECT COUNT(*) FROM memories m JOIN sources s ON s.id = m.source_id WHERE NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)",
                    &src_filter,
                )
            } else {
                count_scoped(
                    "SELECT COUNT(*) FROM memories m JOIN sources s ON s.id = m.source_id",
                    &src_filter,
                )
            }
        } else {
            0
        };

        let (segments, audio, recording_receipts, audio_transcription_queue, transcription_failures) =
            if policy.can_read_transcripts {
                (
                    count_scoped(
                        "SELECT COUNT(*) FROM segments seg JOIN sources s ON s.id = seg.source_id",
                        &src_filter,
                    ),
                    count_scoped(
                        "SELECT COUNT(*) FROM audio a JOIN sources s ON s.id = a.source_id",
                        &src_filter,
                    ),
                    count_scoped(
                        "SELECT COUNT(*) FROM recording_receipts r JOIN sources s ON s.id = r.source_id",
                        &src_filter,
                    ),
                    count_scoped(
                        "SELECT COUNT(*) FROM audio_transcription_queue q JOIN sources s ON s.id = q.source_id",
                        &src_filter,
                    ),
                    count_scoped(
                        "SELECT COUNT(*) FROM transcription_failures tf JOIN audio a ON a.id = tf.audio_id JOIN sources s ON s.id = a.source_id",
                        &src_filter,
                    ),
                )
            } else {
                (0, 0, 0, 0, 0)
            };

        let sources = if policy.can_read_admin {
            conn.query_row("SELECT COUNT(*) FROM sources", [], |r| r.get(0))
                .unwrap_or(0)
        } else if policy.can_read_memories || policy.can_read_transcripts {
            count_scoped("SELECT COUNT(*) FROM sources s", &src_filter)
        } else {
            0
        };

        let tokens = if policy.can_read_admin {
            conn.query_row("SELECT COUNT(*) FROM tokens", [], |r| r.get(0))
                .unwrap_or(0)
        } else {
            0
        };

        Ok(TableCounts {
            sources,
            audio,
            recording_receipts,
            audio_transcription_queue,
            transcription_failures,
            segments,
            memories,
            tokens,
        })
    }

    pub fn ensure_source(&self, name: &str, kind: &str) -> Result<i64, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.conn.lock().unwrap();
        Self::ensure_source_inner(&conn, name, kind)
    }

    fn ensure_source_inner(conn: &Connection, name: &str, kind: &str) -> Result<i64, StoreError> {
        conn.execute(
            "INSERT OR IGNORE INTO sources(name, kind) VALUES (?, ?)",
            params![name, kind],
        )?;
        let (id, existing_kind): (i64, String) = conn.query_row(
            "SELECT id, kind FROM sources WHERE name = ?",
            params![name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if existing_kind != kind {
            return Err(StoreError::InvalidKind(format!(
                "source {name} already exists with kind {existing_kind}, expected {kind}"
            )));
        }
        Ok(id)
    }

    pub fn insert_token(
        &self,
        name: &str,
        raw_token: &str,
        scopes: &[&str],
        client: &str,
    ) -> Result<i64, StoreError> {
        self.insert_token_ex(name, raw_token, scopes, client, "", "")
    }

    pub fn insert_token_ex(
        &self,
        name: &str,
        raw_token: &str,
        scopes: &[&str],
        client: &str,
        via: &str,
        display_name: &str,
    ) -> Result<i64, StoreError> {
        self.create_token_with_sources(name, raw_token, scopes, client, via, display_name, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_token_with_sources(
        &self,
        name: &str,
        raw_token: &str,
        scopes: &[&str],
        client: &str,
        via: &str,
        display_name: &str,
        allowed_sources: Option<Vec<String>>,
    ) -> Result<i64, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        if !valid_grant(scopes.iter().copied(), allowed_sources.is_some()) {
            return Err(StoreError::InvalidGrant);
        }
        let hash = hash_token(raw_token);
        let scopes_json = serde_json::to_string(scopes).map_err(|_| StoreError::InvalidGrant)?;
        let normalized_sources = normalize_allowed_sources(allowed_sources);
        let now = to_iso(Utc::now());
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO tokens(name, hash, scopes, created_at, client, via, display_name)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![name, hash, scopes_json, now, client, via, display_name],
        )?;
        let row_id = tx.last_insert_rowid();
        if let Some(sources) = &normalized_sources {
            let key = token_sources_key(name);
            let json = serde_json::to_string(sources)
                .map_err(|e| StoreError::Sqlite(e.to_string()))?;
            tx.execute(
                "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, json, now],
            )?;
        }
        tx.commit()?;
        Ok(row_id)
    }

    pub fn get_token_sources(&self, name: &str) -> Result<Option<Vec<String>>, StoreError> {
        let conn = self.conn.lock().unwrap();
        load_token_sources_inner(&conn, name)
    }

    pub fn set_token_sources(
        &self,
        name: &str,
        allowed_sources: Option<Vec<String>>,
    ) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let key = token_sources_key(name);
        let normalized = normalize_allowed_sources(allowed_sources);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let raw: String = tx.query_row("SELECT scopes FROM tokens WHERE name = ?", [name], |r| r.get(0))?;
        let scopes: Vec<String> = serde_json::from_str(&raw).map_err(|_| StoreError::InvalidGrant)?;
        if !valid_grant(scopes.iter().map(String::as_str), normalized.is_some()) {
            return Err(StoreError::InvalidGrant);
        }
        match normalized {
            None => {
                tx.execute("DELETE FROM app_kv WHERE key = ?", params![key])?;
            }
            Some(sources) => {
                let json = serde_json::to_string(&sources)
                    .map_err(|e| StoreError::Sqlite(e.to_string()))?;
                let now = to_iso(Utc::now());
                tx.execute(
                    "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![key, json, now],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// List tokens without ever exposing `hash` or `secret`.
    pub fn list_tokens(&self) -> Result<Vec<TokenRecord>, StoreError> {
        let conn = self.conn.lock().unwrap();
        Self::list_tokens_inner(&conn)
    }

    fn list_tokens_inner(conn: &Connection) -> Result<Vec<TokenRecord>, StoreError> {
        let mut sources_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        {
            let prefix_like = format!("{}%", escape_like(KV_TOKEN_SOURCES_PREFIX));
            let mut kv_stmt = conn.prepare(
                "SELECT key, value FROM app_kv WHERE key LIKE ? ESCAPE '\\'",
            )?;
            let kv_iter = kv_stmt.query_map(params![prefix_like], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for entry in kv_iter {
                let (k, v) = entry?;
                if let Some(tok_name) = k.strip_prefix(KV_TOKEN_SOURCES_PREFIX) {
                    let list = serde_json::from_str::<Vec<String>>(&v).unwrap_or_default();
                    sources_map.insert(
                        tok_name.to_string(),
                        normalize_allowed_sources(Some(list)).unwrap_or_default(),
                    );
                }
            }
        }

        let mut stmt = conn.prepare(
            "SELECT id, name, scopes, client, via, created_at, revoked_at, display_name
             FROM tokens
             ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                let scopes_raw: String = r.get(2)?;
                let name: String = r.get(1)?;
                let allowed_sources = sources_map.get(&name).cloned();
                Ok(TokenRecord {
                    id: r.get(0)?,
                    name,
                    scopes: parse_scopes(&scopes_raw),
                    client: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    via: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    created_at: r.get(5)?,
                    revoked_at: r.get::<_, Option<String>>(6)?.filter(|s| !s.is_empty()),
                    display_name: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                    allowed_sources,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn revoke_token(&self, name: &str) -> Result<bool, StoreError> {
        Ok(self.revoke_token_id(name)?.is_some())
    }

    pub fn revoke_token_id(&self, name: &str) -> Result<Option<i64>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        self.with_conn_mut(|conn| {
            let tx = conn.transaction()?;
            let id = tx.query_row(
                "SELECT id FROM tokens WHERE name=? AND COALESCE(revoked_at,'')=''",
                [name], |row| row.get(0),
            ).optional()?;
            if let Some(id) = id {
                revoke_identity(&tx, id)?;
            }
            tx.commit()?;
            Ok(id)
        })
    }

    pub fn update_token(
        &self,
        id: i64,
        scopes: Option<Vec<String>>,
        allowed_sources: Option<Option<Vec<String>>>,
        display_name: Option<String>,
    ) -> Result<Option<TokenRecord>, StoreError> {
        self.update_token_guarded(id, scopes, allowed_sources, display_name, false)
    }

    pub fn update_token_guarded(
        &self,
        id: i64,
        scopes: Option<Vec<String>>,
        allowed_sources: Option<Option<Vec<String>>>,
        display_name: Option<String>,
        enforce_last_owner: bool,
    ) -> Result<Option<TokenRecord>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<(String, String, String, Option<String>)> = tx
            .query_row(
                "SELECT name, scopes, COALESCE(display_name, ''), revoked_at FROM tokens WHERE id = ?",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((name, raw_scopes, cur_display, revoked_at)) = existing else {
            return Ok(None);
        };
        if revoked_at.as_deref().is_some_and(|s| !s.is_empty()) {
            return Err(StoreError::Sqlite("cannot update revoked token".into()));
        }
        let cur_scopes = parse_scopes(&raw_scopes);
        let cur_sources = load_token_sources_inner(&tx, &name)?;
        let next_scopes: Vec<String> = match scopes {
            Some(list) => {
                let cleaned: Vec<String> = list
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if cleaned.is_empty() {
                    return Err(StoreError::InvalidGrant);
                }
                cleaned
            }
            None => cur_scopes.clone(),
        };
        let next_sources: Option<Vec<String>> = match allowed_sources {
            Some(opt) => normalize_allowed_sources(opt),
            None => cur_sources,
        };
        if !valid_grant(next_scopes.iter().map(String::as_str), next_sources.is_some()) {
            return Err(StoreError::InvalidGrant);
        }
        let db_require_token = match tx
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?",
                params![KV_REQUIRE_TOKEN],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            None => false,
            Some(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0"),
        };
        let was_owner = cur_scopes.iter().any(|s| s == "owner" || s == "admin");
        let will_be_owner = next_scopes.iter().any(|s| s == "owner" || s == "admin");
        if (enforce_last_owner || db_require_token) && was_owner && !will_be_owner {
            let mut stmt = tx.prepare(
                "SELECT id, scopes FROM tokens WHERE revoked_at IS NULL OR revoked_at = ''",
            )?;
            let other_owner_exists = stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                .filter_map(Result::ok)
                .any(|(tid, sc)| {
                    tid != id
                        && parse_scopes(&sc)
                            .iter()
                            .any(|s| s == "owner" || s == "admin")
                });
            drop(stmt);
            if !other_owner_exists {
                return Err(StoreError::LastOwnerToken);
            }
        }
        let next_display = display_name
            .map(|s| s.trim().to_string())
            .unwrap_or(cur_display);
        let scopes_json =
            serde_json::to_string(&next_scopes).map_err(|_| StoreError::InvalidGrant)?;
        tx.execute(
            "UPDATE tokens SET scopes = ?, display_name = ? WHERE id = ?",
            params![scopes_json, next_display, id],
        )?;
        let key = token_sources_key(&name);
        match &next_sources {
            None => {
                tx.execute("DELETE FROM app_kv WHERE key = ?", params![key])?;
            }
            Some(list) => {
                let json = serde_json::to_string(list)
                    .map_err(|e| StoreError::Sqlite(e.to_string()))?;
                let now = to_iso(Utc::now());
                tx.execute(
                    "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                    params![key, json, now],
                )?;
            }
        }
        let rec = load_token_record_inner(&tx, id)?;
        tx.commit()?;
        Ok(rec)
    }

    /// Update a transcript segment's text while recording edit history in `segment_edits`
    /// and invalidating any cached semantic vector for that segment.
    /// FTS5 (`segments_fts`) updates automatically via the `segments_au` trigger.
    pub fn update_segment_text(
        &self,
        segment_id: i64,
        new_text: &str,
        edited_by: &str,
        reason: &str,
    ) -> Result<Option<(SegmentItem, i64)>, StoreError> {
        self.correct_segment(segment_id,new_text,edited_by,reason,None,None)
    }

    pub fn correct_segment(
        &self,
        segment_id: i64,
        new_text: &str,
        edited_by: &str,
        reason: &str,
        speaker_label: Option<&str>,
        expected: Option<(&str, &str, bool)>,
    ) -> Result<Option<(SegmentItem, i64)>, StoreError> {
        self.correct_segment_inner(
            segment_id,
            new_text,
            edited_by,
            reason,
            speaker_label,
            expected,
            None,
        )
    }

    pub fn correct_segment_as(
        &self,
        segment_id: i64,
        new_text: &str,
        actor: &Principal,
        reason: &str,
        speaker_label: Option<&str>,
        expected: Option<(&str, &str, bool)>,
    ) -> Result<Option<(SegmentItem, i64)>, StoreError> {
        self.correct_segment_inner(
            segment_id,
            new_text,
            &actor.name,
            reason,
            speaker_label,
            expected,
            Some(actor),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn correct_segment_inner(
        &self,
        segment_id: i64,
        new_text: &str,
        edited_by: &str,
        reason: &str,
        speaker_label: Option<&str>,
        expected: Option<(&str, &str, bool)>,
        actor: Option<&Principal>,
    ) -> Result<Option<(SegmentItem, i64)>, StoreError> {
        let speaker_label = speaker_label.map(str::trim);
        if speaker_label.is_some_and(|v| {
            v.is_empty() || v.chars().count() > 30 || v.chars().any(char::is_control)
        }) {
            return Err(StoreError::Io("请填写有效说话人名称".into()));
        }
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let trimmed = new_text.trim();
        if trimmed.is_empty() {
            return Err(StoreError::Io("segment text must not be empty".into()));
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(p) = actor {
            if !p.all_projects() || !p.has_scope("transcript:write")
                || (!p.is_owner() && expected.is_none())
                || (p.id != 0 && principal_snapshot(&tx, p.id)?.as_ref() != Some(p))
            {
                return Err(StoreError::InvalidGrant);
            }
        }
        let prev_text: Option<String> = tx
            .query_row(
                "SELECT text FROM segments WHERE id = ?",
                params![segment_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(previous_text) = prev_text else {
            return Ok(None);
        };
        if let Some((old_text, old_label, old_confirmed)) = expected {
            if old_text!=previous_text || !tx.query_row(
                "SELECT COALESCE(speaker_label,'')=?1 AND speaker_confirmed=?2 FROM segments WHERE id=?3",
                params![old_label,old_confirmed,segment_id],|r|r.get::<_,bool>(0))? {
                return Err(StoreError::Sqlite("conflict: 转写或说话人已变更，请刷新后再校对".into()));
            }
        }
        if let Some(label) = speaker_label {
            tx.execute("UPDATE segments SET speaker_label=?1,speaker_confirmed=1,speaker=CASE WHEN ?1='我' THEN 'me' ELSE 'other' END WHERE id=?2",params![label,segment_id])?;
            tx.execute("UPDATE pending_voiceprints SET status='rejected',resolved_at=?1 WHERE segment_id=?2 AND status='pending'",params![to_iso(Utc::now()),segment_id])?;
        }
        let now = to_iso(Utc::now());
        tx.execute(
            "CREATE TABLE IF NOT EXISTS segment_edits (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                segment_id INTEGER NOT NULL,
                previous_text TEXT NOT NULL,
                new_text TEXT NOT NULL,
                edited_by TEXT NOT NULL,
                reason TEXT NOT NULL DEFAULT '',
                edited_at TEXT NOT NULL
            )",
            [],
        )?;
        tx.execute(
            "INSERT INTO segment_edits(segment_id, previous_text, new_text, edited_by, reason, edited_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![segment_id, previous_text, trimmed, edited_by, reason.trim(), now],
        )?;
        let edit_id = tx.last_insert_rowid();
        tx.execute(
            "UPDATE segments SET text = ?1 WHERE id = ?2",
            params![trimmed, segment_id],
        )?;
        if has_table_inner(&tx, "segment_revisions") {
            let group_id: Option<String> = tx
                .query_row(
                    "SELECT group_id FROM segment_revisions WHERE segment_id = ?1",
                    params![segment_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(gid) = group_id.filter(|g| !g.is_empty()) {
                // Split the Stage A merged paragraph so continuation segments never become empty.
                tx.execute(
                    "DELETE FROM segment_revisions WHERE group_id = ?1",
                    params![gid],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM segment_revisions WHERE segment_id = ?1",
                    params![segment_id],
                )?;
            }
        }
        if has_table_inner(&tx, "semantic_vectors") {
            tx.execute(
                "DELETE FROM semantic_vectors WHERE kind = 'segment' AND ref_id = ?1",
                params![segment_id.to_string()],
            )?;
        }
        let item = tx.query_row(
            "SELECT seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                    seg.language, seg.text, seg.speaker, seg.speaker_label,
                    CASE WHEN seg.audio_id IS NOT NULL THEN 1 ELSE 0 END, seg.speaker_confirmed,
                    EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
             FROM segments seg
             JOIN sources s ON s.id = seg.source_id
             LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
             WHERE seg.id = ?1",
            params![segment_id],
            |r| {
                Ok(SegmentItem {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    source_kind: r.get(2)?,
                    audio_id: r.get(3)?,
                    started_at: r.get(4)?,
                    ended_at: r.get(5)?,
                    language: r.get(6)?,
                    text: r.get(7)?,
                    speaker: r.get(8)?,
                    speaker_label: r.get(9)?,
                    speaker_confirmed: r.get(11)?,
                    text_corrected: r.get(12)?,
                    revised_text: r.get(13)?,
                    skipped: r.get::<_, i64>(14)? != 0,
                    has_audio: r.get::<_, i64>(10)? != 0,
                })
            },
        )?;
        tx.commit()?;
        Ok(Some((item, edit_id)))
    }

    pub fn delete_segments_for_audio(&self, audio_id: i64) -> Result<usize, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let deleted = Self::clear_segments(&tx, audio_id,i64::MAX)?;
        tx.commit()?;
        Ok(deleted)
    }

    fn clear_segments(tx: &Connection, audio_id: i64, before: i64) -> Result<usize, StoreError> {
        if has_table_inner(tx, "semantic_vectors") {
            tx.execute(
                "DELETE FROM semantic_vectors WHERE kind='segment' AND ref_id IN
                (SELECT CAST(id AS TEXT) FROM segments WHERE audio_id=?1 AND id<?2)",
                [audio_id, before],
            )?;
        }
        Ok(tx.execute(
            "DELETE FROM segments WHERE audio_id=?1 AND id<?2",
            [audio_id, before],
        )?)
    }

    fn protected_segments(conn: &Connection, audio_id: i64) -> Result<bool, StoreError> {
        let edited: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM segments s WHERE audio_id=?1
             AND (speaker_confirmed=1 OR EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=s.id)))",
             [audio_id], |r| r.get(0))?;
        if edited || !has_table_inner(conn, "pending_voiceprints") {
            return Ok(edited);
        }
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM segments s JOIN pending_voiceprints p
             ON p.segment_id=s.id WHERE s.audio_id=?1 AND p.status='pending')",
            [audio_id],
            |r| r.get(0),
        )?)
    }

    fn has_active_voice_evidence(conn: &Connection, audio_id: i64) -> Result<bool, StoreError> {
        if !has_table_inner(conn, "voice_evidence") {
            return Ok(false);
        }
        let mem_del_clause = if has_table_inner(conn, "memory_deletions") {
            " AND NOT EXISTS(SELECT 1 FROM memory_deletions d WHERE d.memory_id = ve.memory_id)"
        } else {
            ""
        };
        Ok(conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM segments s JOIN voice_evidence ve ON ve.segment_id = s.id WHERE s.audio_id = ?1{mem_del_clause})"
            ),
            [audio_id],
            |r| r.get(0),
        )?)
    }

    pub fn has_segment_corrections(&self, audio_id: i64) -> Result<bool, StoreError> {
        Self::protected_segments(&self.conn.lock().unwrap(), audio_id)
    }

    fn has_remote_media_ref(conn: &Connection, segment_id: i64) -> bool {
        if !has_table_inner(conn, "center_remote_media_refs") {
            return false;
        }
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM center_remote_media_refs WHERE local_segment_id = ?1 AND remote_audio_id IS NOT NULL)",
            [segment_id],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
    }

    pub fn get_segment_by_id(&self, segment_id: i64) -> Result<Option<SegmentItem>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                        seg.language, seg.text, seg.speaker, seg.speaker_label,
                        CASE WHEN seg.audio_id IS NOT NULL THEN 1 ELSE 0 END, seg.speaker_confirmed,
                        EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                        CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                        CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
                 FROM segments seg
                 JOIN sources s ON s.id = seg.source_id
                 LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
                 WHERE seg.id = ?1",
                params![segment_id],
                |r| {
                    let seg_id: i64 = r.get(0)?;
                    let local_has_audio = r.get::<_, i64>(10)? != 0;
                    Ok(SegmentItem {
                        id: seg_id,
                        source: r.get(1)?,
                        source_kind: r.get(2)?,
                        audio_id: r.get(3)?,
                        started_at: r.get(4)?,
                        ended_at: r.get(5)?,
                        language: r.get(6)?,
                        text: r.get(7)?,
                        speaker: r.get(8)?,
                        speaker_label: r.get(9)?,
                        speaker_confirmed: r.get(11)?,
                        text_corrected: r.get(12)?,
                        revised_text: r.get(13)?,
                        skipped: r.get::<_, i64>(14)? != 0,
                        has_audio: local_has_audio || Self::has_remote_media_ref(&conn, seg_id),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_segment_edits(&self, segment_id: i64) -> Result<Vec<serde_json::Value>, StoreError> {
        let conn = self.conn.lock().unwrap();
        if !has_table_inner(&conn, "segment_edits") {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT id, previous_text, new_text, edited_by, reason, edited_at
             FROM segment_edits WHERE segment_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt
            .query_map(params![segment_id], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "previous_text": r.get::<_, String>(1)?,
                    "new_text": r.get::<_, String>(2)?,
                    "edited_by": r.get::<_, String>(3)?,
                    "reason": r.get::<_, String>(4)?,
                    "edited_at": r.get::<_, String>(5)?,
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Rotate an active token's secret without changing its scopes or source restrictions.
    pub fn rotate_token(&self, id: i64) -> Result<Option<(TokenRecord, String)>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let new_raw = mint_token();
        let new_hash = hash_token(&new_raw);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE tokens SET hash = ?, secret = NULL WHERE id = ? AND COALESCE(revoked_at, '') = ''
             AND NOT (client = 'oauth' AND via = 'agent-preset-v1')",
            params![new_hash, id],
        )?;
        if changed == 0 {
            return Ok(None);
        }
        let rec = load_token_record_inner(&tx, id)?;
        tx.commit()?;
        Ok(rec.map(|r| (r, new_raw)))
    }

    pub fn has_active_owner_token(&self) -> Result<bool, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT scopes FROM tokens WHERE revoked_at IS NULL OR revoked_at = ''",
        )?;
        let iter = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in iter {
            let scopes = parse_scopes(&row?);
            if scopes.iter().any(|s| s == "owner" || s == "admin") {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn instance_id(&self) -> Result<String, StoreError> {
        Ok(self.get_kv(KV_INSTANCE_ID)?.unwrap_or_default())
    }

    pub fn ensure_instance_id(&self) -> Result<String, StoreError> {
        if let Some(existing) = self.get_kv(KV_INSTANCE_ID)? {
            if !existing.trim().is_empty() {
                return Ok(existing);
            }
        }
        if self.read_only {
            return Ok(String::new());
        }
        let id = generate_uuid_v4();
        self.set_kv(KV_INSTANCE_ID, &id)?;
        Ok(id)
    }

    pub fn get_effective_require_token(&self, cli_require_token: bool) -> bool {
        if cli_require_token {
            return true;
        }
        match self.get_kv(KV_REQUIRE_TOKEN) {
            Ok(None) => false,
            Ok(Some(v)) => !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0"),
            Err(_) => true,
        }
    }

    /// Ensure `core.instance_id`, reuse valid existing tokens or mint new `lk_<64-hex>` tokens.
    pub fn pair_local(
        &self,
        existing_console: Option<&str>,
        existing_recording: Option<&str>,
    ) -> Result<PairLocalResult, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let instance_id = self.ensure_instance_id()?;

        let console_token = match existing_console.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tok) => match self.verify_token(tok)? {
                Some(p) if p.is_owner() && p.client == "desktop-console" => tok.to_string(),
                _ => self.mint_or_reissue_local_token(
                    "desktop-console",
                    &["owner"],
                    "desktop-console",
                    "pair-local",
                )?,
            },
            None => self.mint_or_reissue_local_token(
                "desktop-console",
                &["owner"],
                "desktop-console",
                "pair-local",
            )?,
        };

        let recording_token = match existing_recording.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tok) => match self.verify_token(tok)? {
                Some(p) if p.has_scope("transcript:write") && p.client == "recorder" => {
                    tok.to_string()
                }
                _ => self.mint_or_reissue_local_token(
                    "recorder-local",
                    &["transcript:write"],
                    "recorder",
                    "pair-local",
                )?,
            },
            None => self.mint_or_reissue_local_token(
                "recorder-local",
                &["transcript:write"],
                "recorder",
                "pair-local",
            )?,
        };

        Ok(PairLocalResult {
            ready: true,
            instance_id,
            console_token,
            recording_token,
        })
    }

    fn mint_or_reissue_local_token(
        &self,
        base_name: &str,
        scopes: &[&str],
        client: &str,
        via: &str,
    ) -> Result<String, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<(i64, String, String, Option<String>)> = tx
            .query_row(
                "SELECT id, scopes, COALESCE(client, ''), revoked_at FROM tokens WHERE name = ?",
                params![base_name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        if let Some((id, raw_scopes, existing_client, revoked_at)) = existing {
            let is_revoked = revoked_at.as_deref().is_some_and(|s| !s.is_empty());
            let parsed_scopes = parse_scopes(&raw_scopes);
            let role_matches = if base_name == "desktop-console" {
                existing_client == "desktop-console"
                    && parsed_scopes.iter().any(|s| s == "owner")
                    && !parsed_scopes.iter().any(|s| s.starts_with("project:"))
            } else {
                existing_client == client
                    && parsed_scopes.iter().any(|s| s == "transcript:write")
                    && !parsed_scopes
                        .iter()
                        .any(|s| s == "owner" || s == "admin" || s.starts_with("project:"))
            };
            if is_revoked && role_matches {
                let tok = mint_token();
                let hash = hash_token(&tok);
                let now = to_iso(Utc::now());
                tx.execute(
                    "UPDATE tokens SET hash = ?1, revoked_at = NULL, created_at = ?2, via = ?3, secret = NULL WHERE id = ?4",
                    params![hash, now, via, id],
                )?;
                tx.commit()?;
                return Ok(tok);
            }
            drop(tx);
            // mint_unique_token takes the same non-reentrant connection lock.
            drop(conn);
            return self.mint_unique_token(base_name, scopes, client, via);
        }
        let tok = mint_token();
        let hash = hash_token(&tok);
        let scopes_json = serde_json::to_string(scopes).map_err(|_| StoreError::InvalidGrant)?;
        let now = to_iso(Utc::now());
        tx.execute(
            "INSERT INTO tokens(name, hash, scopes, created_at, client, via, display_name)
             VALUES (?, ?, ?, ?, ?, ?, '')",
            params![base_name, hash, scopes_json, now, client, via],
        )?;
        tx.commit()?;
        Ok(tok)
    }

    fn mint_unique_token(
        &self,
        base_name: &str,
        scopes: &[&str],
        client: &str,
        via: &str,
    ) -> Result<String, StoreError> {
        let tok = mint_token();
        let name = {
            let conn = self.conn.lock().unwrap();
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT id FROM tokens WHERE name = ?",
                    params![base_name],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_some() {
                let suffix = &generate_uuid_v4()[..8];
                format!("{base_name}-{suffix}")
            } else {
                base_name.to_string()
            }
        };
        self.insert_token_ex(&name, &tok, scopes, client, via, "")?;
        Ok(tok)
    }

    pub fn todo_sources(&self) -> Result<serde_json::Value, StoreError> {
        let db = self.conn.lock().unwrap();
        Ok(serde_json::json!({
            "agent": todo_source_enabled(&db, KV_TODO_AGENT)?,
            "voice": todo_source_enabled(&db, KV_TODO_VOICE)?,
        }))
    }

    pub fn agent_access_enabled(&self) -> Result<bool, StoreError> {
        agent_access_enabled(&self.conn.lock().unwrap())
    }

    pub fn is_token_paused(&self, id: i64) -> Result<bool, StoreError> {
        let key = format!("{KV_TOKEN_PAUSED_PREFIX}{id}");
        Ok(self.get_kv(&key)?.as_deref() == Some("true"))
    }

    pub fn set_token_paused(&self, id: i64, paused: bool) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        self.with_conn_mut(|conn| Ok(set_token_paused_tx(conn, id, paused)?))
    }

    /// Verify a bearer token against `tokens.hash` (SHA-256 hex digest).
    pub fn verify_token(&self, raw_token: &str) -> Result<Option<Principal>, StoreError> {
        if raw_token.is_empty() {
            return Ok(None);
        }
        let hash = hash_token(raw_token);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let grant: Option<(i64, Option<String>)> = tx
            .query_row("SELECT id, via FROM tokens WHERE hash = ?", [hash], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        let Some((id, via)) = grant else { return Ok(None) };
        let principal = principal_snapshot(&tx, id)?;
        // Check the live grant and issuance in one snapshot, including on
        // shared HTTP routes. Leave inventory and OAuth lifetimes unchanged.
        if let Some(p) = &principal {
            if !p.is_owner() && !agent_access_enabled(&tx)? && !device_grant(p, via.as_deref()) {
                return Ok(None);
            }
        }
        tx.commit()?;
        Ok(principal)
    }

    /// Filter inventory with the same grant snapshot as bearer verification.
    /// Unlike OAuth delegation, this only returns public token metadata.
    pub fn active_tokens_matching(&self, matches: fn(&Principal) -> bool) -> Result<Vec<TokenRecord>, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut result = Vec::new();
        for token in Self::list_tokens_inner(&tx)? {
            if token.revoked_at.is_none() && principal_snapshot(&tx, token.id)?.as_ref().is_some_and(matches)
            {
                result.push(token);
            }
        }
        tx.commit()?;
        Ok(result)
    }

    /// Resolve a previously authenticated OAuth grant. Never turn a numeric
    /// ID into authentication at a public endpoint, or delegate admin access.
    pub fn principal_by_id(&self, id: i64) -> Result<Option<Principal>, StoreError> {
        let conn = self.conn.lock().unwrap();
        Ok(principal_snapshot(&conn, id)?.filter(|p| !p.can_admin()))
    }

    pub fn get_kv(&self, key: &str) -> Result<Option<String>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val)
    }

    /// Replace a legacy inline credential only after its separate copy was verified.
    /// Do not overwrite a setting changed by another process during migration.
    pub(crate) fn replace_legacy_llm_config(&self, old: &str, new: &str) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.conn.lock().unwrap();
        conn.pragma_update(None, "secure_delete", true)?;
        let changed = conn.execute(
            "UPDATE app_kv SET value = ?, updated_at = ? WHERE key = ? AND value = ?",
            params![new, to_iso(Utc::now()), KV_LLM_CONFIG, old],
        )?;
        if changed != 1 {
            return Err(StoreError::Sqlite("模型配置已变更，迁移已取消".into()));
        }
        // The new reference is committed. An active reader can defer checkpointing,
        // but must never cause the caller to delete the referenced credential.
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get::<_, i32>(0));
        Ok(())
    }

    pub fn set_kv(&self, key: &str, value: &str) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let now = to_iso(Utc::now());
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now],
        )?;
        Ok(())
    }

    pub fn set_runtime_status(&self, key: &str, value_json: &str) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let now = to_iso(Utc::now());
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO runtime_status(key, value_json, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![key, value_json, now],
        )?;
        Ok(())
    }

    pub fn recording_receipt(
        &self,
        source_name: &str,
        recording_id: &str,
    ) -> Result<Option<String>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let digest: Option<String> = conn
            .query_row(
                "SELECT r.digest FROM recording_receipts r
                 JOIN sources s ON s.id = r.source_id
                 WHERE s.name = ? AND r.recording_id = ?",
                params![source_name, recording_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(digest)
    }

    pub fn recording_receipt_state(
        &self,
        source_name: &str,
        recording_id: &str,
    ) -> Result<Option<RecordingReceiptState>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let state = conn
            .query_row(
                "SELECT r.digest, r.audio_id, a.path, r.deleted_at
                 FROM recording_receipts r
                 JOIN sources s ON s.id = r.source_id
                 LEFT JOIN audio a ON a.id = r.audio_id
                 WHERE s.name = ? AND r.recording_id = ?",
                params![source_name, recording_id],
                |r| {
                    Ok(RecordingReceiptState {
                        digest: r.get(0)?,
                        audio_id: r.get(1)?,
                        audio_path: r.get(2)?,
                        deleted_at: r.get::<_, Option<String>>(3)?.filter(|s| !s.is_empty()),
                    })
                },
            )
            .optional()?;
        Ok(state)
    }

    /// Atomically commit `audio`, `recording_receipts`, and `audio_transcription_queue`.
    pub fn commit_recording(
        &self,
        source_name: &str,
        recording_id: &str,
        digest: &str,
        filename: &str,
        started_at: DateTime<Utc>,
        pcm: &[u8],
    ) -> Result<SaveRecordingOutcome, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        // The replay digest includes the device clock, which may differ from started_at.
        let pcm_sha256 = hex::encode(Sha256::digest(pcm));
        let duration_s = crate::audio::duration_s(pcm);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let source_id = Self::ensure_source_inner(&tx, source_name, "device")?;
        let existing: Option<String> = tx
            .query_row(
                "SELECT digest FROM recording_receipts WHERE source_id = ? AND recording_id = ?",
                params![source_id, recording_id],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(prev) = existing {
            if prev == digest {
                return Ok(SaveRecordingOutcome::Duplicate);
            }
            return Ok(SaveRecordingOutcome::Conflict);
        }

        let now_iso = to_iso(Utc::now());
        let started_iso = to_iso(started_at);
        let ended_at = started_at
            + chrono::Duration::milliseconds((duration_s * 1000.0).round() as i64);
        let ended_iso = to_iso(ended_at);

        tx.execute(
            "INSERT INTO audio(source_id, path, started_at, duration_s, voice_source)
             VALUES (?, ?, ?, ?, '')",
            params![source_id, filename, started_iso, duration_s],
        )?;
        let audio_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO recording_receipts(source_id, recording_id, digest, pcm_sha256, created_at, audio_id, deleted_at)
             VALUES (?, ?, ?, ?, ?, ?, NULL)",
            params![source_id, recording_id, digest, pcm_sha256, now_iso, audio_id],
        )?;
        tx.execute(
            "INSERT INTO audio_transcription_queue(audio_id, source_id, started_at, ended_at, queued_at)
             VALUES (?, ?, ?, ?, ?)",
            params![audio_id, source_id, started_iso, ended_iso, now_iso],
        )?;

        tx.commit()?;
        Ok(SaveRecordingOutcome::Saved { audio_id })
    }

    /// Look up a stored recording row joined with its owning source.
    pub fn get_recording(&self, audio_id: i64) -> Result<Option<RecordingRecord>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT a.id, a.source_id, s.name, s.kind, a.path, a.started_at, a.duration_s
                 FROM audio a
                 JOIN sources s ON s.id = a.source_id
                 WHERE a.id = ?1",
                params![audio_id],
                |r| {
                    Ok(RecordingRecord {
                        id: r.get(0)?,
                        source_id: r.get(1)?,
                        source: r.get(2)?,
                        source_kind: r.get(3)?,
                        path: r.get(4)?,
                        started_at: r.get(5)?,
                        duration_s: r.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Atomically delete a recording's transcript segments (plus FTS via trigger and
    /// stale semantic vectors when present), queue/failure rows, the `audio` row, and
    /// then safely unlink its WAV file inside `self.audio_dir`.
    /// Missing audio files are handled gracefully without leaving orphan DB rows.
    pub fn delete_recording_with_segments(
        &self,
        audio_id: i64,
    ) -> Result<Option<DeletedRecordingOutcome>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let (source, rel_path, deleted_segments) = {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT s.name, a.path
                     FROM audio a
                     JOIN sources s ON s.id = a.source_id
                     WHERE a.id = ?1",
                    params![audio_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((source, rel_path)) = row else {
                return Ok(None);
            };

            let has_semantic_vectors: bool = tx
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'semantic_vectors'",
                    [],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if has_semantic_vectors {
                tx.execute(
                    "DELETE FROM semantic_vectors
                     WHERE kind = 'segment'
                       AND ref_id IN (SELECT 's:' || CAST(id AS TEXT) FROM segments WHERE audio_id = ?1
                                      UNION ALL
                                      SELECT CAST(id AS TEXT) FROM segments WHERE audio_id = ?1)",
                    params![audio_id],
                )?;
            }

            let seg_ids_to_delete: Vec<i64> = {
                let mut s = tx.prepare("SELECT id FROM segments WHERE audio_id = ?1")?;
                let collected = s
                    .query_map(params![audio_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            };
            if !seg_ids_to_delete.is_empty() {
                if has_table_inner(&tx, "segment_revisions") {
                    for sid in &seg_ids_to_delete {
                        let gid: Option<String> = tx
                            .query_row(
                                "SELECT group_id FROM segment_revisions WHERE segment_id = ?1",
                                params![sid],
                                |r| r.get(0),
                            )
                            .optional()?;
                        if let Some(g) = gid.filter(|v| !v.is_empty()) {
                            tx.execute(
                                "DELETE FROM segment_revisions WHERE group_id = ?1",
                                params![g],
                            )?;
                        } else {
                            tx.execute(
                                "DELETE FROM segment_revisions WHERE segment_id = ?1",
                                params![sid],
                            )?;
                        }
                    }
                }
                if has_table_inner(&tx, "segment_edits") {
                    for sid in &seg_ids_to_delete {
                        tx.execute(
                            "DELETE FROM segment_edits WHERE segment_id = ?1",
                            params![sid],
                        )?;
                    }
                }
            }
            let has_voice_evidence = has_table_inner(&tx, "voice_evidence");
            let affected_memory_ids: Vec<i64> = if has_voice_evidence && !seg_ids_to_delete.is_empty() {
                let mut stmt = tx.prepare(
                    "SELECT DISTINCT ve.memory_id
                     FROM voice_evidence ve
                     JOIN segments seg ON seg.id = ve.segment_id
                     WHERE seg.audio_id = ?1",
                )?;
                let rows = stmt
                    .query_map(params![audio_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            } else {
                Vec::new()
            };
            for sid in &seg_ids_to_delete {
                crate::center_sync::record_int_entity_tombstone_tx(&tx, "segment", *sid)?;
            }
            let deleted_segments = tx.execute(
                "DELETE FROM segments WHERE audio_id = ?1",
                params![audio_id],
            )?;
            let now_iso = to_iso(Utc::now());
            if deleted_segments > 0 {
                Self::clamp_watermarks_tx(&tx, &now_iso)?;
            }
            if has_voice_evidence && !affected_memory_ids.is_empty() {
                let has_deletions = has_table_inner(&tx, "memory_deletions");
                for mid in affected_memory_ids {
                    let still_has_evidence: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id = ?1)",
                        params![mid],
                        |r| r.get(0),
                    )?;
                    if !still_has_evidence {
                        if has_deletions {
                            tx.execute(
                                "INSERT OR IGNORE INTO memory_deletions(memory_id, deleted_at, deleted_by, reason)
                                 VALUES (?1, ?2, 'delete_recording', 'recording deleted')",
                                params![mid, now_iso],
                            )?;
                        }
                        crate::voice_review::prune_memory_from_reviews(&tx, mid)?;
                    }
                }
            }
            tx.execute(
                "DELETE FROM audio_transcription_queue WHERE audio_id = ?1",
                params![audio_id],
            )?;
            tx.execute(
                "DELETE FROM transcription_failures WHERE audio_id = ?1",
                params![audio_id],
            )?;
            tx.execute(
                "UPDATE recording_receipts SET deleted_at = ?1, pcm_sha256 = NULL, audio_id = NULL WHERE audio_id = ?2",
                params![now_iso, audio_id],
            )?;
            tx.execute("DELETE FROM audio WHERE id = ?1", params![audio_id])?;
            tx.commit()?;
            (source, rel_path, deleted_segments)
        };

        let mut audio_file_deleted = false;
        let mut audio_file_missing = false;
        match resolve_safe_audio_path(&self.audio_dir, &rel_path) {
            Ok(Some(safe_path)) => match std::fs::remove_file(&safe_path) {
                Ok(()) => audio_file_deleted = true,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    audio_file_missing = true;
                }
                Err(err) => return Err(StoreError::Io(format!("failed to delete audio file: {err}"))),
            },
            Ok(None) => {
                audio_file_missing = true;
            }
            Err(_) => {
                // Never unlink a path that escapes `audio_dir`; treat as missing safely.
                audio_file_missing = true;
            }
        }

        Ok(Some(DeletedRecordingOutcome {
            ok: true,
            id: audio_id,
            source,
            deleted_segments,
            audio_file_deleted,
            audio_file_missing,
        }))
    }

    /// Permanently delete a memory row along with any unshared voice evidence
    /// segments and any audio clips (plus WAV files) that are no longer referenced
    /// by any remaining segment.
    pub fn purge_memory_permanently(
        &self,
        memory_id: i64,
    ) -> Result<Option<PurgedMemoryOutcome>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let (deleted_segments, audio_paths) = {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mem_bounds: Option<(Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT covers_from, covers_to FROM memories WHERE id = ?1",
                    params![memory_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((covers_from, covers_to)) = mem_bounds else {
                return Ok(None);
            };

            let has_voice_evidence = has_table_inner(&tx, "voice_evidence");
            let has_spans = has_table_inner(&tx, "segment_audio_spans");
            let has_semantic_vectors = has_table_inner(&tx, "semantic_vectors");
            let has_segment_edits = has_table_inner(&tx, "segment_edits");
            let has_seg_rev = has_table_inner(&tx, "segment_revisions");

            let mut unshared_seg_ids: Vec<i64> = if has_voice_evidence {
                let mut stmt = tx.prepare(
                    "SELECT DISTINCT ve.segment_id
                     FROM voice_evidence ve
                     WHERE ve.memory_id = ?1
                       AND NOT EXISTS (
                           SELECT 1 FROM voice_evidence other
                           WHERE other.segment_id = ve.segment_id
                             AND other.memory_id <> ?1
                       )",
                )?;
                let rows = stmt
                    .query_map(params![memory_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                rows
            } else {
                Vec::new()
            };

            if has_voice_evidence && has_seg_rev {
                let has_any_evidence: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id = ?1)",
                    params![memory_id],
                    |r| r.get(0),
                )?;
                if has_any_evidence {
                    if let (Some(from_ts), Some(to_ts)) =
                        (covers_from.as_deref(), covers_to.as_deref())
                    {
                        let manual_edit_clause = if has_segment_edits {
                            " AND NOT EXISTS (
                                SELECT 1 FROM segment_edits e
                                WHERE e.segment_id = seg.id AND e.previous_text <> e.new_text
                            )"
                        } else {
                            ""
                        };
                        let source_clause = if has_table_inner(&tx, "memory_sources") {
                            " AND seg.source_id IN (
                                SELECT source_id FROM memory_sources WHERE memory_id = ?3
                                UNION
                                SELECT source_id FROM memories WHERE id = ?3
                            )"
                        } else {
                            " AND seg.source_id = (SELECT source_id FROM memories WHERE id = ?3)"
                        };
                        let sql = format!(
                            "SELECT seg.id
                             FROM segments seg
                             WHERE julianday(seg.started_at) >= julianday(?1)
                               AND julianday(seg.started_at) <= julianday(?2){source_clause}
                               AND NOT EXISTS (
                                   SELECT 1 FROM voice_evidence ve WHERE ve.segment_id = seg.id
                               )
                               AND EXISTS (
                                   SELECT 1 FROM segment_revisions sr
                                   WHERE sr.segment_id = seg.id
                                     AND sr.skipped = 1
                                     AND COALESCE(sr.group_id, '') = ''
                               ){manual_edit_clause}"
                        );
                        let mut stmt = tx.prepare(&sql)?;
                        let noise_ids = stmt
                            .query_map(params![from_ts, to_ts, memory_id], |r| r.get::<_, i64>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        let mut seen: std::collections::BTreeSet<i64> =
                            unshared_seg_ids.iter().copied().collect();
                        for nid in noise_ids {
                            if seen.insert(nid) {
                                unshared_seg_ids.push(nid);
                            }
                        }
                    }
                }
            }

            let mut candidate_audio_ids = std::collections::BTreeSet::new();
            for sid in &unshared_seg_ids {
                if let Some(aid) = tx
                    .query_row(
                        "SELECT audio_id FROM segments WHERE id = ?1",
                        params![sid],
                        |r| r.get::<_, Option<i64>>(0),
                    )
                    .optional()?
                    .flatten()
                {
                    candidate_audio_ids.insert(aid);
                }
                if has_spans {
                    let mut stmt = tx.prepare(
                        "SELECT audio_id FROM segment_audio_spans WHERE segment_id = ?1",
                    )?;
                    let ids = stmt
                        .query_map(params![sid], |r| r.get::<_, i64>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    candidate_audio_ids.extend(ids);
                }
            }

            for tbl in ["memory_edits", "memory_deletions", "commitment_states"] {
                if has_table_inner(&tx, tbl) {
                    tx.execute(
                        &format!("DELETE FROM {tbl} WHERE memory_id = ?1"),
                        params![memory_id],
                    )?;
                }
            }
            if has_semantic_vectors {
                tx.execute(
                    "DELETE FROM semantic_vectors
                     WHERE kind = 'memory'
                       AND ref_id IN (?1, ?2)",
                    params![format!("m:{memory_id}"), memory_id.to_string()],
                )?;
            }

            crate::center_sync::record_int_entity_tombstone_tx(&tx, "memory", memory_id)?;
            tx.execute("DELETE FROM memories WHERE id = ?1", params![memory_id])?;

            let mut deleted_segments = 0usize;
            for sid in &unshared_seg_ids {
                crate::center_sync::record_int_entity_tombstone_tx(&tx, "segment", *sid)?;
                if has_seg_rev {
                    let gid: Option<String> = tx
                        .query_row(
                            "SELECT group_id FROM segment_revisions WHERE segment_id = ?1",
                            params![sid],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(g) = gid.filter(|v| !v.is_empty()) {
                        tx.execute(
                            "DELETE FROM segment_revisions WHERE group_id = ?1",
                            params![g],
                        )?;
                    } else {
                        tx.execute(
                            "DELETE FROM segment_revisions WHERE segment_id = ?1",
                            params![sid],
                        )?;
                    }
                }
                if has_segment_edits {
                    tx.execute(
                        "DELETE FROM segment_edits WHERE segment_id = ?1",
                        params![sid],
                    )?;
                }
                if has_semantic_vectors {
                    tx.execute(
                        "DELETE FROM semantic_vectors
                         WHERE kind = 'segment'
                           AND ref_id IN (?1, ?2)",
                        params![format!("s:{sid}"), sid.to_string()],
                    )?;
                }
                deleted_segments +=
                    tx.execute("DELETE FROM segments WHERE id = ?1", params![sid])?;
            }
            crate::voice_review::prune_memory_from_reviews(&tx, memory_id)?;

            let mut audio_paths = Vec::new();
            let now_iso = to_iso(Utc::now());
            if deleted_segments > 0 {
                Self::clamp_watermarks_tx(&tx, &now_iso)?;
            }
            for aid in candidate_audio_ids {
                let still_used_seg: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM segments WHERE audio_id = ?1)",
                    params![aid],
                    |r| r.get(0),
                )?;
                let still_used_span: bool = if has_spans {
                    tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM segment_audio_spans WHERE audio_id = ?1)",
                        params![aid],
                        |r| r.get(0),
                    )?
                } else {
                    false
                };
                // Never unlink a clip that still has untranscribed tail speech in queue.
                let still_queued: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audio_transcription_queue WHERE audio_id = ?1)",
                    params![aid],
                    |r| r.get(0),
                )?;
                if still_used_seg || still_used_span || still_queued {
                    continue;
                }
                let Some(rel_path) = tx
                    .query_row(
                        "SELECT path FROM audio WHERE id = ?1",
                        params![aid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                else {
                    continue;
                };
                tx.execute(
                    "DELETE FROM transcription_failures WHERE audio_id = ?1",
                    params![aid],
                )?;
                tx.execute(
                    "UPDATE recording_receipts SET deleted_at = ?1, pcm_sha256 = NULL, audio_id = NULL WHERE audio_id = ?2",
                    params![now_iso, aid],
                )?;
                tx.execute("DELETE FROM audio WHERE id = ?1", params![aid])?;
                audio_paths.push(rel_path);
            }

            tx.commit()?;
            (deleted_segments, audio_paths)
        };

        let deleted_audio = audio_paths.len();
        let mut audio_files_deleted = 0usize;
        let mut unlink_errors = 0usize;
        for rel_path in audio_paths {
            match resolve_safe_audio_path(&self.audio_dir, &rel_path) {
                Ok(Some(safe_path)) => match std::fs::remove_file(&safe_path) {
                    Ok(()) => audio_files_deleted += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {
                        unlink_errors += 1;
                    }
                },
                Ok(None) | Err(_) => {}
            }
        }
        let _ = unlink_errors;

        Ok(Some(PurgedMemoryOutcome {
            ok: true,
            deleted: true,
            permanent: true,
            id: format!("m:{memory_id}"),
            deleted_segments,
            deleted_audio,
            audio_files_deleted,
        }))
    }

    pub fn insert_memory(
        &self,
        source_name: &str,
        source_kind: &str,
        kind: &str,
        text: &str,
        title: Option<&str>,
        created_at: DateTime<Utc>,
    ) -> Result<i64, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.conn.lock().unwrap();
        let source_id = Self::ensure_source_inner(&conn, source_name, source_kind)?;
        let created_iso = to_iso(created_at);
        conn.execute(
            "INSERT INTO memories(source_id, created_at, kind, text, title)
             VALUES (?, ?, ?, ?, ?)",
            params![source_id, created_iso, kind, text, title],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn insert_memory_by_source_id(
        &self,
        source_id: i64,
        kind: &str,
        text: &str,
        title: Option<&str>,
        covers_from: Option<&str>,
        covers_to: Option<&str>,
        created_at: DateTime<Utc>,
    ) -> Result<i64, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.conn.lock().unwrap();
        let created_iso = to_iso(created_at);
        conn.execute(
            "INSERT INTO memories(source_id, created_at, kind, text, title, covers_from, covers_to)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
            params![source_id, created_iso, kind, text, title, covers_from, covers_to],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Missing means the first run. A damaged checkpoint must never replay old transcripts.
    pub(crate) fn parse_watermarks(raw: Option<String>) -> Result<BTreeMap<String, i64>, StoreError> {
        let Some(raw) = raw else { return Ok(BTreeMap::new()) };
        let invalid = || StoreError::Sqlite("整理水位线损坏，请从备份恢复后重试".into());
        let marks: BTreeMap<String, i64> = serde_json::from_str(&raw).map_err(|_| invalid())?;
        for (source, segment) in &marks {
            let id = source.parse::<i64>().map_err(|_| invalid())?;
            if id <= 0 || id.to_string() != *source || *segment <= 0 {
                return Err(invalid());
            }
        }
        Ok(marks)
    }

    /// Atomically commit an organized batch of memory drafts and advance `organizer.watermarks[source_id]`
    /// inside a single SQLite transaction. If the stored watermark is already `>= max_segment_id`,
    /// skips all inserts and returns `Ok(0)`.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_organized_batch(
        &self,
        source_id: i64,
        max_segment_id: i64,
        drafts: &[DraftMemory],
        covers_from: Option<&str>,
        covers_to: Option<&str>,
        created_at: DateTime<Utc>,
    ) -> Result<usize, StoreError> {
        self.commit_organized_batch_with_failpoint(
            source_id,
            max_segment_id,
            drafts,
            covers_from,
            covers_to,
            created_at,
            BatchCommitFailpoint::None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn commit_organized_batch_with_failpoint(
        &self,
        source_id: i64,
        max_segment_id: i64,
        drafts: &[DraftMemory],
        covers_from: Option<&str>,
        covers_to: Option<&str>,
        created_at: DateTime<Utc>,
        failpoint: BatchCommitFailpoint,
    ) -> Result<usize, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        if drafts.is_empty() {
            return Err(StoreError::Sqlite(
                "cannot commit empty organized memory batch".to_string(),
            ));
        }

        self.commit_scene(source_id, max_segment_id, drafts, covers_from, covers_to,
            created_at, failpoint, &[], None, None).map(|(count, _)| count)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_scene(
        &self,
        source_id: i64,
        max_segment_id: i64,
        drafts: &[DraftMemory],
        covers_from: Option<&str>,
        covers_to: Option<&str>,
        created_at: DateTime<Utc>,
        failpoint: BatchCommitFailpoint,
        evidence: &[SegmentItem],
        refresh: Option<i64>,
        previous: Option<&voice_scenes::Previous>,
    ) -> Result<(usize, Vec<i64>), StoreError> {
        let mut source_max_ids = BTreeMap::new();
        source_max_ids.insert(source_id, max_segment_id);
        self.commit_multi_source_scene(
            &source_max_ids,
            source_id,
            drafts,
            covers_from,
            covers_to,
            created_at,
            failpoint,
            evidence,
            refresh,
            previous,
            false,
            &[],
            &[],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_multi_source_scene(
        &self,
        source_max_ids: &BTreeMap<i64, i64>,
        fallback_source: i64,
        drafts: &[DraftMemory],
        covers_from: Option<&str>,
        covers_to: Option<&str>,
        created_at: DateTime<Utc>,
        failpoint: BatchCommitFailpoint,
        evidence: &[SegmentItem],
        refresh: Option<i64>,
        previous: Option<&voice_scenes::Previous>,
        has_retry: bool,
        skipped_retry_ids: &[i64],
        skipped_segment_ids: &[i64],
    ) -> Result<(usize, Vec<i64>), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let created_iso = to_iso(created_at);
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        let raw = tx
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?",
                params![KV_ORGANIZER_WATERMARKS],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let mut watermarks = Self::parse_watermarks(raw)?;

        let has_unlinked = if !evidence.is_empty() {
            evidence.iter().any(|s| {
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM voice_evidence WHERE segment_id = ?)",
                    [s.id],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false)
            })
        } else {
            false
        };
        if refresh.is_none()
            && !has_retry
            && !has_unlinked
            && skipped_segment_ids.is_empty()
            && !source_max_ids.is_empty()
            && source_max_ids.iter().all(|(sid, max_id)| {
                watermarks.get(&sid.to_string()).copied().unwrap_or(0) >= *max_id
            })
        {
            return Ok((0, Vec::new()));
        }

        let inserted = voice_scenes::save(
            &tx,
            fallback_source,
            evidence,
            drafts,
            refresh,
            previous,
            covers_from,
            covers_to,
            &created_iso,
            failpoint,
        )?;
        if !skipped_retry_ids.is_empty() && has_table_inner(&tx, "voice_retry") {
            for &sid in skipped_retry_ids {
                tx.execute("DELETE FROM voice_retry WHERE segment_id = ?1", params![sid])?;
            }
        }
        if !skipped_segment_ids.is_empty() && has_table_inner(&tx, "segment_revisions") {
            for &sid in skipped_segment_ids {
                let manually_edited: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM segment_edits WHERE segment_id = ?1 AND previous_text <> new_text)",
                        params![sid],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                if !manually_edited {
                    tx.execute(
                        "INSERT INTO segment_revisions(segment_id, revised_text, skipped, group_id, model, updated_at)
                         VALUES (?1, '', 1, '', '', ?2)
                         ON CONFLICT(segment_id) DO UPDATE SET skipped = 1, group_id = '', updated_at = excluded.updated_at",
                        params![sid, created_iso],
                    )?;
                }
            }
        }
        if refresh.is_none() {
            for (sid, max_id) in source_max_ids {
                let key = sid.to_string();
                let existing = watermarks.get(&key).copied().unwrap_or(0);
                watermarks.insert(key, (*max_id).max(existing));
            }
        }
        if failpoint == BatchCommitFailpoint::FailWatermarkWrite {
            return Err(StoreError::Sqlite(
                "injected failpoint at watermark write".to_string(),
            ));
        }
        let wm_json =
            serde_json::to_string(&watermarks).map_err(|e| StoreError::Sqlite(e.to_string()))?;
        tx.execute(
            "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![KV_ORGANIZER_WATERMARKS, wm_json, created_iso],
        )?;

        tx.commit()?;
        Ok(inserted)
    }

    pub(crate) fn segment_revision_groups(
        &self,
        segment_ids: &[i64],
    ) -> Result<BTreeMap<i64, String>, StoreError> {
        if segment_ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT segment_id, group_id FROM segment_revisions
             WHERE segment_id IN (SELECT value FROM json_each(?))
               AND group_id <> ''",
        )?;
        let rows = stmt.query_map([serde_json::json!(segment_ids).to_string()], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (id, gid) = row?;
            out.insert(id, gid);
        }
        Ok(out)
    }

    fn clamp_watermarks_tx(tx: &Connection, now_iso: &str) -> Result<(), StoreError> {
        let raw = tx
            .query_row(
                "SELECT value FROM app_kv WHERE key = ?",
                params![KV_ORGANIZER_WATERMARKS],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(());
        };
        let Ok(mut watermarks) = Self::parse_watermarks(Some(raw)) else {
            // Preserve corrupt watermarks untouched so fail-closed checks still catch them.
            return Ok(());
        };
        let mut changed = false;
        let mut to_remove = Vec::new();
        for (key, wm) in watermarks.iter_mut() {
            let Ok(source_id) = key.parse::<i64>() else {
                continue;
            };
            let max_id: i64 = tx.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM segments WHERE source_id = ?1",
                params![source_id],
                |r| r.get(0),
            )?;
            if max_id == 0 {
                to_remove.push(key.clone());
                changed = true;
            } else if *wm > max_id {
                *wm = max_id;
                changed = true;
            }
        }
        for key in to_remove {
            watermarks.remove(&key);
        }
        if changed {
            let wm_json =
                serde_json::to_string(&watermarks).map_err(|e| StoreError::Sqlite(e.to_string()))?;
            tx.execute(
                "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![KV_ORGANIZER_WATERMARKS, wm_json, now_iso],
            )?;
        }
        Ok(())
    }

    pub fn list_unorganized_segments(
        &self,
        watermarks: &BTreeMap<String, i64>,
    ) -> Result<Vec<(i64, SegmentItem)>, StoreError> {
        self.list_unorganized_for_source(watermarks, None)
    }

    pub(crate) fn list_unorganized_for_source(
        &self,
        watermarks: &BTreeMap<String, i64>,
        source: Option<i64>,
    ) -> Result<Vec<(i64, SegmentItem)>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seg.source_id, seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                    seg.language, seg.text, seg.speaker, seg.speaker_label, a.path, seg.speaker_confirmed,
                    EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                    EXISTS(SELECT 1 FROM voice_evidence WHERE segment_id=seg.id),
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
             FROM segments seg
             JOIN sources s ON s.id = seg.source_id
             LEFT JOIN audio a ON a.id = seg.audio_id
             LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
             WHERE ?1 IS NULL OR seg.source_id=?1
             ORDER BY seg.started_at ASC, seg.id ASC",
        )?;
        let rows = stmt
            .query_map([source], |r| {
                let source_id: i64 = r.get(0)?;
                let audio_path: Option<String> = r.get(11)?;
                Ok((
                    source_id,
                    r.get::<_, bool>(14)?,
                    audio_path,
                    SegmentItem {
                        id: r.get(1)?,
                        source: r.get(2)?,
                        source_kind: r.get(3)?,
                        audio_id: r.get(4)?,
                        started_at: r.get(5)?,
                        ended_at: r.get(6)?,
                        language: r.get(7)?,
                        text: r.get(8)?,
                        speaker: r.get(9)?,
                        speaker_label: r.get(10)?,
                        speaker_confirmed: r.get(12)?,
                        text_corrected: r.get(13)?,
                        revised_text: r.get(15)?,
                        skipped: r.get::<_, i64>(16)? != 0,
                        has_audio: false,
                    },
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let retry = voice_scenes::dirty(&conn)?;
        Ok(rows
            .into_iter()
            .filter_map(|(source_id, linked, audio_path, mut seg)| {
                let wm = watermarks.get(&source_id.to_string()).copied().unwrap_or(0);
                let unlinked_pending =
                    !linked && !seg.skipped && (seg.id > wm || !seg.text_corrected);
                if unlinked_pending || retry.contains_key(&seg.id) {
                    seg.has_audio = audio_path
                        .as_deref()
                        .is_some_and(|p| !p.is_empty() && self.audio_dir.join(p).is_file());
                    Some((source_id, seg))
                } else {
                    None
                }
            })
            .collect())
    }

    pub fn pending_unorganized_count(
        &self,
        watermarks: &BTreeMap<String, i64>,
    ) -> Result<usize, StoreError> {
        let conn = self.conn.lock().unwrap();
        let retry = voice_scenes::dirty(&conn)?;
        let mut stmt = conn.prepare(
            "SELECT seg.source_id, seg.id,
                    EXISTS(SELECT 1 FROM voice_evidence WHERE segment_id=seg.id),
                    EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
             FROM segments seg
             LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id",
        )?;
        let mut count = 0usize;
        let iter = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, bool>(3)?,
                r.get::<_, i64>(4)? != 0,
            ))
        })?;
        for row in iter {
            let (source_id, seg_id, linked, text_corrected, skipped) = row?;
            let wm = watermarks.get(&source_id.to_string()).copied().unwrap_or(0);
            let unlinked_pending = !linked && !skipped && (seg_id > wm || !text_corrected);
            if unlinked_pending || retry.contains_key(&seg_id) {
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn get_conversation_context(
        &self,
        memory_id: i64,
    ) -> Result<Option<(MemoryItem, Vec<SegmentItem>)>, StoreError> {
        let conn = self.conn.lock().unwrap();
        if has_table_inner(&conn, "memory_deletions") {
            let deleted: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id = ?)",
                    params![memory_id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if deleted {
                return Ok(None);
            }
        }
        let mem_row: Option<(i64, MemoryItem)> = conn
            .query_row(
                "SELECT m.source_id, m.id, s.name, s.kind, m.created_at, m.kind, m.text,
                        m.covers_from, m.covers_to, m.confidence, m.title, m.details,
                        m.edited_at, m.edited_by
                 FROM memories m
                 JOIN sources s ON s.id = m.source_id
                 WHERE m.id = ?",
                params![memory_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        MemoryItem {
                            id: r.get(1)?,
                            source: r.get(2)?,
                            source_kind: r.get(3)?,
                            created_at: r.get(4)?,
                            kind: r.get(5)?,
                            text: r.get(6)?,
                            covers_from: r.get(7)?,
                            covers_to: r.get(8)?,
                            confidence: r.get(9)?,
                            title: r.get(10)?,
                            details: r.get(11)?,
                            edited_at: r.get(12)?,
                            edited_by: r.get(13)?,
                        },
                    ))
                },
            )
            .optional()?;
        let Some((source_id, mem)) = mem_row else {
            return Ok(None);
        };
        let segs = match (&mem.covers_from, &mem.covers_to) {
            (Some(from), Some(to)) => {
                let mut stmt = conn.prepare(
                    "SELECT seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                            seg.language, seg.text, seg.speaker, seg.speaker_label, a.path, seg.speaker_confirmed,
                            EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                            CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                            CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
                     FROM segments seg
                     JOIN sources s ON s.id = seg.source_id
                     LEFT JOIN audio a ON a.id = seg.audio_id
                     LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
                     WHERE EXISTS(SELECT 1 FROM voice_evidence e WHERE e.memory_id=?4 AND e.segment_id=seg.id)
                        OR (seg.source_id = ?1
                          AND NOT EXISTS(SELECT 1 FROM voice_evidence e WHERE e.memory_id=?4)
                          AND NOT EXISTS(SELECT 1 FROM memories WHERE id=?4 AND json_type(CASE WHEN json_valid(details) THEN details END,'$.segment_ids')='array')
                          AND seg.started_at >= ?2 AND seg.started_at <= ?3)
                     ORDER BY seg.started_at ASC, seg.id ASC
                     LIMIT 500",
                )?;
                let rows = stmt
                    .query_map(params![source_id, from, to, memory_id], |r| map_segment_row(r, &self.audio_dir))?
                    .collect::<Result<Vec<_>, _>>()?;
                rows
            }
            _ => Vec::new(),
        };
        Ok(Some((mem, segs)))
    }

    pub fn insert_segment(
        &self,
        source_name: &str,
        source_kind: &str,
        started_at: DateTime<Utc>,
        ended_at: DateTime<Utc>,
        language: Option<&str>,
        text: &str,
    ) -> Result<i64, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let conn = self.conn.lock().unwrap();
        let source_id = Self::ensure_source_inner(&conn, source_name, source_kind)?;
        conn.execute(
            "INSERT INTO segments(source_id, started_at, ended_at, language, text)
             VALUES (?, ?, ?, ?, ?)",
            params![source_id, to_iso(started_at), to_iso(ended_at), language, text],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Unified SQLite feed query applying category permissions, source restrictions, kind filters,
    /// and FTS5/LIKE search strictly inside SQL BEFORE `LIMIT ? OFFSET ?`.
    pub fn query_feed(&self, policy: &ReadPolicy, query: &FeedQuery) -> Result<FeedPage, StoreError> {
        self.query_feed_for_audio(policy, query, None)
    }

    pub fn query_feed_for_audio(
        &self,
        policy: &ReadPolicy,
        query: &FeedQuery,
        audio_id: Option<i64>,
    ) -> Result<FeedPage, StoreError> {
        self.query_feed_for_device(policy, query, audio_id, None)
    }

    // Facets span every page. A transcript grant alone never reveals a
    // memory-only source and vice versa.
    pub fn timeline_devices(&self, policy: &ReadPolicy) -> Result<Vec<String>, StoreError> {
        let conn = self.conn.lock().unwrap();
        if !has_table_inner(&conn, "voice_evidence") {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT name FROM sources s WHERE
               (?1 AND EXISTS(SELECT 1 FROM segments WHERE source_id=s.id))
               OR (?2 AND (
                 EXISTS(SELECT 1 FROM memories m JOIN voice_evidence e ON e.memory_id=m.id
                   WHERE m.source_id=s.id AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id))
                 OR EXISTS(SELECT 1 FROM memory_sources ms JOIN memories m ON m.id=ms.memory_id
                   WHERE ms.source_id=s.id AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id))
               ))
             ORDER BY name"
        )?;
        let mut names = stmt.query_map(params![policy.can_read_transcripts, policy.can_read_activity],
            |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        names.retain(|name| policy.allows_source(name));
        Ok(names)
    }

    pub fn query_feed_for_device(
        &self,
        policy: &ReadPolicy,
        query: &FeedQuery,
        audio_id: Option<i64>,
        device: Option<&str>,
    ) -> Result<FeedPage, StoreError> {
        let redact = |mut page: FeedPage| {
            if !policy.can_read_transcripts || !policy.can_read_admin {
                for item in &mut page.items {
                    if let FeedItem::Memory(m) = item {
                        m.apply_transcript_policy(policy);
                    }
                }
            }
            page
        };
        let limit = query.limit.clamp(1, 100);
        let offset = query.offset.min(100_000);
        let q = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let kind = query
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (want_memories, want_segments) = match kind {
            Some("timeline" | "voice_timeline") => (policy.can_read_activity, policy.can_read_transcripts && audio_id.is_none()),
            Some("segment") => (false, policy.can_read_transcripts),
            Some("profile") => (policy.can_read_profile, false),
            Some(_) => (policy.can_read_activity, false),
            None => (policy.can_read_activity || policy.can_read_profile, audio_id.is_none() && policy.can_read_transcripts),
        };

        let device = device.filter(|_| matches!(kind, Some("timeline" | "voice_timeline")));
        let source_filter = policy.resolve_source_filter(query.source.as_deref());
        let default_mode = match q {
            None => "list",
            Some(term) if term.chars().count() >= 3 => "fts5_trigram",
            Some(_) => "like",
        };

        if (audio_id.is_some() && !policy.can_read_transcripts)
            || source_filter == SourceFilter::DeniedEmpty || (!want_memories && !want_segments) {
            return Ok(FeedPage {
                items: Vec::new(),
                has_more: false,
                offset,
                next_offset: None,
                search_mode: default_mode,
            });
        }

        let conn = self.conn.lock().unwrap();
        let use_fts = q.is_some_and(|term| term.chars().count() >= 3);

        if use_fts {
            let term = q.unwrap();
            if let Ok(page) = self.run_query_feed_inner(
                &conn,
                want_memories,
                want_segments,
                policy.can_read_activity,
                policy.can_read_profile,
                &source_filter,
                kind,
                Some(term),
                query.since.as_deref(),
                query.until.as_deref(),
                query.date.as_deref(),
                audio_id,
                device,
                true,
                limit,
                offset,
            ) {
                return Ok(redact(page));
            }
        }

        self.run_query_feed_inner(
            &conn,
            want_memories,
            want_segments,
            policy.can_read_activity,
            policy.can_read_profile,
            &source_filter,
            kind,
            q,
            query.since.as_deref(),
            query.until.as_deref(),
            query.date.as_deref(),
            audio_id,
            device,
            false,
            limit,
            offset,
        ).map(redact)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_query_feed_inner(
        &self,
        conn: &Connection,
        want_memories: bool,
        want_segments: bool,
        allow_activity: bool,
        allow_profile: bool,
        source_filter: &SourceFilter,
        kind: Option<&str>,
        q: Option<&str>,
        since: Option<&str>,
        until: Option<&str>,
        date: Option<&str>,
        audio_id: Option<i64>,
        device: Option<&str>,
        use_fts: bool,
        limit: usize,
        offset: usize,
    ) -> Result<FeedPage, StoreError> {
        let since = since.map(str::trim).filter(|s| !s.is_empty());
        let until = until.map(str::trim).filter(|s| !s.is_empty());
        let date = date.map(str::trim).filter(|s| !s.is_empty());
        let mut branches: Vec<String> = Vec::with_capacity(2);
        let mut bind: Vec<SqlValue> = Vec::new();

        let timeline = matches!(kind,Some("timeline" | "voice_timeline")) && has_table_inner(conn,"voice_evidence");
        let has_mem_sources = has_table_inner(conn, "memory_sources");
        if want_memories {
            let mut clauses: Vec<String> = Vec::new();
            if let Some(id)=audio_id {
                clauses.push("EXISTS(SELECT 1 FROM voice_evidence ve JOIN segments es ON es.id=ve.segment_id WHERE ve.memory_id=m.id AND es.audio_id=?)".to_owned());
                bind.push(SqlValue::from(id));
            }
            if has_table_inner(conn, "memory_deletions") {
                clauses.push(
                    "NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
                        .to_string(),
                );
            }
            append_source_filter(source_filter, "s.name", &mut clauses, &mut bind);
            if !allow_profile {
                clauses.push("m.kind != 'profile'".to_string());
            }
            if !allow_activity {
                clauses.push("m.kind = 'profile'".to_string());
            }
            if (kind == Some("voice_timeline") || device.is_some()) && timeline {
                clauses.push("EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id=m.id)".into());
            } else if let Some(k) = kind.filter(|_| !timeline) {
                clauses.push("m.kind = ?".to_string());
                bind.push(SqlValue::from(k.to_string()));
            }
            if let Some(s) = since {
                clauses.push("COALESCE(m.covers_from,m.created_at) >= ?".to_string());
                bind.push(SqlValue::from(s.to_string()));
            }
            if let Some(u) = until {
                clauses.push("COALESCE(m.covers_from,m.created_at) <= ?".to_string());
                bind.push(SqlValue::from(u.to_string()));
            }
            if let Some(d) = date {
                clauses.push("COALESCE(m.covers_from,m.created_at) LIKE ? ESCAPE '\\'".to_string());
                bind.push(SqlValue::from(format!("{}%", escape_like(d))));
            }
            if let Some(term) = q {
                let like_pattern = format!("%{}%", escape_like(term));
                if use_fts {
                    let match_expr = format!("\"{}\"", term.replace('"', "\"\""));
                    clauses.push(
                        "(m.id IN (SELECT rowid FROM memories_fts WHERE memories_fts MATCH ?) \
                         OR COALESCE(m.title, '') LIKE ? ESCAPE '\\')"
                            .to_string(),
                    );
                    bind.push(SqlValue::from(match_expr));
                    bind.push(SqlValue::from(like_pattern));
                } else {
                    clauses.push(
                        "(m.text LIKE ? ESCAPE '\\' OR COALESCE(m.title, '') LIKE ? ESCAPE '\\')"
                            .to_string(),
                    );
                    bind.push(SqlValue::from(like_pattern.clone()));
                    bind.push(SqlValue::from(like_pattern));
                }
            }
            if let Some(name) = device {
                if has_mem_sources {
                    clauses.push(
                        "(s.name = ? OR EXISTS(SELECT 1 FROM memory_sources ms JOIN sources src ON src.id = ms.source_id WHERE ms.memory_id = m.id AND src.name = ?))"
                            .to_string(),
                    );
                    bind.push(SqlValue::from(name.to_owned()));
                    bind.push(SqlValue::from(name.to_owned()));
                } else {
                    clauses.push("s.name = ?".to_string());
                    bind.push(SqlValue::from(name.to_owned()));
                }
            }
            let where_sql = if clauses.is_empty() {
                "1=1".to_string()
            } else {
                clauses.join(" AND ")
            };
            let details_expr = if timeline && audio_id.is_none() {
                let clips = "(SELECT json_group_array(json_object('source',name,'audio_id',audio_id,
                    'segment_id',sid,'time',started_at,'text',raw) ORDER BY started_at,sid) FROM (
                    SELECT s.name,seg.audio_id,min(seg.id) sid,min(seg.started_at) started_at,
                           CASE WHEN seg.audio_id IS NULL THEN seg.text END raw
                    FROM voice_evidence e
                    JOIN segments seg ON seg.id=e.segment_id
                    JOIN sources s ON s.id=seg.source_id
                    WHERE e.memory_id=m.id
                    GROUP BY s.name,coalesce(seg.audio_id,-seg.id)))";
                format!("CASE WHEN EXISTS(SELECT 1 FROM voice_evidence WHERE memory_id=m.id)
                    THEN json_set(CASE WHEN json_valid(m.details) THEN m.details ELSE '{{}}' END,
                      '$.recordings',json({clips}))
                    ELSE m.details END")
            } else {
                "m.details".to_owned()
            };
            let memory_sql = format!(
                "SELECT COALESCE(m.covers_from,m.created_at) AS sort_time, 0 AS kind_rank, m.id AS item_id, 'memory' AS row_type, \
                        s.name AS src_name, s.kind AS src_kind, m.created_at AS created_at, m.kind AS item_kind, m.text AS text, \
                        m.covers_from AS covers_from, m.covers_to AS covers_to, m.confidence AS confidence, \
                        m.title AS title, {details_expr} AS details, m.edited_at AS edited_at, m.edited_by AS edited_by, \
                        NULL AS audio_id, NULL AS ended_at, NULL AS language, NULL AS speaker, NULL AS speaker_label, NULL AS audio_path, NULL AS speaker_confirmed, NULL AS text_corrected, NULL AS revised_text, 0 AS skipped \
                 FROM memories m \
                 JOIN sources s ON s.id = m.source_id \
                 WHERE {where_sql}"
            );
            branches.push(memory_sql);
        }

        if want_segments {
            let has_seg_edits = has_table_inner(conn, "segment_edits");
            let has_seg_rev = has_table_inner(conn, "segment_revisions");
            let mut clauses: Vec<String> = Vec::new();
            if let Some(id) = audio_id {
                clauses.push("seg.audio_id = ?".into());
                bind.push(SqlValue::from(id));
            }
            if let Some(name) = device {
                clauses.push("s.name=?".into());
                bind.push(SqlValue::from(name.to_owned()));
            }
            if timeline && want_memories {
                clauses.push("NOT EXISTS(SELECT 1 FROM voice_evidence e JOIN memories m ON m.id=e.memory_id
                  WHERE e.segment_id=seg.id
                  AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id))".into());
            }
            if timeline && has_seg_rev {
                if has_seg_edits {
                    clauses.push("NOT (NOT EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text)
                      AND EXISTS(SELECT 1 FROM segment_revisions sr2 WHERE sr2.segment_id=seg.id AND sr2.skipped=1))".into());
                } else {
                    clauses.push("NOT EXISTS(SELECT 1 FROM segment_revisions sr2 WHERE sr2.segment_id=seg.id AND sr2.skipped=1)".into());
                }
            }
            append_source_filter(source_filter, "s.name", &mut clauses, &mut bind);
            if let Some(s) = since {
                clauses.push("seg.started_at >= ?".to_string());
                bind.push(SqlValue::from(s.to_string()));
            }
            if let Some(u) = until {
                clauses.push("seg.started_at <= ?".to_string());
                bind.push(SqlValue::from(u.to_string()));
            }
            if let Some(d) = date {
                clauses.push("seg.started_at LIKE ? ESCAPE '\\'".to_string());
                bind.push(SqlValue::from(format!("{}%", escape_like(d))));
            }
            if let Some(term) = q {
                if use_fts {
                    let match_expr = format!("\"{}\"", term.replace('"', "\"\""));
                    clauses.push(
                        "seg.id IN (SELECT rowid FROM segments_fts WHERE segments_fts MATCH ?)"
                            .to_string(),
                    );
                    bind.push(SqlValue::from(match_expr));
                } else {
                    let like_pattern = format!("%{}%", escape_like(term));
                    clauses.push("seg.text LIKE ? ESCAPE '\\'".to_string());
                    bind.push(SqlValue::from(like_pattern));
                }
            }
            let where_sql = if clauses.is_empty() {
                "1=1".to_string()
            } else {
                clauses.join(" AND ")
            };
            let text_corrected_expr = if has_seg_edits {
                "EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text)"
            } else {
                "0"
            };
            let revised_text_expr = match (has_seg_rev, has_seg_edits) {
                (true, true) => "CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END",
                (true, false) => "sr.revised_text",
                (false, _) => "NULL",
            };
            let skipped_expr = match (has_seg_rev, has_seg_edits) {
                (true, true) => "CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END",
                (true, false) => "COALESCE(sr.skipped, 0)",
                (false, _) => "0",
            };
            let rev_join = if has_seg_rev {
                "LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id"
            } else {
                ""
            };
            branches.push(format!(
                "SELECT seg.started_at AS sort_time, 1 AS kind_rank, seg.id AS item_id, 'segment' AS row_type, \
                        s.name AS src_name, s.kind AS src_kind, seg.started_at AS created_at, 'segment' AS item_kind, seg.text AS text, \
                        NULL AS covers_from, NULL AS covers_to, NULL AS confidence, \
                        NULL AS title, NULL AS details, NULL AS edited_at, NULL AS edited_by, \
                        seg.audio_id AS audio_id, seg.ended_at AS ended_at, seg.language AS language, \
                        seg.speaker AS speaker, seg.speaker_label AS speaker_label, a.path AS audio_path, seg.speaker_confirmed AS speaker_confirmed, \
                        {text_corrected_expr} AS text_corrected, \
                        {revised_text_expr} AS revised_text, \
                        {skipped_expr} AS skipped \
                 FROM segments seg \
                 JOIN sources s ON s.id = seg.source_id \
                 LEFT JOIN audio a ON a.id = seg.audio_id \
                 {rev_join} \
                 WHERE {where_sql}"
            ));
        }

        bind.push(SqlValue::from((limit + 1) as i64));
        bind.push(SqlValue::from(offset as i64));

        let order = if audio_id.is_some() { "sort_time ASC, item_id ASC" } else { "sort_time DESC, kind_rank ASC, item_id DESC" };
        let sql = format!(
            "SELECT sort_time, kind_rank, item_id, row_type, \
                    src_name, src_kind, created_at, item_kind, text, \
                    covers_from, covers_to, confidence, title, details, edited_at, edited_by, \
                    audio_id, ended_at, language, speaker, speaker_label, audio_path, speaker_confirmed, text_corrected, revised_text, skipped \
             FROM ({}) \
             ORDER BY {order} \
             LIMIT ? OFFSET ?",
            branches.join(" UNION ALL ")
        );

        let mut stmt = conn.prepare(&sql)?;
        let mut rows: Vec<FeedItem> = stmt
            .query_map(params_from_iter(bind), |r| {
                let row_type: String = r.get(3)?;
                if row_type == "memory" {
                    Ok(FeedItem::Memory(MemoryItem {
                        id: r.get(2)?,
                        source: r.get(4)?,
                        source_kind: r.get(5)?,
                        created_at: r.get(6)?,
                        kind: r.get(7)?,
                        text: r.get(8)?,
                        covers_from: r.get(9)?,
                        covers_to: r.get(10)?,
                        confidence: r.get(11)?,
                        title: r.get(12)?,
                        details: r.get(13)?,
                        edited_at: r.get(14)?,
                        edited_by: r.get(15)?,
                    }))
                } else {
                    let seg_id: i64 = r.get(2)?;
                    let audio_path: Option<String> = r.get(21)?;
                    let has_audio = audio_path
                        .as_deref()
                        .is_some_and(|p| !p.is_empty() && self.audio_dir.join(p).is_file())
                        || Self::has_remote_media_ref(&conn, seg_id);
                    Ok(FeedItem::Segment(SegmentItem {
                        id: seg_id,
                        source: r.get(4)?,
                        source_kind: r.get(5)?,
                        audio_id: r.get(16)?,
                        started_at: r.get(6)?,
                        ended_at: r.get(17)?,
                        language: r.get(18)?,
                        text: r.get(8)?,
                        speaker: r.get(19)?,
                        speaker_label: r.get(20)?,
                        speaker_confirmed: r.get(22)?,
                        text_corrected: r.get(23)?,
                        revised_text: r.get(24)?,
                        skipped: r.get::<_, i64>(25)? != 0,
                        has_audio,
                    }))
                }
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let has_more = rows.len() > limit;
        if has_more {
            rows.truncate(limit);
        }
        let next_offset = if has_more {
            Some(offset + rows.len())
        } else {
            None
        };
        let search_mode = match (q, use_fts) {
            (None, _) => "list",
            (Some(_), true) => "fts5_trigram",
            (Some(_), false) => "like",
        };
        Ok(FeedPage {
            items: rows,
            has_more,
            offset,
            next_offset,
            search_mode,
        })
    }

    pub fn list_segments_for_policy(
        &self,
        policy: &ReadPolicy,
        limit: usize,
        offset: usize,
        source: Option<&str>,
        audio_id: Option<i64>,
    ) -> Result<(Vec<SegmentItem>, bool, Option<usize>), StoreError> {
        let page = self.query_feed_for_audio(
            policy,
            &FeedQuery {
                q: None,
                source: source.map(ToString::to_string),
                kind: Some("segment".to_string()),
                since: None,
                until: None,
                date: None,
                limit,
                offset,
            },
            audio_id,
        )?;
        let items = page
            .items
            .into_iter()
            .filter_map(|it| match it {
                FeedItem::Segment(s) => Some(s),
                FeedItem::Memory(_) => None,
            })
            .collect();
        Ok((items, page.has_more, page.next_offset))
    }

    pub fn list_memories(
        &self,
        limit: usize,
        offset: usize,
        source: Option<&str>,
        kind: Option<&str>,
    ) -> Result<(Vec<MemoryItem>, bool), StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut clauses: Vec<String> = Vec::new();
        let mut bind: Vec<SqlValue> = Vec::new();
        if has_table_inner(&conn, "memory_deletions") {
            clauses.push(
                "NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
                    .to_string(),
            );
        }

        if let Some(src) = source.filter(|s| !s.is_empty()) {
            clauses.push("(s.name = ? OR s.kind = ?)".to_string());
            bind.push(SqlValue::from(src.to_string()));
            bind.push(SqlValue::from(src.to_string()));
        }
        if let Some(k) = kind.filter(|s| !s.is_empty()) {
            clauses.push("m.kind = ?".to_string());
            bind.push(SqlValue::from(k.to_string()));
        }

        let where_sql = if clauses.is_empty() {
            "1=1".to_string()
        } else {
            clauses.join(" AND ")
        };
        let fetch_limit = (limit.clamp(1, 100) + 1) as i64;
        bind.push(SqlValue::from(fetch_limit));
        bind.push(SqlValue::from(offset as i64));

        let sql = format!(
            "SELECT m.id, s.name, s.kind, m.created_at, m.kind, m.text,
                    m.covers_from, m.covers_to, m.confidence, m.title, m.details,
                    m.edited_at, m.edited_by
             FROM memories m
             JOIN sources s ON s.id = m.source_id
             WHERE {where_sql}
             ORDER BY m.created_at DESC, m.id DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows: Vec<MemoryItem> = stmt
            .query_map(params_from_iter(bind), map_memory_row)?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = rows.len() > limit.clamp(1, 100);
        if has_more {
            rows.truncate(limit.clamp(1, 100));
        }
        Ok((rows, has_more))
    }

    /// Search memories using trigram FTS5 (`>= 3` chars) with safe LIKE fallback.
    pub fn search_memories(
        &self,
        query: &str,
        limit: usize,
        offset: usize,
        source: Option<&str>,
        kind: Option<&str>,
    ) -> Result<(Vec<MemoryItem>, bool, &'static str), StoreError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            let (items, has_more) = self.list_memories(limit, offset, source, kind)?;
            return Ok((items, has_more, "list"));
        }

        let clamped_limit = limit.clamp(1, 100);
        let conn = self.conn.lock().unwrap();
        let use_fts = trimmed.chars().count() >= 3;

        if use_fts {
            let match_expr = format!("\"{}\"", trimmed.replace('"', "\"\""));
            let mut clauses = vec!["memories_fts MATCH ?".to_string()];
            if has_table_inner(&conn, "memory_deletions") {
                clauses.push(
                    "NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
                        .to_string(),
                );
            }
            let mut bind: Vec<SqlValue> = vec![SqlValue::from(match_expr)];
            if let Some(src) = source.filter(|s| !s.is_empty()) {
                clauses.push("(s.name = ? OR s.kind = ?)".to_string());
                bind.push(SqlValue::from(src.to_string()));
                bind.push(SqlValue::from(src.to_string()));
            }
            if let Some(k) = kind.filter(|s| !s.is_empty()) {
                clauses.push("m.kind = ?".to_string());
                bind.push(SqlValue::from(k.to_string()));
            }
            bind.push(SqlValue::from((clamped_limit + 1) as i64));
            bind.push(SqlValue::from(offset as i64));

            let sql = format!(
                "SELECT m.id, s.name, s.kind, m.created_at, m.kind, m.text,
                        m.covers_from, m.covers_to, m.confidence, m.title, m.details,
                        m.edited_at, m.edited_by
                 FROM memories_fts
                 JOIN memories m ON m.id = memories_fts.rowid
                 JOIN sources s ON s.id = m.source_id
                 WHERE {}
                 ORDER BY m.created_at DESC, m.id DESC
                 LIMIT ? OFFSET ?",
                clauses.join(" AND ")
            );
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(iter) = stmt.query_map(params_from_iter(bind), map_memory_row) {
                    if let Ok(mut rows) = iter.collect::<Result<Vec<_>, _>>() {
                        let has_more = rows.len() > clamped_limit;
                        if has_more {
                            rows.truncate(clamped_limit);
                        }
                        return Ok((rows, has_more, "fts5_trigram"));
                    }
                }
            }
        }

        // LIKE fallback (short query < 3 chars, or FTS5 fallback)
        let like_pattern = format!("%{}%", escape_like(trimmed));
        let mut clauses = vec!["(m.text LIKE ? ESCAPE '\\' OR COALESCE(m.title, '') LIKE ? ESCAPE '\\')".to_string()];
        if has_table_inner(&conn, "memory_deletions") {
            clauses.push(
                "NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
                    .to_string(),
            );
        }
        let mut bind: Vec<SqlValue> = vec![
            SqlValue::from(like_pattern.clone()),
            SqlValue::from(like_pattern),
        ];
        if let Some(src) = source.filter(|s| !s.is_empty()) {
            clauses.push("(s.name = ? OR s.kind = ?)".to_string());
            bind.push(SqlValue::from(src.to_string()));
            bind.push(SqlValue::from(src.to_string()));
        }
        if let Some(k) = kind.filter(|s| !s.is_empty()) {
            clauses.push("m.kind = ?".to_string());
            bind.push(SqlValue::from(k.to_string()));
        }
        bind.push(SqlValue::from((clamped_limit + 1) as i64));
        bind.push(SqlValue::from(offset as i64));

        let sql = format!(
            "SELECT m.id, s.name, s.kind, m.created_at, m.kind, m.text,
                    m.covers_from, m.covers_to, m.confidence, m.title, m.details,
                    m.edited_at, m.edited_by
             FROM memories m
             JOIN sources s ON s.id = m.source_id
             WHERE {}
             ORDER BY m.created_at DESC, m.id DESC
             LIMIT ? OFFSET ?",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows: Vec<MemoryItem> = stmt
            .query_map(params_from_iter(bind), map_memory_row)?
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = rows.len() > clamped_limit;
        if has_more {
            rows.truncate(clamped_limit);
        }
        Ok((rows, has_more, "like"))
    }

    /// A manual action is an urgency hint, never a scene boundary. The same
    /// event may be delivered again after a lost HTTP response.
    pub fn request_recording_flush(&self, source: &str, event: &str, has_tail: bool) -> Result<bool, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO recording_flushes(source_id,event_id,through_audio)
             SELECT s.id,?2,a.id FROM sources s JOIN audio a ON a.source_id=s.id
             WHERE s.name=?1 AND (?3=0 OR EXISTS (
                SELECT 1 FROM recording_receipts r WHERE r.source_id=s.id
                AND r.recording_id=?2 AND r.audio_id=a.id AND r.deleted_at IS NULL))
             ORDER BY a.id DESC LIMIT 1", params![source,event,has_tail])?;
        if inserted > 0 {
            // Retry failed queued clips once per action. Successful silence has
            // no queue row. Never reconstruct jobs from missing text alone.
            tx.execute(
                "DELETE FROM transcription_failures WHERE audio_id IN (
                 SELECT q.audio_id FROM recording_flushes f JOIN sources s ON s.id=f.source_id
                 JOIN audio_transcription_queue q ON q.source_id=f.source_id AND q.audio_id<=f.through_audio
                 WHERE s.name=?1 AND f.event_id=?2
                 AND NOT EXISTS (SELECT 1 FROM segments WHERE audio_id=q.audio_id))",
                params![source,event])?;
        }
        tx.commit()?;
        Ok(inserted > 0)
    }

    pub(crate) fn ready_recording_flushes(&self) -> Result<Vec<(i64,i64)>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT f.source_id, MAX(f.through_audio) FROM recording_flushes f
             WHERE f.pending=1 AND NOT EXISTS (
                SELECT 1 FROM audio_transcription_queue q
                WHERE q.source_id=f.source_id AND q.audio_id<=f.through_audio
                AND NOT EXISTS (SELECT 1 FROM transcription_failures WHERE audio_id=q.audio_id)
                AND NOT EXISTS (SELECT 1 FROM segments WHERE audio_id=q.audio_id))
             GROUP BY f.source_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?,r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn finish_recording_flush(&self, source: i64, through: i64) -> Result<(), StoreError> {
        self.conn.lock().unwrap().execute(
            "UPDATE recording_flushes SET pending=0 WHERE pending=1 AND source_id=?1 AND through_audio<=?2",
            params![source,through])?;
        Ok(())
    }

    /// Prefer unfinished manual ranges, retaining FIFO within each priority.
    pub fn next_pending_transcription(&self) -> Result<Option<PendingTranscription>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT q.audio_id, q.source_id, s.name, a.path, q.started_at, q.ended_at, a.duration_s
                 FROM audio_transcription_queue q
                 JOIN audio a ON a.id = q.audio_id
                 JOIN sources s ON s.id = q.source_id
                 WHERE NOT EXISTS (
                     SELECT 1 FROM transcription_failures f WHERE f.audio_id = q.audio_id
                 )
                 ORDER BY EXISTS (SELECT 1 FROM recording_flushes f WHERE f.pending=1
                     AND f.source_id=q.source_id AND f.through_audio>=q.audio_id
                     AND NOT EXISTS (SELECT 1 FROM segments WHERE audio_id=q.audio_id)) DESC,
                     q.started_at ASC, q.audio_id ASC
                 LIMIT 1",
                [],
                |r| {
                    Ok(PendingTranscription {
                        audio_id: r.get(0)?,
                        source_id: r.get(1)?,
                        source_name: r.get(2)?,
                        audio_path: r.get(3)?,
                        started_at: r.get(4)?,
                        ended_at: r.get(5)?,
                        duration_s: r.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Return true if there is a pending manual flush covering `through_audio_id` for `source_id`.
    pub fn has_pending_flush_for_source(
        &self,
        source_id: i64,
        through_audio_id: i64,
    ) -> Result<bool, StoreError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM recording_flushes f
                WHERE f.pending = 1 AND f.source_id = ?1 AND f.through_audio >= ?2
            )",
            params![source_id, through_audio_id],
            |r| r.get(0),
        )?)
    }

    /// Return true if `source_id` has a pending non-failed clip not in `excluded_ids`.
    pub fn has_pending_clip_beyond_ids(
        &self,
        source_id: i64,
        excluded_ids: &[i64],
    ) -> Result<bool, StoreError> {
        let conn = self.conn.lock().unwrap();
        if excluded_ids.is_empty() {
            return Ok(conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM audio_transcription_queue q
                    WHERE q.source_id = ?1
                      AND NOT EXISTS (SELECT 1 FROM transcription_failures f WHERE f.audio_id = q.audio_id)
                )",
                params![source_id],
                |r| r.get(0),
            )?);
        }
        let placeholders = vec!["?"; excluded_ids.len()].join(", ");
        let sql = format!(
            "SELECT EXISTS(
                SELECT 1 FROM audio_transcription_queue q
                WHERE q.source_id = ?1
                  AND q.audio_id NOT IN ({placeholders})
                  AND NOT EXISTS (SELECT 1 FROM transcription_failures f WHERE f.audio_id = q.audio_id)
            )"
        );
        let mut params_vec: Vec<SqlValue> = Vec::with_capacity(excluded_ids.len() + 1);
        params_vec.push(SqlValue::from(source_id));
        for &id in excluded_ids {
            params_vec.push(SqlValue::from(id));
        }
        Ok(conn.query_row(&sql, params_from_iter(params_vec), |r| r.get(0))?)
    }

    /// Fetch a contiguous chronological batch of pending transcription jobs for the
    /// top-priority `source_id` up to `max_duration_s`.
    pub fn next_pending_transcription_batch(
        &self,
        max_duration_s: f64,
    ) -> Result<Vec<PendingTranscription>, StoreError> {
        self.next_pending_transcription_batch_excluding(max_duration_s, &std::collections::BTreeSet::new())
    }

    /// Fetch a contiguous chronological batch of pending transcription jobs while
    /// optionally skipping sources currently waiting on a held tail clip so other
    /// sources are not starved.
    pub fn next_pending_transcription_batch_excluding(
        &self,
        max_duration_s: f64,
        skip_sources: &std::collections::BTreeSet<i64>,
    ) -> Result<Vec<PendingTranscription>, StoreError> {
        let head = {
            let conn = self.conn.lock().unwrap();
            let mut stmt = conn.prepare(
                "SELECT q.audio_id, q.source_id, s.name, a.path, q.started_at, q.ended_at, a.duration_s
                 FROM audio_transcription_queue q
                 JOIN audio a ON a.id = q.audio_id
                 JOIN sources s ON s.id = q.source_id
                 WHERE NOT EXISTS (
                     SELECT 1 FROM transcription_failures f WHERE f.audio_id = q.audio_id
                 )
                 ORDER BY EXISTS (SELECT 1 FROM recording_flushes f WHERE f.pending=1
                     AND f.source_id=q.source_id AND f.through_audio>=q.audio_id
                     AND NOT EXISTS (SELECT 1 FROM segments WHERE audio_id=q.audio_id)) DESC,
                     q.started_at ASC, q.audio_id ASC",
            )?;
            let mut chosen = None;
            let iter = stmt.query_map([], |r| {
                Ok(PendingTranscription {
                    audio_id: r.get(0)?,
                    source_id: r.get(1)?,
                    source_name: r.get(2)?,
                    audio_path: r.get(3)?,
                    started_at: r.get(4)?,
                    ended_at: r.get(5)?,
                    duration_s: r.get(6)?,
                })
            })?;
            for row in iter {
                let job = row?;
                if !skip_sources.contains(&job.source_id) {
                    chosen = Some(job);
                    break;
                }
            }
            chosen
        };
        let Some(head) = head else {
            return Ok(Vec::new());
        };
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT q.audio_id, q.source_id, s.name, a.path, q.started_at, q.ended_at, a.duration_s
             FROM audio_transcription_queue q
             JOIN audio a ON a.id = q.audio_id
             JOIN sources s ON s.id = q.source_id
             WHERE q.source_id = ?1
               AND (q.started_at > ?2 OR (q.started_at = ?2 AND q.audio_id >= ?3))
               AND NOT EXISTS (
                   SELECT 1 FROM transcription_failures f WHERE f.audio_id = q.audio_id
               )
             ORDER BY q.started_at ASC, q.audio_id ASC",
        )?;
        let rows: Vec<PendingTranscription> = stmt
            .query_map(
                params![head.source_id, head.started_at, head.audio_id],
                |r| {
                    Ok(PendingTranscription {
                        audio_id: r.get(0)?,
                        source_id: r.get(1)?,
                        source_name: r.get(2)?,
                        audio_path: r.get(3)?,
                        started_at: r.get(4)?,
                        ended_at: r.get(5)?,
                        duration_s: r.get(6)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);
        drop(conn);
        if rows.is_empty() {
            return Ok(vec![head]);
        }
        Ok(crate::audio_stitch::select_contiguous_jobs(&rows, max_duration_s))
    }

    /// Atomically insert stitched utterances and their `segment_audio_spans` rows,
    /// dequeue `completed_audio_ids` from `audio_transcription_queue`, and clear their
    /// prior failure rows. Supports speaker-label updates and safe replacement on retry.
    pub fn commit_stitched_recognition(
        &self,
        source_id: i64,
        utterances: &[crate::audio_stitch::StitchedUtterance],
        completed_audio_ids: &[i64],
        speaker_failed: bool,
    ) -> Result<Vec<i64>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut ids = Vec::with_capacity(utterances.len());
        let mut inserted_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();

        // Guard against SQLite `audio.id` reuse and track unprotected clips that may have prior rows.
        // Only overlapping prior rows on the same clip are replaced — never delete an earlier
        // non-overlapping committed segment when a tail carry-over spans into the next clip.
        let mut retry_audio_ids = std::collections::BTreeSet::new();
        for &audio_id in completed_audio_ids {
            let valid_audio: Option<String> = tx
                .query_row(
                    "SELECT q.started_at FROM audio_transcription_queue q
                     JOIN audio a ON a.id = q.audio_id
                     WHERE q.audio_id = ?1 AND q.source_id = ?2 AND a.source_id = ?2
                       AND a.started_at = q.started_at",
                    params![audio_id, source_id],
                    |r| r.get(0),
                )
                .optional()?;
            if valid_audio.is_some() {
                let has_existing: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM segments WHERE audio_id = ?1 AND source_id = ?2)",
                    params![audio_id, source_id],
                    |r| r.get(0),
                )?;
                if has_existing
                    && !Self::protected_segments(&tx, audio_id)?
                    && !Self::has_active_voice_evidence(&tx, audio_id)?
                {
                    retry_audio_ids.insert(audio_id);
                }
            }
        }

        // Collect all audio IDs referenced in this commit that have unprotected old rows.
        for item in utterances {
            let text = item.utterance.text.trim();
            if text.is_empty() || item.spans.is_empty() {
                continue;
            }
            // Validate every spanned clip still belongs to this source, matches started_at, and remains queued.
            let mut valid = true;
            for span in &item.spans {
                let ok: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM audio_transcription_queue q
                        JOIN audio a ON a.id = q.audio_id
                        WHERE q.audio_id = ?1 AND q.source_id = ?2 AND a.source_id = ?2
                          AND a.started_at = q.started_at
                    )",
                    params![span.audio_id, source_id],
                    |r| r.get(0),
                )?;
                if !ok {
                    valid = false;
                    break;
                }
            }
            if !valid {
                continue;
            }
            let primary_audio_id = item.primary_audio_id;
            // Idempotency guard when recovering an uncommitted tail or retrying speaker ID.
            let existing_row: Option<(i64, Option<String>, i64)> = tx
                .query_row(
                    "SELECT id, speaker_label, speaker_confirmed FROM segments
                     WHERE source_id = ?1 AND audio_id = ?2
                       AND started_at = ?3 AND ended_at = ?4 AND text = ?5
                     ORDER BY id LIMIT 1",
                    params![
                        source_id,
                        primary_audio_id,
                        item.started_at,
                        item.ended_at,
                        text
                    ],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let seg_id = if let Some((id, existing_label, confirmed)) = existing_row {
                if confirmed == 0 {
                    if let Some(new_label) = item.speaker_label.as_deref() {
                        if existing_label.as_deref() != Some(new_label) {
                            tx.execute(
                                "UPDATE segments SET speaker_label = ?1 WHERE id = ?2 AND speaker_confirmed = 0",
                                params![new_label, id],
                            )?;
                        }
                    }
                }
                id
            } else {
                // On retry where text/timing changed for an unprotected clip, replace ONLY old
                // unprotected segments whose time range overlaps this new utterance. Earlier
                // non-overlapping committed segments (e.g. before a held tail carry-over) stay intact.
                if retry_audio_ids.contains(&primary_audio_id) {
                    let old_ids: Vec<i64> = {
                        let mut s = tx.prepare(
                            "SELECT id FROM segments
                             WHERE audio_id = ?1 AND source_id = ?2
                               AND started_at < ?3 AND ended_at > ?4",
                        )?;
                        let collected = s
                            .query_map(
                                params![primary_audio_id, source_id, item.ended_at, item.started_at],
                                |r| r.get(0),
                            )?
                            .collect::<rusqlite::Result<Vec<_>>>()?;
                        collected
                    };
                    for oid in old_ids {
                        if inserted_ids.contains(&oid) {
                            continue;
                        }
                        tx.execute("DELETE FROM segments WHERE id = ?1", params![oid])?;
                        if has_table_inner(&tx, "voice_evidence") {
                            tx.execute(
                                "DELETE FROM voice_evidence WHERE segment_id = ?1",
                                params![oid],
                            )?;
                        }
                        if has_table_inner(&tx, "segment_revisions") {
                            let gid: Option<String> = tx
                                .query_row(
                                    "SELECT group_id FROM segment_revisions WHERE segment_id = ?1",
                                    params![oid],
                                    |r| r.get(0),
                                )
                                .optional()?;
                            if let Some(g) = gid.filter(|g| !g.is_empty()) {
                                tx.execute(
                                    "DELETE FROM segment_revisions WHERE group_id = ?1",
                                    params![g],
                                )?;
                            } else {
                                tx.execute(
                                    "DELETE FROM segment_revisions WHERE segment_id = ?1",
                                    params![oid],
                                )?;
                            }
                        }
                        if has_table_inner(&tx, "segment_edits") {
                            tx.execute(
                                "DELETE FROM segment_edits WHERE segment_id = ?1",
                                params![oid],
                            )?;
                        }
                    }
                }
                tx.execute(
                    "INSERT INTO segments(source_id, audio_id, started_at, ended_at, language, text, speaker_label)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        source_id,
                        primary_audio_id,
                        item.started_at,
                        item.ended_at,
                        item.utterance.language.as_deref(),
                        text,
                        item.speaker_label.as_deref()
                    ],
                )?;
                let new_id = tx.last_insert_rowid();
                inserted_ids.insert(new_id);
                new_id
            };
            for span in &item.spans {
                tx.execute(
                    "INSERT OR REPLACE INTO segment_audio_spans(segment_id, audio_id, seq, offset_ms, duration_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![seg_id, span.audio_id, span.seq, span.offset_ms, span.duration_ms],
                )?;
            }
            ids.push(seg_id);
        }

        let now = to_iso(Utc::now());
        for &audio_id in completed_audio_ids {
            tx.execute(
                "DELETE FROM audio_transcription_queue WHERE audio_id = ?1 AND source_id = ?2",
                params![audio_id, source_id],
            )?;
            tx.execute(
                "DELETE FROM transcription_failures WHERE audio_id = ?1",
                params![audio_id],
            )?;
            if speaker_failed && !ids.is_empty() {
                tx.execute(
                    "INSERT INTO transcription_failures(audio_id, failed_at, stage) VALUES (?1, ?2, 'speaker')",
                    params![audio_id, now],
                )?;
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Return ordered `segment_audio_spans` rows for a segment.
    pub fn segment_audio_spans(
        &self,
        segment_id: i64,
    ) -> Result<Vec<crate::audio_stitch::AudioSpan>, StoreError> {
        let conn = self.conn.lock().unwrap();
        if !has_table_inner(&conn, "segment_audio_spans") {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT audio_id, seq, offset_ms, duration_ms
             FROM segment_audio_spans
             WHERE segment_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([segment_id], |r| {
            Ok(crate::audio_stitch::AudioSpan {
                audio_id: r.get(0)?,
                seq: r.get(1)?,
                offset_ms: r.get(2)?,
                duration_ms: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Batch-fetch non-empty Stage A polish `group_id` values for the given segment IDs.
    pub fn segment_revision_group_ids(
        &self,
        segment_ids: &[i64],
    ) -> Result<std::collections::HashMap<i64, String>, StoreError> {
        let mut out = std::collections::HashMap::new();
        if segment_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.conn.lock().unwrap();
        if !has_table_inner(&conn, "segment_revisions") {
            return Ok(out);
        }
        let placeholders = vec!["?"; segment_ids.len()].join(", ");
        let sql = format!(
            "SELECT segment_id, group_id FROM segment_revisions
             WHERE segment_id IN ({placeholders}) AND group_id <> ''"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params_from_iter(segment_ids.iter().copied().map(SqlValue::from)),
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )?;
        for row in rows {
            let (seg_id, gid) = row?;
            out.insert(seg_id, gid);
        }
        Ok(out)
    }

    /// Batch-fetch ordered `audio_id` lists for segments that span more than one clip.
    pub fn spanned_audio_ids_for_segments(
        &self,
        segment_ids: &[i64],
    ) -> Result<BTreeMap<i64, Vec<i64>>, StoreError> {
        let mut out: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        if segment_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.conn.lock().unwrap();
        if !has_table_inner(&conn, "segment_audio_spans") {
            return Ok(out);
        }
        let placeholders = vec!["?"; segment_ids.len()].join(", ");
        let sql = format!(
            "SELECT segment_id, audio_id
             FROM segment_audio_spans
             WHERE segment_id IN ({placeholders})
             ORDER BY segment_id ASC, seq ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params_from_iter(segment_ids.iter().copied().map(SqlValue::from)),
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        for row in rows {
            let (seg_id, audio_id) = row?;
            out.entry(seg_id).or_default().push(audio_id);
        }
        out.retain(|_, ids| ids.len() > 1);
        Ok(out)
    }

    /// Read a segment's contiguous 16kHz PCM16 mono audio buffer across all spanned clips.
    /// Reads `segment_audio_spans` ordered by `seq`; falls back to `segments.audio_id` and
    /// `[started_at, ended_at]` timestamp slicing when no span rows exist.
    pub fn read_segment_audio_pcm(&self, segment_id: i64) -> Result<Option<Vec<u8>>, StoreError> {
        let (spans, fallback) = {
            let conn = self.conn.lock().unwrap();
            let spans: Vec<(String, i64, i64)> = if has_table_inner(&conn, "segment_audio_spans") {
                let mut stmt = conn.prepare(
                    "SELECT a.path, sas.offset_ms, sas.duration_ms
                     FROM segment_audio_spans sas
                     JOIN audio a ON a.id = sas.audio_id
                     WHERE sas.segment_id = ?1
                     ORDER BY sas.seq ASC",
                )?;
                let collected = stmt
                    .query_map([segment_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                collected
            } else {
                Vec::new()
            };
            let fallback: Option<(String, String, String, String)> = if spans.is_empty() {
                conn.query_row(
                    "SELECT a.path, a.started_at, s.started_at, s.ended_at
                     FROM segments s
                     JOIN audio a ON a.id = s.audio_id
                     WHERE s.id = ?1",
                    [segment_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
            } else {
                None
            };
            (spans, fallback)
        };

        if !spans.is_empty() {
            const MAX_SEGMENT_PCM_BYTES: usize = 64 * 1024 * 1024;
            let mut out = Vec::new();
            for (path, offset_ms, duration_ms) in spans {
                if offset_ms < 0 || duration_ms <= 0 {
                    return Ok(None);
                }
                let expected = (duration_ms as usize).saturating_mul(crate::audio_stitch::BYTES_PER_MS);
                if out.len().saturating_add(expected) > MAX_SEGMENT_PCM_BYTES {
                    return Err(StoreError::Io("segment audio exceeds 64 MiB limit".into()));
                }
                let Some(safe_path) = resolve_safe_audio_path(&self.audio_dir, &path)
                    .ok()
                    .flatten()
                else {
                    return Ok(None);
                };
                let Ok(wav) = std::fs::read(safe_path) else {
                    return Ok(None);
                };
                let Ok(pcm) = crate::audio::decode_wav_pcm16_mono_16k(&wav) else {
                    return Ok(None);
                };
                let start = (offset_ms as usize)
                    .saturating_mul(crate::audio_stitch::BYTES_PER_MS);
                let len = expected;
                if start >= pcm.len() {
                    return Ok(None);
                }
                let end = start.saturating_add(len).min(pcm.len()) & !1;
                let aligned_start = start & !1;
                if end <= aligned_start {
                    continue;
                }
                if out.len().saturating_add(end - aligned_start) > MAX_SEGMENT_PCM_BYTES {
                    return Err(StoreError::Io("segment audio exceeds 64 MiB limit".into()));
                }
                out.extend_from_slice(&pcm[aligned_start..end]);
            }
            return Ok((!out.is_empty()).then_some(out));
        }

        let Some((path, origin_iso, start_iso, end_iso)) = fallback else {
            return Ok(None);
        };
        let Some(origin_ms) = crate::audio_stitch::parse_rfc3339_ms(&origin_iso) else {
            return Ok(None);
        };
        let Some(start_ms) = crate::audio_stitch::parse_rfc3339_ms(&start_iso) else {
            return Ok(None);
        };
        let Some(end_ms) = crate::audio_stitch::parse_rfc3339_ms(&end_iso) else {
            return Ok(None);
        };
        let Some(safe_path) = resolve_safe_audio_path(&self.audio_dir, &path)
            .ok()
            .flatten()
        else {
            return Ok(None);
        };
        let Ok(wav) = std::fs::read(safe_path) else {
            return Ok(None);
        };
        let Ok(pcm) = crate::audio::decode_wav_pcm16_mono_16k(&wav) else {
            return Ok(None);
        };
        let rel_start = start_ms.saturating_sub(origin_ms).max(0) as usize;
        let rel_end = end_ms.saturating_sub(origin_ms).max(0) as usize;
        let start_byte = (rel_start.saturating_mul(crate::audio_stitch::BYTES_PER_MS)) & !1;
        let end_byte = (rel_end.saturating_mul(crate::audio_stitch::BYTES_PER_MS)).min(pcm.len()) & !1;
        if start_byte >= pcm.len() || end_byte <= start_byte {
            return Ok(None);
        }
        Ok(Some(pcm[start_byte..end_byte].to_vec()))
    }

    /// Atomically insert transcribed utterances into `segments` (triggering `segments_fts`),
    /// delete the completed `audio_transcription_queue` row, and clear any prior failure row.
    pub fn complete_transcription(
        &self,
        audio_id: i64,
        source_id: i64,
        started_at: &str,
        ended_at: &str,
        utterances: &[crate::asr::AsrUtterance],
    ) -> Result<Vec<i64>, StoreError> {
        self.commit_recognition(
            audio_id,
            source_id,
            started_at,
            ended_at,
            utterances,
            &[],
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn commit_recognition(
        &self,
        audio_id: i64,
        source_id: i64,
        started_at: &str,
        ended_at: &str,
        utterances: &[crate::asr::AsrUtterance],
        labels: &[Option<String>],
        speaker_failed: bool,
        queued: bool,
    ) -> Result<Vec<i64>, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let base_start = DateTime::parse_from_rfc3339(started_at)
            .ok()
            .map(|dt| dt.with_timezone(&Utc));
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // A late worker must not undo an explicit re-transcription or an edit.
        if queued && !tx.query_row("SELECT EXISTS(SELECT 1 FROM audio_transcription_queue WHERE audio_id=?1 AND source_id=?2)",
            params![audio_id,source_id], |r| r.get::<_,bool>(0))? {
            return Ok(Vec::new());
        }
        // SQLite can reuse the last deleted audio row ID. A stale result
        // must not consume a newer job, even when both came from one device.
        let normalized_start = base_start.map(to_iso);
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM audio WHERE id=?1 AND source_id=?2
             AND (started_at=?3 OR julianday(started_at)=julianday(?4)))",
            params![audio_id, source_id, started_at, normalized_start],
            |r| r.get::<_, bool>(0),
        )? {
            if queued {
                return Ok(Vec::new());
            }
            return Err(StoreError::Sqlite("conflict: 录音已删除或来源已变化".into()));
        }
        let existing: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM segments WHERE audio_id=?1)",
            [audio_id],
            |r| r.get(0),
        )?;
        if existing {
            if Self::protected_segments(&tx, audio_id)?
                || utterances.iter().all(|u| u.text.trim().is_empty())
            {
                return Err(StoreError::Sqlite(
                    "conflict: 已有人工修订、待确认标记或新转写为空，保留原有内容".into(),
                ));
            }
        }
        let mut incoming = Vec::with_capacity(utterances.len());
        for (index, utt) in utterances.iter().enumerate() {
            if existing && queued && speaker_failed {
                break; // Another failed retry leaves usable text and segment IDs intact.
            }
            let label = labels.get(index).and_then(Option::as_deref);
            let text = utt.text.trim();
            if text.is_empty() {
                continue;
            }
            let (seg_start, seg_end) = if let Some(b) = base_start {
                let s = b + chrono::Duration::milliseconds(utt.start_ms as i64);
                let e = b + chrono::Duration::milliseconds(utt.end_ms.max(utt.start_ms) as i64);
                (to_iso(s), to_iso(e))
            } else {
                (started_at.to_string(), ended_at.to_string())
            };
            incoming.push((seg_start, seg_end, utt.language.as_deref(), text, label));
        }
        // Explicit retries bypass the queue guard. Preserve evidence IDs and
        // the review version when recognition produced exactly the same turns.
        let mut ids = Vec::with_capacity(incoming.len());
        if existing && !incoming.is_empty() {
            let mut stmt = tx.prepare(
                "SELECT id,started_at,ended_at,language,text,speaker_label
                 FROM segments WHERE audio_id=? AND source_id=? ORDER BY id",
            )?;
            let mut prior = stmt.query(params![audio_id, source_id])?;
            for (start, end, language, text, label) in &incoming {
                let Some(row) = prior.next()? else { break };
                if row.get::<_, String>(1)? != *start || row.get::<_, String>(2)? != *end
                    || row.get::<_, Option<String>>(3)?.as_deref() != *language
                    || row.get::<_, String>(4)? != *text
                    || row.get::<_, Option<String>>(5)?.as_deref() != *label
                {
                    break;
                }
                ids.push(row.get::<_, i64>(0)?);
            }
            if ids.len() != incoming.len() || prior.next()?.is_some() {
                ids.clear();
            }
        }
        let replay = !ids.is_empty();
        if replay {
            incoming.clear();
        }
        for (seg_start, seg_end, language, text, label) in incoming {
            tx.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, language, text, speaker_label)
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![source_id, audio_id, seg_start, seg_end, language, text, label],
            )?;
            ids.push(tx.last_insert_rowid());
        }
        if existing && !replay && !ids.is_empty() {
            voice_scenes::replace_evidence(&tx, audio_id, source_id, ids[0])?;
            Self::clear_segments(&tx, audio_id, ids[0])?;
        }
        tx.execute(
            "DELETE FROM audio_transcription_queue WHERE audio_id = ?",
            params![audio_id],
        )?;
        tx.execute(
            "DELETE FROM transcription_failures WHERE audio_id = ?",
            params![audio_id],
        )?;
        if speaker_failed && (existing || !ids.is_empty()) {
            tx.execute("INSERT INTO transcription_failures(audio_id,failed_at,stage) VALUES (?1,?2,'speaker')",
                params![audio_id, to_iso(Utc::now())])?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Record a transcription failure without deleting raw audio or the queued row.
    pub fn mark_transcription_failure(&self, audio_id: i64, stage: &str) -> Result<(), StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let now = to_iso(Utc::now());
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO transcription_failures(audio_id, failed_at, stage)
             SELECT id, ?, ? FROM audio WHERE id = ?
             AND EXISTS (SELECT 1 FROM audio_transcription_queue WHERE audio_id = audio.id)
             ON CONFLICT(audio_id) DO UPDATE SET failed_at = excluded.failed_at, stage = excluded.stage",
            params![now, stage, audio_id],
        )?;
        Ok(())
    }

    pub fn transcription_failure_count(&self) -> Result<i64, StoreError> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT COUNT(*) FROM transcription_failures", [], |r| r.get(0))?)
    }

    pub fn failed_transcriptions(&self) -> Result<Vec<serde_json::Value>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT f.audio_id, f.failed_at, f.stage FROM transcription_failures f
             JOIN audio a ON a.id=f.audio_id ORDER BY f.failed_at, f.audio_id"
        )?;
        let rows = stmt.query_map([], |r| Ok(serde_json::json!({
            "audio_id": r.get::<_, i64>(0)?, "failed_at": r.get::<_, String>(1)?,
            "stage": r.get::<_, String>(2)?
        })))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn retry_transcription(&self, id: i64) -> Result<bool, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if Self::protected_segments(&tx, id)? {
            return Err(StoreError::Sqlite(
                "conflict: 已有人工修订或待确认标记".into(),
            ));
        }
        if tx.execute("DELETE FROM transcription_failures WHERE audio_id=?1", [id])? == 0 {
            return Ok(false);
        }
        tx.execute("INSERT OR IGNORE INTO audio_transcription_queue(audio_id,source_id,started_at,ended_at,queued_at)
            SELECT id,source_id,started_at,strftime('%Y-%m-%dT%H:%M:%fZ',julianday(started_at)+duration_s/86400.0),?2
            FROM audio WHERE id=?1", params![id, to_iso(Utc::now())])?;
        tx.commit()?;
        Ok(true)
    }

    pub fn list_segments(
        &self,
        limit: usize,
        offset: usize,
        source: Option<&str>,
    ) -> Result<(Vec<SegmentItem>, bool), StoreError> {
        let conn = self.conn.lock().unwrap();
        let clamped_limit = limit.clamp(1, 100);
        let mut clauses: Vec<String> = Vec::new();
        let mut bind: Vec<SqlValue> = Vec::new();
        if let Some(src) = source.filter(|s| !s.is_empty()) {
            clauses.push("(s.name = ? OR s.kind = ?)".to_string());
            bind.push(SqlValue::from(src.to_string()));
            bind.push(SqlValue::from(src.to_string()));
        }
        let where_sql = if clauses.is_empty() {
            "1=1".to_string()
        } else {
            clauses.join(" AND ")
        };
        bind.push(SqlValue::from((clamped_limit + 1) as i64));
        bind.push(SqlValue::from(offset as i64));
        let sql = format!(
            "SELECT seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                    seg.language, seg.text, seg.speaker, seg.speaker_label, a.path, seg.speaker_confirmed,
                    EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
             FROM segments seg
             JOIN sources s ON s.id = seg.source_id
             LEFT JOIN audio a ON a.id = seg.audio_id
             LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
             WHERE {where_sql}
             ORDER BY seg.started_at DESC, seg.id DESC
             LIMIT ? OFFSET ?"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows: Vec<SegmentItem> = stmt
            .query_map(params_from_iter(bind), |r| map_segment_row(r, &self.audio_dir))?
            .collect::<Result<Vec<_>, _>>()?;
        for seg in &mut rows {
            if !seg.has_audio && Self::has_remote_media_ref(&conn, seg.id) {
                seg.has_audio = true;
            }
        }
        let has_more = rows.len() > clamped_limit;
        if has_more {
            rows.truncate(clamped_limit);
        }
        Ok((rows, has_more))
    }

    /// Load memories by numeric ID while strictly enforcing read policy and soft-delete exclusion.
    pub fn get_memories_by_ids(
        &self,
        policy: &ReadPolicy,
        ids: &[i64],
        kind: Option<&str>,
    ) -> Result<Vec<MemoryItem>, StoreError> {
        if ids.is_empty() || !policy.can_read_memories {
            return Ok(Vec::new());
        }
        let src_filter = policy.resolve_source_filter(None);
        if src_filter == SourceFilter::DeniedEmpty {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();
        let placeholders = vec!["?"; ids.len()].join(", ");
        let mut clauses = vec![format!("m.id IN ({placeholders})")];
        let mut bind: Vec<SqlValue> = ids.iter().map(|id| SqlValue::from(*id)).collect();
        if has_table_inner(&conn, "memory_deletions") {
            clauses.push(
                "NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
                    .to_string(),
            );
        }
        append_source_filter(&src_filter, "s.name", &mut clauses, &mut bind);
        if let Some(k) = kind.filter(|s| !s.is_empty() && *s != "segment") {
            if !policy.allows_kind(k) {
                return Ok(Vec::new());
            }
            clauses.push("m.kind = ?".to_string());
            bind.push(SqlValue::from(k.to_string()));
        } else {
            if !policy.can_read_profile {
                clauses.push("m.kind != 'profile'".to_string());
            }
            if !policy.can_read_activity {
                clauses.push("m.kind = 'profile'".to_string());
            }
        }
        let sql = format!(
            "SELECT m.id, s.name, s.kind, m.created_at, m.kind, m.text,
                    m.covers_from, m.covers_to, m.confidence, m.title, m.details,
                    m.edited_at, m.edited_by
             FROM memories m
             JOIN sources s ON s.id = m.source_id
             WHERE {}",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt
            .query_map(params_from_iter(bind), map_memory_row)?
            .collect::<Result<Vec<_>, _>>()?;
        for row in &mut rows {
            row.apply_transcript_policy(policy);
        }
        Ok(rows)
    }

    /// Search segments using trigram FTS5 (`>= 3` chars) with LIKE fallback.
    pub fn search_segments(
        &self,
        query: &str,
        limit: usize,
        source: Option<&str>,
    ) -> Result<(Vec<SegmentItem>, &'static str), StoreError> {
        let trimmed = query.trim();
        let conn = self.conn.lock().unwrap();
        let clamped_limit = limit.clamp(1, 100) as i64;
        if trimmed.chars().count() >= 3 {
            let match_expr = format!("\"{}\"", trimmed.replace('"', "\"\""));
            let mut clauses = vec!["segments_fts MATCH ?".to_string()];
            let mut bind: Vec<SqlValue> = vec![SqlValue::from(match_expr)];
            if let Some(src) = source.filter(|s| !s.is_empty()) {
                clauses.push("(s.name = ? OR s.kind = ?)".to_string());
                bind.push(SqlValue::from(src.to_string()));
                bind.push(SqlValue::from(src.to_string()));
            }
            bind.push(SqlValue::from(clamped_limit));
            let sql = format!(
                "SELECT seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                        seg.language, seg.text, seg.speaker, seg.speaker_label, a.path, seg.speaker_confirmed,
                        EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                        CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                        CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
                 FROM segments_fts
                 JOIN segments seg ON seg.id = segments_fts.rowid
                 JOIN sources s ON s.id = seg.source_id
                 LEFT JOIN audio a ON a.id = seg.audio_id
                 LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
                 WHERE {}
                 ORDER BY seg.started_at DESC, seg.id DESC
                 LIMIT ?",
                clauses.join(" AND ")
            );
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(iter) = stmt.query_map(params_from_iter(bind), |r| map_segment_row(r, &self.audio_dir)) {
                    if let Ok(rows) = iter.collect::<Result<Vec<_>, _>>() {
                        return Ok((rows, "fts5_trigram"));
                    }
                }
            }
        }
        let like_pattern = format!("%{}%", escape_like(trimmed));
        let mut clauses = vec!["seg.text LIKE ? ESCAPE '\\'".to_string()];
        let mut bind: Vec<SqlValue> = vec![SqlValue::from(like_pattern)];
        if let Some(src) = source.filter(|s| !s.is_empty()) {
            clauses.push("(s.name = ? OR s.kind = ?)".to_string());
            bind.push(SqlValue::from(src.to_string()));
            bind.push(SqlValue::from(src.to_string()));
        }
        bind.push(SqlValue::from(clamped_limit));
        let sql = format!(
            "SELECT seg.id, s.name, s.kind, seg.audio_id, seg.started_at, seg.ended_at,
                    seg.language, seg.text, seg.speaker, seg.speaker_label, a.path, seg.speaker_confirmed,
                    EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text),
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN NULL ELSE sr.revised_text END,
                    CASE WHEN EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=seg.id AND e.previous_text<>e.new_text) THEN 0 ELSE COALESCE(sr.skipped, 0) END
             FROM segments seg
             JOIN sources s ON s.id = seg.source_id
             LEFT JOIN audio a ON a.id = seg.audio_id
             LEFT JOIN segment_revisions sr ON sr.segment_id = seg.id
             WHERE {}
             ORDER BY seg.started_at DESC, seg.id DESC
             LIMIT ?",
            clauses.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows: Vec<SegmentItem> = stmt
            .query_map(params_from_iter(bind), |r| map_segment_row(r, &self.audio_dir))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((rows, "like"))
    }
}

fn has_table_inner(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?",
        params![name],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn load_token_record_inner(conn: &Connection, id: i64) -> Result<Option<TokenRecord>, StoreError> {
    let row = conn
        .query_row(
            "SELECT id, name, scopes, client, via, created_at, revoked_at, display_name
             FROM tokens WHERE id = ?",
            params![id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?.filter(|s| !s.is_empty()),
                    r.get::<_, Option<String>>(7)?.unwrap_or_default(),
                ))
            },
        )
        .optional()?;
    let Some((id, name, scopes_raw, client, via, created_at, revoked_at, display_name)) = row
    else {
        return Ok(None);
    };
    let allowed_sources = load_token_sources_inner(conn, &name)?;
    Ok(Some(TokenRecord {
        id,
        name,
        scopes: parse_scopes(&scopes_raw),
        client,
        via,
        created_at,
        revoked_at,
        display_name,
        allowed_sources,
    }))
}

pub(crate) fn valid_grant<'a>(scopes: impl Iterator<Item = &'a str>, has_sources: bool) -> bool {
    let mut administrative = false;
    let mut bounded = has_sources;
    let mut center_only = false;
    for scope in scopes {
        // This marker is derived from a redeemed management link, never a grant.
        if scope == "device:management" { return false; }
        if scope == crate::centers::CENTER_EXCHANGE_SCOPE {
            center_only = true;
            bounded = true;
        }
        if let Some(project) = scope.strip_prefix("project:") {
            if project.is_empty() || project.trim() != project || project.len() > 256
                || project.chars().any(char::is_control)
            {
                return false;
            }
            bounded = true;
        }
        administrative |= matches!(scope, "admin" | "owner");
    }
    let _ = center_only;
    !(administrative && bounded)
}

pub(crate) fn set_token_paused_tx(
    tx: &Connection,
    id: i64,
    paused: bool,
) -> rusqlite::Result<()> {
    let key = format!("{KV_TOKEN_PAUSED_PREFIX}{id}");
    if paused {
        tx.execute(
            "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, 'true', ?2)
             ON CONFLICT(key) DO UPDATE SET value = 'true', updated_at = excluded.updated_at",
            params![key, to_iso(Utc::now())],
        )?;
    } else {
        tx.execute("DELETE FROM app_kv WHERE key = ?1", [key])?;
    }
    Ok(())
}

pub(crate) fn revoke_token_by_id_tx(tx: &Connection, id: i64) -> rusqlite::Result<usize> {
    let changed = tx.execute(
        "UPDATE tokens SET revoked_at=? WHERE id=? AND COALESCE(revoked_at,'')=''",
        params![to_iso(Utc::now()), id],
    )?;
    tx.execute(
        "DELETE FROM app_kv WHERE key GLOB 'oauth.registration.v1.*'
         AND json_valid(value) AND json_extract(value,'$.token_id')=?",
        [id],
    )?;
    tx.execute(
        "DELETE FROM app_kv WHERE key = ?1",
        [format!("{KV_TOKEN_PAUSED_PREFIX}{id}")],
    )?;
    Ok(changed)
}

pub(crate) fn revoke_identity(tx: &rusqlite::Transaction<'_>, id: i64) -> rusqlite::Result<usize> {
    revoke_token_by_id_tx(tx, id)
}

// Read the grant and its source restrictions in a single snapshot, including
// when another process is changing or revoking the underlying token.
/// Read a live identity inside the caller's transaction, including source restrictions.
pub fn principal_snapshot(conn: &Connection, id: i64) -> Result<Option<Principal>, StoreError> {
    let paused: Option<String> = conn
        .query_row(
            "SELECT value FROM app_kv WHERE key = ?1",
            [format!("{KV_TOKEN_PAUSED_PREFIX}{id}")],
            |r| r.get(0),
        )
        .optional()?;
    if paused.as_deref() == Some("true") {
        return Ok(None);
    }
    let row = conn.query_row(
        "SELECT t.name, t.scopes, t.client, kv.value, t.via FROM tokens t
         LEFT JOIN app_kv kv ON kv.key = ? || t.name
         WHERE t.id = ? AND COALESCE(t.revoked_at, '') = ''",
        params![KV_TOKEN_SOURCES_PREFIX, id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?)),
    ).optional()?;
    let Some((name, raw, client, sources, via)) = row else { return Ok(None) };
    let Ok(mut scopes) = serde_json::from_str::<Vec<String>>(&raw) else { return Ok(None) };
    if !valid_grant(scopes.iter().map(String::as_str), sources.is_some()) {
        return Ok(None);
    }
    let allowed_sources = normalize_allowed_sources(
        sources.map(|s| serde_json::from_str(&s).unwrap_or_default()),
    );
    // Legacy tokens issued before owner/admin unification stored MOBILE_MANAGEMENT
    // scopes; because `admin` now maps directly to owner via `is_owner()`, only
    // keep the `device:management` marker clean and let `owner` grant full access.
    if via.as_deref() == Some("pair-link:mobile_client")
        && client == "mobile"
        && (scopes == crate::pairing::MOBILE_MANAGEMENT || scopes.iter().any(|s| s == "owner"))
        && allowed_sources.is_none()
    {
        if !scopes.iter().any(|s| s == "owner") {
            scopes.push("owner".into());
        }
    }
    // Raw scope lists (including legacy tokens and pairing links) cannot opt in.
    if via.as_deref() != Some("agent-preset-v1") {
        scopes.retain(|s| s != "agent:shared");
    }
    Ok(Some(Principal { id, name, scopes, client, allowed_sources }))
}

// Only server issuance distinguishes paired phones from admin Agents.
// Client labels are caller-selected. Legacy CLI recorders have one scope.
fn device_grant(p: &Principal, via: Option<&str>) -> bool {
    match via {
        Some("pair-api" | "pair-local" | "pair-link:mobile_client" | "pair-link:desktop_recorder"
            | "pair-link:device_record" | "pair-link:remote_sync") => true,
        Some("cli" | "") | None => p.scopes.as_slice() == ["transcript:write"],
        _ => false,
    }
}

pub const KV_TODO_AGENT: &str = "todos.source.agent";
pub const KV_TODO_VOICE: &str = "todos.source.voice";

fn todo_source_enabled(db: &Connection, key: &str) -> rusqlite::Result<bool> {
    let value: Option<String> = db.query_row(
        "SELECT value FROM app_kv WHERE key=?", [key], |row| row.get(0),
    ).optional()?;
    Ok(matches!(value.as_deref(), None | Some("true")))
}

fn agent_access_enabled(conn: &Connection) -> Result<bool, StoreError> {
    let value: Option<String> = conn.query_row(
        "SELECT value FROM app_kv WHERE key=?", [KV_AGENT_ACCESS], |row| row.get(0),
    ).optional()?;
    Ok(matches!(value.as_deref(), None | Some("true")))
}

fn token_sources_key(name: &str) -> String {
    format!("{KV_TOKEN_SOURCES_PREFIX}{name}")
}

fn load_token_sources_inner(
    conn: &Connection,
    name: &str,
) -> Result<Option<Vec<String>>, StoreError> {
    let key = token_sources_key(name);
    let raw: Option<String> = conn
        .query_row("SELECT value FROM app_kv WHERE key = ?", params![key], |r| {
            r.get(0)
        })
        .optional()?;
    match raw {
        None => Ok(None),
        Some(s) => {
            let parsed = serde_json::from_str::<Vec<String>>(&s).unwrap_or_default();
            Ok(normalize_allowed_sources(Some(parsed)))
        }
    }
}

fn append_source_filter(
    filter: &SourceFilter,
    col: &str,
    clauses: &mut Vec<String>,
    bind: &mut Vec<SqlValue>,
) {
    match filter {
        SourceFilter::All => {}
        SourceFilter::Exact(name) => {
            clauses.push(format!("{col} = ?"));
            bind.push(SqlValue::from(name.clone()));
        }
        SourceFilter::InList(list) => {
            if list.is_empty() {
                clauses.push("1=0".to_string());
            } else {
                let placeholders = vec!["?"; list.len()].join(", ");
                clauses.push(format!("{col} IN ({placeholders})"));
                for name in list {
                    bind.push(SqlValue::from(name.clone()));
                }
            }
        }
        SourceFilter::DeniedEmpty => {
            clauses.push("1=0".to_string());
        }
    }
}

fn map_memory_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryItem> {
    Ok(MemoryItem {
        id: r.get(0)?,
        source: r.get(1)?,
        source_kind: r.get(2)?,
        created_at: r.get(3)?,
        kind: r.get(4)?,
        text: r.get(5)?,
        covers_from: r.get(6)?,
        covers_to: r.get(7)?,
        confidence: r.get(8)?,
        title: r.get(9)?,
        details: r.get(10)?,
        edited_at: r.get(11)?,
        edited_by: r.get(12)?,
    })
}

fn map_segment_row(r: &rusqlite::Row<'_>, audio_dir: &Path) -> rusqlite::Result<SegmentItem> {
    let audio_path: Option<String> = r.get(10)?;
    let has_audio = audio_path
        .as_deref()
        .is_some_and(|p| !p.is_empty() && audio_dir.join(p).is_file());
    Ok(SegmentItem {
        id: r.get(0)?,
        source: r.get(1)?,
        source_kind: r.get(2)?,
        audio_id: r.get(3)?,
        started_at: r.get(4)?,
        ended_at: r.get(5)?,
        language: r.get(6)?,
        text: r.get(7)?,
        speaker: r.get(8)?,
        speaker_label: r.get(9)?,
        speaker_confirmed: r.get(11)?,
        text_corrected: r.get(12)?,
        revised_text: r.get(13)?,
        skipped: r.get::<_, i64>(14)? != 0,
        has_audio,
    })
}

// New tokens always use a JSON array. Splitting malformed JSON on spaces
// could turn corrupt text into an owner or admin grant.
pub(crate) fn parse_scopes(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "memophin-core-store-test-{}-{}-{}",
            label,
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn bootstrap_v38_and_fts5_trigram_search() {
        let dir = temp_dir("fts");
        let store = Store::open(&dir, false).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.journal_mode().unwrap().to_lowercase(), "wal");

        let now = Utc::now();
        store
            .insert_memory("phone-a", "device", "summary", "今天讨论了 Rust 跨平台核心架构迁移计划", Some("架构讨论"), now)
            .unwrap();
        store
            .insert_memory("mic-b", "mic", "observation", "下午测试了本地语音识别延迟表现", None, now)
            .unwrap();

        let (hits, _, mode) = store.search_memories("跨平台核心", 10, 0, None, None).unwrap();
        assert_eq!(mode, "fts5_trigram");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "phone-a");

        // Short query falls back to LIKE
        let (hits2, _, mode2) = store.search_memories("延迟", 10, 0, None, None).unwrap();
        assert_eq!(mode2, "like");
        assert_eq!(hits2.len(), 1);
        assert_eq!(hits2[0].source, "mic-b");

        // Source filtering
        let (hits3, _, _) = store.search_memories("延迟", 10, 0, Some("phone-a"), None).unwrap();
        assert!(hits3.is_empty());

        let (segs, seg_mode) = {
            store
                .insert_segment("phone-a", "device", now, now, Some("zh"), "这是一段用于测试 trigram 索引的转写文本")
                .unwrap();
            store.search_segments("trigram", 10, Some("phone-a")).unwrap()
        };
        assert_eq!(seg_mode, "fts5_trigram");
        assert_eq!(segs.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn token_hash_lookup_and_iso_format() {
        let dir = temp_dir("tok");
        let store = Store::open(&dir, false).unwrap();
        let raw = "lkt_test_secret_token_123456";
        store
            .insert_token("phone-test", raw, &["transcript:write", "memory:read"], "android")
            .unwrap();
        let p = store.verify_token(raw).unwrap().expect("token should verify");
        assert_eq!(p.name, "phone-test");
        assert!(p.has_scope("transcript:write"));
        assert!(!p.is_owner());
        assert!(store.verify_token("wrong-token").unwrap().is_none());

        let iso = to_iso(Utc::now());
        assert!(iso.ends_with("+00:00"), "expected +00:00 suffix, got {iso}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_memory_permanently_removes_unshared_evidence_and_preserves_shared_audio() {
        let dir = temp_dir("purge");
        let store = Store::open(&dir, false).unwrap();
        let now = Utc::now();
        let pcm = vec![0u8; 3200];

        // Recording 1 (exclusive to memory 1)
        let wav1 = dir.join("audio/rec1.wav");
        crate::audio::write_wav_synced(&wav1, &pcm).unwrap();
        let SaveRecordingOutcome::Saved { audio_id: a1 } = store
            .commit_recording("phone", "rec-0001", "dig1", "rec1.wav", now, &pcm)
            .unwrap()
        else {
            panic!("expected saved rec1");
        };
        // Recording 2 (shared between memory 1's segment 2 and memory 2's segment 3)
        let wav2 = dir.join("audio/rec2.wav");
        crate::audio::write_wav_synced(&wav2, &pcm).unwrap();
        let SaveRecordingOutcome::Saved { audio_id: a2 } = store
            .commit_recording("phone", "rec-0002", "dig2", "rec2.wav", now, &pcm)
            .unwrap()
        else {
            panic!("expected saved rec2");
        };

        let s1 = store
            .complete_transcription(
                a1,
                store.with_conn(|c| c.query_row("SELECT source_id FROM audio WHERE id=?1", [a1], |r| r.get(0)).map_err(StoreError::from)).unwrap(),
                &to_iso(now),
                &to_iso(now),
                &[crate::asr::AsrUtterance { start_ms: 0, end_ms: 100, text: "独占片段彻底删除验证".into(), language: Some("zh".into()) }],
            )
            .unwrap()[0];
        let src_id: i64 = store.with_conn(|c| c.query_row("SELECT source_id FROM audio WHERE id=?1", [a2], |r| r.get(0)).map_err(StoreError::from)).unwrap();
        let s2 = store
            .complete_transcription(
                a2,
                src_id,
                &to_iso(now),
                &to_iso(now),
                &[crate::asr::AsrUtterance { start_ms: 0, end_ms: 100, text: "共享片段甲".into(), language: Some("zh".into()) }],
            )
            .unwrap()[0];
        let s3 = store
            .with_conn_mut(|c| {
                c.execute(
                    "INSERT INTO segments(source_id,audio_id,started_at,ended_at,text) VALUES(?1,?2,?3,?3,'共享片段乙')",
                    params![src_id, a2, to_iso(now)],
                )?;
                Ok(c.last_insert_rowid())
            })
            .unwrap();

        let m1 = store.insert_memory("phone", "device", "conversation", "记忆甲独占内容", Some("甲"), now).unwrap();
        let m2 = store.insert_memory("phone", "device", "conversation", "记忆乙保留内容", Some("乙"), now).unwrap();
        store.with_conn_mut(|c| {
            c.execute("INSERT INTO voice_evidence(memory_id,segment_id) VALUES(?1,?2),(?1,?3)", params![m1, s1, s2])?;
            c.execute("INSERT INTO voice_evidence(memory_id,segment_id) VALUES(?1,?2)", params![m2, s3])?;
            c.execute("INSERT INTO memory_sources(memory_id,source_id) VALUES(?1,?2),(?3,?2)", params![m1, src_id, m2])?;
            c.execute(
                "INSERT INTO segment_revisions(segment_id,revised_text,skipped,group_id,model,updated_at) VALUES(?1,'修订稿',0,'g1','m',?2)",
                params![s1, to_iso(now)],
            )?;
            Ok(())
        }).unwrap();

        let out = store.purge_memory_permanently(m1).unwrap().expect("purged");
        assert!(out.ok && out.deleted && out.permanent);
        assert_eq!(out.id, format!("m:{m1}"));
        assert_eq!(out.deleted_segments, 2); // s1 and s2 unshared
        assert_eq!(out.deleted_audio, 1); // only a1 unreferenced; a2 still referenced by s3
        assert_eq!(out.audio_files_deleted, 1);
        assert!(!wav1.exists());
        assert!(wav2.exists());
        assert!(store.get_recording(a1).unwrap().is_none());
        assert!(store.get_recording(a2).unwrap().is_some());
        assert!(store.search_memories("记忆甲独占内容", 10, 0, None, None).unwrap().0.is_empty());
        assert!(store.search_segments("独占片段", 10, None).unwrap().0.is_empty());
        assert_eq!(store.search_memories("记忆乙保留内容", 10, 0, None, None).unwrap().0.len(), 1);
        let tombstoned: bool = store.with_conn(|c| {
            c.query_row(
                "SELECT deleted_at IS NOT NULL AND audio_id IS NULL FROM recording_receipts WHERE recording_id='rec-0001'",
                [],
                |r| r.get(0),
            ).map_err(StoreError::from)
        }).unwrap();
        assert!(tombstoned);
        assert!(store.purge_memory_permanently(m1).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn purge_memory_permanently_cleans_only_unreferenced_unmodified_skipped_noise_in_range() {
        let dir = temp_dir("purge-skipped-noise");
        let store = Store::open(&dir, false).unwrap();
        let t0 = DateTime::parse_from_rfc3339("2026-12-31T04:30:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let t_in = t0 + chrono::Duration::seconds(30);
        let t_end = t0 + chrono::Duration::seconds(120);
        let t_out = t0 + chrono::Duration::seconds(300);
        let pcm = vec![0u8; 3200];

        let make_clip = |rid: &str, dig: &str, fname: &str, ts: DateTime<Utc>| {
            let wav = dir.join("audio").join(fname);
            crate::audio::write_wav_synced(&wav, &pcm).unwrap();
            let SaveRecordingOutcome::Saved { audio_id } = store
                .commit_recording("phone", rid, dig, fname, ts, &pcm)
                .unwrap()
            else {
                panic!("expected saved {rid}");
            };
            (audio_id, wav)
        };

        let (a_main, wav_main) = make_clip("main-1", "dm1", "main.wav", t0);
        let (a_noise_in, wav_noise_in) = make_clip("noise-in", "dni", "noise_in.wav", t_in);
        let (a_noise_edited, wav_noise_edited) =
            make_clip("noise-ed", "dne", "noise_edited.wav", t_in);
        let (a_noise_out, wav_noise_out) = make_clip("noise-out", "dno", "noise_out.wav", t_out);
        let wav_other = dir.join("audio/noise_other.wav");
        crate::audio::write_wav_synced(&wav_other, &pcm).unwrap();
        let SaveRecordingOutcome::Saved {
            audio_id: a_noise_other,
        } = store
            .commit_recording("other-device", "noise-oth", "dnoth", "noise_other.wav", t_in, &pcm)
            .unwrap()
        else {
            panic!("expected saved noise-oth");
        };
        let other_src_id: i64 = store
            .with_conn(|c| {
                c.query_row("SELECT source_id FROM audio WHERE id=?1", [a_noise_other], |r| r.get(0))
                    .map_err(StoreError::from)
            })
            .unwrap();

        let src_id: i64 = store
            .with_conn(|c| {
                c.query_row("SELECT source_id FROM audio WHERE id=?1", [a_main], |r| r.get(0))
                    .map_err(StoreError::from)
            })
            .unwrap();

        let insert_seg_for = |sid: i64, aid: i64, ts: DateTime<Utc>, text: &str| {
            store
                .complete_transcription(
                    aid,
                    sid,
                    &to_iso(ts),
                    &to_iso(ts),
                    &[crate::asr::AsrUtterance {
                        start_ms: 0,
                        end_ms: 100,
                        text: text.into(),
                        language: Some("zh".into()),
                    }],
                )
                .unwrap()[0]
        };

        let s_main = insert_seg_for(src_id, a_main, t0, "正常会议记录");
        let s_noise_in = insert_seg_for(src_id, a_noise_in, t_in, "The.");
        let s_noise_edited = insert_seg_for(src_id, a_noise_edited, t_in, "I.");
        let s_noise_out = insert_seg_for(src_id, a_noise_out, t_out, "Uh.");
        let s_noise_other = insert_seg_for(other_src_id, a_noise_other, t_in, "Oh.");

        let m1 = store
            .insert_memory("phone", "device", "conversation", "会议纪要", Some("会议"), t0)
            .unwrap();
        store
            .with_conn_mut(|c| {
                c.execute(
                    "UPDATE memories SET covers_from=?1, covers_to=?2 WHERE id=?3",
                    params![to_iso(t0), to_iso(t_end), m1],
                )?;
                c.execute(
                    "INSERT INTO voice_evidence(memory_id,segment_id) VALUES(?1,?2)",
                    params![m1, s_main],
                )?;
                c.execute(
                    "INSERT INTO segment_revisions(segment_id,revised_text,skipped,group_id,model,updated_at)
                     VALUES (?1,'',1,'','m',?5), (?2,'',1,'','m',?5), (?3,'',1,'','m',?5), (?4,'',1,'','m',?5)",
                    params![s_noise_in, s_noise_edited, s_noise_out, s_noise_other, to_iso(t_in)],
                )?;
                c.execute(
                    "INSERT INTO segment_edits(segment_id,previous_text,new_text,edited_by,edited_at)
                     VALUES (?1,'I.','人工修订内容','owner',?2)",
                    params![s_noise_edited, to_iso(t_in)],
                )?;
                Ok(())
            })
            .unwrap();

        let out = store.purge_memory_permanently(m1).unwrap().expect("purged");
        assert_eq!(out.deleted_segments, 2); // s_main + s_noise_in
        assert_eq!(out.deleted_audio, 2); // a_main + a_noise_in
        assert!(!wav_main.exists());
        assert!(!wav_noise_in.exists());
        assert!(wav_noise_edited.exists());
        assert!(wav_noise_out.exists());
        assert!(wav_other.exists());

        let remaining_segs: Vec<i64> = store
            .with_conn(|c| {
                let mut stmt = c.prepare("SELECT id FROM segments ORDER BY id")?;
                let rows = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .unwrap();
        assert_eq!(remaining_segs, vec![s_noise_edited, s_noise_out, s_noise_other]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_recording_soft_deletes_orphaned_memory_only() {
        let dir = temp_dir("delete-rec-orphan");
        let store = Store::open(&dir, false).unwrap();
        let now = Utc::now();
        let pcm = vec![0u8; 3200];

        let make_clip = |rid: &str, dig: &str, fname: &str| {
            let wav = dir.join("audio").join(fname);
            crate::audio::write_wav_synced(&wav, &pcm).unwrap();
            let SaveRecordingOutcome::Saved { audio_id } = store
                .commit_recording("phone", rid, dig, fname, now, &pcm)
                .unwrap()
            else {
                panic!("expected saved {rid}");
            };
            audio_id
        };
        let a1 = make_clip("rec-a1", "da1", "a1.wav");
        let a2 = make_clip("rec-a2", "da2", "a2.wav");
        let src_id: i64 = store
            .with_conn(|c| {
                c.query_row("SELECT source_id FROM audio WHERE id=?1", [a1], |r| r.get(0))
                    .map_err(StoreError::from)
            })
            .unwrap();
        let s1 = store
            .complete_transcription(
                a1,
                src_id,
                &to_iso(now),
                &to_iso(now),
                &[crate::asr::AsrUtterance {
                    start_ms: 0,
                    end_ms: 100,
                    text: "独有证据片段".into(),
                    language: Some("zh".into()),
                }],
            )
            .unwrap()[0];
        let s2 = store
            .complete_transcription(
                a2,
                src_id,
                &to_iso(now),
                &to_iso(now),
                &[crate::asr::AsrUtterance {
                    start_ms: 0,
                    end_ms: 100,
                    text: "保留证据片段".into(),
                    language: Some("zh".into()),
                }],
            )
            .unwrap()[0];

        let m_orphan = store
            .insert_memory("phone", "device", "conversation", "孤儿记忆内容", Some("孤儿"), now)
            .unwrap();
        let m_keep = store
            .insert_memory("phone", "device", "conversation", "保留记忆内容", Some("保留"), now)
            .unwrap();
        store
            .with_conn_mut(|c| {
                c.execute(
                    "INSERT INTO voice_evidence(memory_id, segment_id) VALUES (?1, ?2), (?3, ?2), (?3, ?4)",
                    params![m_orphan, s1, m_keep, s2],
                )?;
                Ok(())
            })
            .unwrap();

        assert!(!store.has_segment_corrections(a1).unwrap());
        store.delete_recording_with_segments(a1).unwrap().expect("deleted");
        assert!(store.search_memories("孤儿记忆内容", 10, 0, None, None).unwrap().0.is_empty());
        assert_eq!(store.search_memories("保留记忆内容", 10, 0, None, None).unwrap().0.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_stitched_recognition_preserves_prior_non_overlapping_segment_on_tail_carry() {
        let dir = std::env::temp_dir().join(format!("memobaton-tail-carry-{}", generate_uuid_v4()));
        let store = Store::open(&dir, false).unwrap();
        let src_id = store.ensure_source("mic-a", "device").unwrap();
        let t0 = DateTime::parse_from_rfc3339("2026-12-30T10:00:00Z").unwrap().with_timezone(&Utc);
        let t4 = t0 + chrono::Duration::seconds(4);
        let t6 = t0 + chrono::Duration::seconds(6);
        let t10 = t0 + chrono::Duration::seconds(10);
        let t13 = t0 + chrono::Duration::seconds(13);
        let t20 = t0 + chrono::Duration::seconds(20);

        let (a1, a2) = store
            .with_conn_mut(|c| {
                c.execute(
                    "INSERT INTO audio(source_id, path, started_at, duration_s) VALUES (?1, 'c1.wav', ?2, 10.0)",
                    params![src_id, to_iso(t0)],
                )?;
                let a1 = c.last_insert_rowid();
                c.execute(
                    "INSERT INTO audio(source_id, path, started_at, duration_s) VALUES (?1, 'c2.wav', ?2, 10.0)",
                    params![src_id, to_iso(t10)],
                )?;
                let a2 = c.last_insert_rowid();
                c.execute(
                    "INSERT INTO audio_transcription_queue(audio_id, source_id, started_at, ended_at, queued_at)
                     VALUES (?1, ?2, ?3, ?4, ?3), (?5, ?2, ?4, ?6, ?4)",
                    params![a1, src_id, to_iso(t0), to_iso(t10), a2, to_iso(t20)],
                )?;
                Ok((a1, a2))
            })
            .unwrap();

        // Batch 1 commits Segment A (0-4s) on clip 1, leaving 6-10s in TailCarry (clip 1 stays queued).
        let seg_a = crate::audio_stitch::StitchedUtterance {
            utterance: crate::asr::AsrUtterance {
                start_ms: 0,
                end_ms: 4000,
                text: "前面说完的一句话".into(),
                language: Some("zh".into()),
            },
            started_at: to_iso(t0),
            ended_at: to_iso(t4),
            primary_audio_id: a1,
            spans: vec![crate::audio_stitch::AudioSpan {
                audio_id: a1,
                seq: 0,
                offset_ms: 0,
                duration_ms: 4000,
            }],
            speaker_label: Some("我".into()),
        };
        let ids1 = store.commit_stitched_recognition(src_id, &[seg_a], &[], false).unwrap();
        assert_eq!(ids1.len(), 1);

        // Batch 2 flushes TailCarry (6-10s of clip 1) stitched with clip 2 (10-13s).
        let seg_b = crate::audio_stitch::StitchedUtterance {
            utterance: crate::asr::AsrUtterance {
                start_ms: 0,
                end_ms: 7000,
                text: "跨越切片边界的长句子".into(),
                language: Some("zh".into()),
            },
            started_at: to_iso(t6),
            ended_at: to_iso(t13),
            primary_audio_id: a1,
            spans: vec![
                crate::audio_stitch::AudioSpan {
                    audio_id: a1,
                    seq: 0,
                    offset_ms: 6000,
                    duration_ms: 4000,
                },
                crate::audio_stitch::AudioSpan {
                    audio_id: a2,
                    seq: 1,
                    offset_ms: 0,
                    duration_ms: 3000,
                },
            ],
            speaker_label: Some("我".into()),
        };
        let ids2 = store
            .commit_stitched_recognition(src_id, &[seg_b], &[a1, a2], false)
            .unwrap();
        assert_eq!(ids2.len(), 1);

        let (segs, _has_more) = store.list_segments(10, 0, None).unwrap();
        assert_eq!(segs.len(), 2, "Segment A must survive tail carry-over commit of Segment B");
        let texts: Vec<&str> = segs.iter().map(|s| s.text.as_str()).collect();
        assert!(texts.contains(&"前面说完的一句话"));
        assert!(texts.contains(&"跨越切片边界的长句子"));
        assert_eq!(store.segment_audio_spans(ids2[0]).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
