//! Cross-device one-time pairing links (`#pair=<secret>`).
//!
//! Ported from Locket's desktop/phone pairing lifecycle (`store.py`, `admin.py`,
//! `recording_api.py`, `test_admin_v11.py`), unified into a single audited table
//! and atomic `BEGIN IMMEDIATE` claim transaction:
//! - Only the SHA-256 hash of a 32-byte CSPRNG secret is stored in SQLite.
//! - Preview (`GET /api/pair/preview`) never consumes the link.
//! - Claim (`POST /api/pair/claim`) checks unclaimed/uncancelled/unexpired,
//!   instance ID, purpose, and scope policy, mints a fresh revocable token, and
//!   marks the link claimed in the SAME SQLite transaction (zero orphan tokens;
//!   concurrent claims strictly let exactly 1 succeed).
//! - Only an owner can issue the fixed management profile. Its independent
//!   token derives owner access from the live claim, never from raw scopes.

use crate::access::normalize_allowed_sources;
use crate::store::{
    generate_uuid_v4, hash_token, mint_token, to_iso, Store, StoreError, KV_TOKEN_SOURCES_PREFIX,
};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PAIRING_TTL_SECS: i64 = 600;
pub const MAX_PAIRING_TTL_SECS: i64 = 3600;

pub const PAIRING_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS pairing_links (
    id TEXT PRIMARY KEY,
    secret_hash TEXT NOT NULL UNIQUE,
    instance_id TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK (purpose IN ('device_record', 'mobile_client', 'desktop_recorder', 'remote_sync')),
    name TEXT NOT NULL DEFAULT '',
    display_name TEXT NOT NULL DEFAULT '',
    scopes_json TEXT NOT NULL,
    allowed_sources_json TEXT,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    claimed_at TEXT,
    cancelled_at TEXT,
    claimed_token_id INTEGER
);
CREATE INDEX IF NOT EXISTS idx_pairing_links_expires ON pairing_links(expires_at);
CREATE INDEX IF NOT EXISTS idx_pairing_links_created ON pairing_links(created_at);
"#;

pub fn ensure_pairing_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(PAIRING_SCHEMA_SQL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingPurpose {
    DeviceRecord,
    MobileClient,
    DesktopRecorder,
    RemoteSync,
}

impl PairingPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            PairingPurpose::DeviceRecord => "device_record",
            PairingPurpose::MobileClient => "mobile_client",
            PairingPurpose::DesktopRecorder => "desktop_recorder",
            PairingPurpose::RemoteSync => "remote_sync",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "device_record" => Some(PairingPurpose::DeviceRecord),
            "mobile_client" => Some(PairingPurpose::MobileClient),
            "desktop_recorder" => Some(PairingPurpose::DesktopRecorder),
            "remote_sync" => Some(PairingPurpose::RemoteSync),
            _ => None,
        }
    }

    pub fn default_scopes(self) -> Vec<String> {
        match self {
            PairingPurpose::DeviceRecord | PairingPurpose::DesktopRecorder => {
                vec!["transcript:write".to_string()]
            }
            PairingPurpose::MobileClient => vec!["owner".to_string()],
            PairingPurpose::RemoteSync => vec!["owner".to_string()],
        }
    }

    pub fn client_label(self) -> &'static str {
        match self {
            PairingPurpose::DeviceRecord => "recorder",
            PairingPurpose::DesktopRecorder => "desktop-recorder",
            PairingPurpose::MobileClient => "mobile",
            PairingPurpose::RemoteSync => "sync-peer",
        }
    }

    pub fn default_prefix(self) -> &'static str {
        match self {
            PairingPurpose::DeviceRecord => "recorder",
            PairingPurpose::DesktopRecorder => "desktop",
            PairingPurpose::MobileClient => "mobile",
            PairingPurpose::RemoteSync => "sync",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CreatePairingRequest {
    pub purpose: PairingPurpose,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub allowed_sources: Option<Vec<String>>,
    pub ttl_secs: Option<i64>,
    pub base_url: Option<String>,
}

/// Returned once on creation. `secret` and `url` are never persisted or re-listed.
#[derive(Debug, Clone, Serialize)]
pub struct CreatedPairingLink {
    pub id: String,
    pub url: String,
    pub secret: String,
    pub instance_id: String,
    pub purpose: PairingPurpose,
    pub name: String,
    pub display_name: String,
    pub scopes: Vec<String>,
    pub allowed_sources: Option<Vec<String>>,
    pub expires_at: String,
    pub created_at: String,
    pub ttl_secs: i64,
}

/// Metadata listing entry — never contains `secret` or `secret_hash`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingLinkRecord {
    pub id: String,
    pub instance_id: String,
    pub purpose: String,
    pub name: String,
    pub display_name: String,
    pub scopes: Vec<String>,
    pub allowed_sources: Option<Vec<String>>,
    pub expires_at: String,
    pub created_at: String,
    pub claimed_at: Option<String>,
    pub cancelled_at: Option<String>,
    pub claimed_token_id: Option<i64>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairingPreview {
    pub valid: bool,
    #[serde(default)]
    pub grants_owner: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_sources: Option<Option<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl PairingPreview {
    fn invalid(reason: &str) -> Self {
        Self {
            valid: false,
            grants_owner: false,
            id: None,
            instance_id: None,
            purpose: None,
            display_name: None,
            scopes: None,
            allowed_sources: None,
            expires_at: None,
            reason: Some(reason.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClaimPairingRequest {
    pub secret: String,
    pub expected_purpose: Option<PairingPurpose>,
    pub expected_instance_id: Option<String>,
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClaimPairingResult {
    pub ok: bool,
    pub link_id: String,
    pub instance_id: String,
    pub purpose: String,
    pub token_id: i64,
    pub token_name: String,
    pub display_name: String,
    pub token: String,
    pub scopes: Vec<String>,
    pub allowed_sources: Option<Vec<String>>,
    pub claimed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    InvalidInput(String),
    ForbiddenScope(String),
    NotFound,
    AlreadyClaimed,
    Expired,
    Cancelled,
    PurposeMismatch { expected: String, actual: String },
    InstanceMismatch,
    ReadOnly,
    Store(String),
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PairingError::InvalidInput(m) => write!(f, "{m}"),
            PairingError::ForbiddenScope(m) => write!(f, "{m}"),
            PairingError::NotFound => write!(f, "配对链接不存在或无效"),
            PairingError::AlreadyClaimed => write!(f, "配对链接已被兑换，不可重复使用"),
            PairingError::Expired => write!(f, "配对链接已过期"),
            PairingError::Cancelled => write!(f, "配对链接已取消"),
            PairingError::PurposeMismatch { expected, actual } => {
                write!(f, "配对链接用途不匹配: 期望 {expected}，实际 {actual}")
            }
            PairingError::InstanceMismatch => write!(f, "配对链接目标实例不匹配"),
            PairingError::ReadOnly => write!(f, "database opened in read-only mode"),
            PairingError::Store(m) => write!(f, "sqlite error: {m}"),
        }
    }
}

impl std::error::Error for PairingError {}

impl From<StoreError> for PairingError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::ReadOnly => PairingError::ReadOnly,
            StoreError::InvalidGrant => PairingError::ForbiddenScope("权限组合无效".into()),
            other => PairingError::Store(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for PairingError {
    fn from(err: rusqlite::Error) -> Self {
        PairingError::Store(err.to_string())
    }
}

/// Encode bytes as unpadded URL-safe Base64 (RFC 4648 §5).
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((input.len() * 4 + 2) / 3);
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        }
        if i + 2 < input.len() {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

fn generate_pairing_secret() -> String {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).expect("CSPRNG failure generating pairing secret");
    base64url_encode(&buf)
}

pub fn is_valid_secret_format(secret: &str) -> bool {
    let len = secret.len();
    (20..=128).contains(&len)
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn sanitize_name(raw: &str) -> Result<String, PairingError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed.len() > 48
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(PairingError::InvalidInput(
            "设备名称只能包含字母、数字、下划线和短横线，最多 48 个字符".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn sanitize_display_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}

fn validate_pairing_scopes(
    purpose: PairingPurpose,
    scopes: &[String],
    has_sources: bool,
) -> Result<(), PairingError> {
    if scopes.is_empty() {
        return Err(PairingError::InvalidInput("至少需要一个授权范围".into()));
    }
    if purpose == PairingPurpose::RemoteSync {
        return Err(PairingError::ForbiddenScope(
            "已取消 remote_sync 设备配对用途，设备接入仅支持本人全权客户端或仅上传录音设备".into(),
        ));
    }
    for scope in scopes {
        let s = scope.trim();
        if s.is_empty() || s.chars().any(char::is_control) {
            return Err(PairingError::InvalidInput("授权范围格式无效".into()));
        }
        if s == "device:management" {
            return Err(PairingError::ForbiddenScope("禁止指定内部标记权限".into()));
        }
        if matches!(
            purpose,
            PairingPurpose::DeviceRecord | PairingPurpose::DesktopRecorder
        ) && s != "transcript:write"
        {
            return Err(PairingError::ForbiddenScope(format!(
                "录音配对用途 {} 仅允许 transcript:write 权限",
                purpose.as_str()
            )));
        }
        if purpose == PairingPurpose::MobileClient && !matches!(s, "owner" | "admin") && !MOBILE_MANAGEMENT.contains(&s) {
            return Err(PairingError::ForbiddenScope(
                "本人客户端配对统一授予完整所有者权限，不支持自定义子权限".into(),
            ));
        }
        if let Some(proj) = s.strip_prefix("project:") {
            if proj.is_empty() || proj.trim() != proj || proj.len() > 256 {
                return Err(PairingError::InvalidInput("project:* 范围格式无效".into()));
            }
        }
    }
    if has_sources {
        return Err(PairingError::ForbiddenScope(
            "设备配对不支持来源白名单限制".into(),
        ));
    }
    Ok(())
}

fn normalize_scopes(purpose: PairingPurpose, requested: Option<Vec<String>>) -> Vec<String> {
    let raw = requested.unwrap_or_else(|| purpose.default_scopes());
    let mut out = Vec::new();
    for item in raw {
        let t = item.trim();
        if !t.is_empty() && !out.iter().any(|existing: &String| existing == t) {
            out.push(t.to_string());
        }
    }
    if out.is_empty() {
        purpose.default_scopes()
    } else {
        out
    }
}

/// Reserve the final /mobile/ component for the UI, preserving a reverse
/// proxy prefix. Reject userinfo, query strings and pre-existing fragments.
pub fn mobile_entry_url(base: &str) -> Result<String, PairingError> {
    let invalid =
        || PairingError::InvalidInput("移动入口需要不含凭据、参数及片段的 HTTP(S) 地址".into());
    let url = crate::network::backend_url(base).ok_or_else(invalid)?;
    let root = url.as_str().trim_end_matches('/');
    Ok(format!(
        "{}/mobile/",
        root.strip_suffix("/mobile").unwrap_or(root)
    ))
}

pub(crate) const MOBILE_MANAGEMENT: [&str; 4] = [
    "admin",
    "memory:write",
    "commitments:write",
    "transcript:write",
];

pub fn create_mobile_management_link(
    store: &Store,
    req: CreatePairingRequest,
    issuer: &crate::store::Principal,
) -> Result<CreatedPairingLink, PairingError> {
    if !issuer.is_owner()
        || req.purpose != PairingPurpose::MobileClient
        || req.scopes.is_some()
        || req.allowed_sources.is_some()
    {
        return Err(PairingError::ForbiddenScope(
            "仅所有者可签发固定权限的移动管理链接".into(),
        ));
    }
    if req.base_url.as_deref().is_none_or(|s| s.trim().is_empty()) {
        return Err(PairingError::InvalidInput("需要可信的配对地址".into()));
    }
    issue_link(store, req, Some(issuer.id))
}

fn build_pairing_url(base_url: Option<&str>, secret: &str) -> Result<String, PairingError> {
    let raw = base_url.unwrap_or("").trim();
    if raw.is_empty() {
        return Ok(format!("#pair={secret}"));
    }
    crate::network::backend_url(raw).ok_or_else(|| PairingError::InvalidInput(
        "需要 HTTPS 或可信局域网 IP 的 HTTP 地址，不能含凭据、参数或片段".into()
    ))?;
    Ok(format!("{raw}#pair={secret}"))
}

fn parse_iso_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn derive_status(
    claimed_at: Option<&str>,
    cancelled_at: Option<&str>,
    expires_at: &str,
    now: DateTime<Utc>,
) -> String {
    if claimed_at.is_some_and(|s| !s.is_empty()) {
        "claimed".to_string()
    } else if cancelled_at.is_some_and(|s| !s.is_empty()) {
        "cancelled".to_string()
    } else if parse_iso_utc(expires_at).is_some_and(|exp| exp <= now) {
        "expired".to_string()
    } else {
        "active".to_string()
    }
}

/// Issue a new one-time pairing link bound to this instance's `instance_id`.
/// Works cleanly on a completely empty database (auto-initializes `core.instance_id`).
pub fn create_pairing_link(
    store: &Store,
    req: CreatePairingRequest,
) -> Result<CreatedPairingLink, PairingError> {
    issue_link(store, req, None)
}

fn issue_link(
    store: &Store,
    req: CreatePairingRequest,
    management_issuer: Option<i64>,
) -> Result<CreatedPairingLink, PairingError> {
    if store.read_only {
        return Err(PairingError::ReadOnly);
    }
    let ttl_secs = req.ttl_secs.unwrap_or(DEFAULT_PAIRING_TTL_SECS);
    if !(1..=MAX_PAIRING_TTL_SECS).contains(&ttl_secs) {
        return Err(PairingError::InvalidInput(format!(
            "有效期必须在 1 至 {MAX_PAIRING_TTL_SECS} 秒之间"
        )));
    }
    let name = match req.name.as_deref() {
        Some(n) => sanitize_name(n)?,
        None => String::new(),
    };
    let display_name = sanitize_display_name(req.display_name.as_deref().unwrap_or(&name));
    let allowed_sources = normalize_allowed_sources(req.allowed_sources);
    let scopes = if management_issuer.is_some() || req.purpose == PairingPurpose::MobileClient {
        if management_issuer.is_none() {
            return Err(PairingError::ForbiddenScope(
                "签发本人客户端设备链接需要所有者权限".into(),
            ));
        }
        if allowed_sources.is_some() {
            return Err(PairingError::ForbiddenScope(
                "本人客户端设备链接不支持来源限制".into(),
            ));
        }
        vec!["owner".to_string()]
    } else if req.purpose == PairingPurpose::RemoteSync {
        return Err(PairingError::ForbiddenScope(
            "已取消 remote_sync 设备配对用途，设备接入仅支持本人全权客户端或仅上传录音设备".into(),
        ));
    } else {
        let scopes = normalize_scopes(req.purpose, req.scopes);
        validate_pairing_scopes(req.purpose, &scopes, allowed_sources.is_some())?;
        scopes
    };

    let secret = generate_pairing_secret();
    let url = build_pairing_url(req.base_url.as_deref(), &secret)?;
    let secret_hash = hash_token(&secret);
    let instance_id = store.ensure_instance_id()?;

    let id = generate_uuid_v4();
    let now = Utc::now();
    let created_at = to_iso(now);
    let expires_at = to_iso(now + Duration::seconds(ttl_secs));
    let scopes_json =
        serde_json::to_string(&scopes).map_err(|e| PairingError::Store(e.to_string()))?;
    let allowed_sources_json = allowed_sources
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| PairingError::Store(e.to_string()))?;

    store.with_conn_mut(|conn| {
        ensure_pairing_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(id) = management_issuer {
            // Recheck the live principal under the write lock, including paired owners.
            if !crate::store::principal_snapshot(&tx, id)?.is_some_and(|p| p.is_owner()) {
                return Err(StoreError::InvalidKind("pairing:forbidden_scope".into()));
            }
        }
        tx.execute(
            "INSERT INTO pairing_links(
                id, secret_hash, instance_id, purpose, name, display_name,
                scopes_json, allowed_sources_json, expires_at, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                secret_hash,
                instance_id,
                req.purpose.as_str(),
                name,
                display_name,
                scopes_json,
                allowed_sources_json,
                expires_at,
                created_at,
            ],
        )?;
        tx.commit()?;
        Ok(())
    }).map_err(map_claim_store_err)?;

    Ok(CreatedPairingLink {
        id,
        url,
        secret,
        instance_id,
        purpose: req.purpose,
        name,
        display_name,
        scopes,
        allowed_sources,
        expires_at,
        created_at,
        ttl_secs,
    })
}

/// List recent pairing links without ever exposing `secret` or `secret_hash`.
pub fn list_pairing_links(
    store: &Store,
    limit: usize,
) -> Result<Vec<PairingLinkRecord>, PairingError> {
    let lim = limit.clamp(1, 200) as i64;
    let now = Utc::now();
    store
        .with_conn(|conn| {
            ensure_pairing_schema(conn)?;
            let mut stmt = conn.prepare(
                "SELECT id, instance_id, purpose, name, display_name,
                        scopes_json, allowed_sources_json, expires_at, created_at,
                        claimed_at, cancelled_at, claimed_token_id
                 FROM pairing_links
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![lim], |r| {
                    let scopes_raw: String = r.get(5)?;
                    let sources_raw: Option<String> = r.get(6)?;
                    let expires_at: String = r.get(7)?;
                    let claimed_at: Option<String> =
                        r.get::<_, Option<String>>(9)?.filter(|s| !s.is_empty());
                    let cancelled_at: Option<String> =
                        r.get::<_, Option<String>>(10)?.filter(|s| !s.is_empty());
                    let status = derive_status(
                        claimed_at.as_deref(),
                        cancelled_at.as_deref(),
                        &expires_at,
                        now,
                    );
                    Ok(PairingLinkRecord {
                        id: r.get(0)?,
                        instance_id: r.get(1)?,
                        purpose: r.get(2)?,
                        name: r.get(3)?,
                        display_name: r.get(4)?,
                        scopes: serde_json::from_str(&scopes_raw).unwrap_or_default(),
                        allowed_sources: sources_raw
                            .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok()),
                        expires_at,
                        created_at: r.get(8)?,
                        claimed_at,
                        cancelled_at,
                        claimed_token_id: r.get(11)?,
                        status,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .map_err(Into::into)
}

/// Cancel an unclaimed pairing link by ID. Returns `true` if newly cancelled.
pub fn cancel_pairing_link(store: &Store, id: &str) -> Result<bool, PairingError> {
    if store.read_only {
        return Err(PairingError::ReadOnly);
    }
    let clean_id = id.trim();
    if clean_id.is_empty() {
        return Ok(false);
    }
    let now = to_iso(Utc::now());
    store
        .with_conn(|conn| {
            ensure_pairing_schema(conn)?;
            let changed = conn.execute(
                "UPDATE pairing_links
                 SET cancelled_at = ?1
                 WHERE id = ?2
                   AND (claimed_at IS NULL OR claimed_at = '')
                   AND (cancelled_at IS NULL OR cancelled_at = '')",
                params![now, clean_id],
            )?;
            Ok(changed > 0)
        })
        .map_err(Into::into)
}

/// Read-only preview of a pairing secret. NEVER consumes or mutates the link.
pub fn preview_pairing_link(store: &Store, secret: &str) -> Result<PairingPreview, PairingError> {
    let trimmed = secret.trim();
    if !is_valid_secret_format(trimmed) {
        return Ok(PairingPreview::invalid("invalid"));
    }
    let secret_hash = hash_token(trimmed);
    let current_instance = store.instance_id().unwrap_or_default();
    let now = Utc::now();

    store
        .with_conn(|conn| {
            ensure_pairing_schema(conn)?;
            let row = conn
                .query_row(
                    "SELECT id, instance_id, purpose, display_name, scopes_json,
                            allowed_sources_json, expires_at, claimed_at, cancelled_at
                     FROM pairing_links
                     WHERE secret_hash = ?1",
                    params![secret_hash],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, Option<String>>(7)?,
                            r.get::<_, Option<String>>(8)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                id,
                instance_id,
                purpose,
                display_name,
                scopes_raw,
                sources_raw,
                expires_at,
                claimed_at,
                cancelled_at,
            )) = row
            else {
                return Ok(PairingPreview::invalid("invalid"));
            };

            if claimed_at.as_deref().is_some_and(|s| !s.is_empty()) {
                return Ok(PairingPreview::invalid("claimed"));
            }
            if cancelled_at.as_deref().is_some_and(|s| !s.is_empty()) {
                return Ok(PairingPreview::invalid("cancelled"));
            }
            if parse_iso_utc(&expires_at).is_none_or(|exp| exp <= now) {
                return Ok(PairingPreview::invalid("expired"));
            }
            if !current_instance.is_empty() && instance_id != current_instance {
                return Ok(PairingPreview::invalid("instance_mismatch"));
            }

            let scopes: Vec<String> = serde_json::from_str(&scopes_raw).unwrap_or_default();
            let allowed_sources: Option<Vec<String>> =
                sources_raw.as_deref().and_then(|s| serde_json::from_str::<Vec<String>>(s).ok());
            let grants_owner = purpose == "mobile_client"
                && sources_raw.is_none()
                && (scopes.iter().any(|s| s == "owner" || s == "admin") || scopes == MOBILE_MANAGEMENT);
            Ok(PairingPreview {
                valid: true,
                grants_owner,
                id: Some(id),
                instance_id: Some(instance_id),
                purpose: Some(purpose),
                display_name: Some(display_name),
                scopes: Some(scopes),
                allowed_sources: Some(allowed_sources),
                expires_at: Some(expires_at),
                reason: None,
            })
        })
        .map_err(Into::into)
}

/// Atomically claim a one-time pairing link and mint a fresh revocable token
/// inside a single `BEGIN IMMEDIATE` transaction.
///
/// Guarantees:
/// - Concurrent claims on the same secret allow strictly 1 winner.
/// - Any validation failure rolls back cleanly with ZERO orphan tokens.
/// - Never logs or persists the plaintext pairing secret.
pub fn claim_pairing_link(
    store: &Store,
    req: ClaimPairingRequest,
) -> Result<ClaimPairingResult, PairingError> {
    if store.read_only {
        return Err(PairingError::ReadOnly);
    }
    let trimmed = req.secret.trim();
    if !is_valid_secret_format(trimmed) {
        return Err(PairingError::NotFound);
    }
    let device_name = req.device_name.as_deref().unwrap_or_default().trim();
    if device_name.chars().count() > 64 || device_name.chars().any(char::is_control) {
        return Err(PairingError::InvalidInput("设备显示名称无效".into()));
    }
    // A localized device label is not an identity or an existing source.
    let requested_name = sanitize_name(device_name).unwrap_or_default();
    let secret_hash = hash_token(trimmed);
    let current_instance = store.ensure_instance_id()?;
    let now = Utc::now();
    let now_iso = to_iso(now);

    // Open a dedicated transaction on the store's mutex-protected connection using IMMEDIATE
    // so even cross-connection/cross-process writers serialize cleanly.
    store.with_conn_mut(|conn| {
        ensure_pairing_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT id, instance_id, purpose, name, display_name,
                        scopes_json, allowed_sources_json, expires_at,
                        claimed_at, cancelled_at
                 FROM pairing_links
                 WHERE secret_hash = ?1",
                params![secret_hash],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, Option<String>>(8)?,
                        r.get::<_, Option<String>>(9)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            link_id,
            instance_id,
            purpose_raw,
            link_name,
            link_display_name,
            scopes_raw,
            sources_raw,
            expires_at,
            claimed_at,
            cancelled_at,
        )) = row
        else {
            return Err(StoreError::InvalidKind("pairing:not_found".into()));
        };

        if claimed_at.as_deref().is_some_and(|s| !s.is_empty()) {
            return Err(StoreError::InvalidKind("pairing:already_claimed".into()));
        }
        if cancelled_at.as_deref().is_some_and(|s| !s.is_empty()) {
            return Err(StoreError::InvalidKind("pairing:cancelled".into()));
        }
        if parse_iso_utc(&expires_at).is_none_or(|exp| exp <= now) {
            return Err(StoreError::InvalidKind("pairing:expired".into()));
        }
        if instance_id != current_instance {
            return Err(StoreError::InvalidKind("pairing:instance_mismatch".into()));
        }
        if let Some(ref exp_inst) = req.expected_instance_id {
            let trimmed_exp = exp_inst.trim();
            if !trimmed_exp.is_empty() && trimmed_exp != instance_id {
                return Err(StoreError::InvalidKind("pairing:instance_mismatch".into()));
            }
        }
        let Some(purpose) = PairingPurpose::parse(&purpose_raw) else {
            return Err(StoreError::InvalidKind("pairing:not_found".into()));
        };
        if let Some(expected) = req.expected_purpose {
            if expected != purpose {
                return Err(StoreError::InvalidKind(format!(
                    "pairing:purpose_mismatch:{}:{}",
                    expected.as_str(),
                    purpose.as_str()
                )));
            }
        }

        let scopes: Vec<String> = serde_json::from_str(&scopes_raw).unwrap_or_default();
        let restricted = sources_raw.is_some();
        let allowed_sources = normalize_allowed_sources(sources_raw
            .map(|s| serde_json::from_str::<Vec<String>>(&s)).transpose()
            .map_err(|_| StoreError::InvalidKind("pairing:forbidden_scope".into()))?);
        let management = purpose == PairingPurpose::MobileClient
            && !restricted
            && (scopes.iter().any(|s| s == "owner" || s == "admin") || scopes == MOBILE_MANAGEMENT);
        if management && (req.expected_purpose != Some(PairingPurpose::MobileClient)
            || req.expected_instance_id.as_deref().map(str::trim) != Some(current_instance.as_str())) {
            return Err(StoreError::InvalidKind("pairing:instance_mismatch".into()));
        }
        if (restricted && allowed_sources.is_none()) || (management && restricted)
            || (!management && validate_pairing_scopes(purpose, &scopes, restricted).is_err()) {
            return Err(StoreError::InvalidKind("pairing:forbidden_scope".into()));
        }
        let final_scopes = if management {
            vec!["owner".to_string()]
        } else {
            scopes
        };
        let final_scopes_json =
            serde_json::to_string(&final_scopes).map_err(|e| StoreError::Sqlite(e.to_string()))?;

        let base_token_name = if !link_name.is_empty() {
            link_name.clone()
        } else if !link_display_name.is_empty() {
            sanitize_name(&link_display_name).unwrap_or_else(|_| {
                format!("{}-{}", purpose.default_prefix(), &link_id[..8.min(link_id.len())])
            })
        } else if !requested_name.is_empty() {
            requested_name.clone()
        } else {
            format!("{}-{}", purpose.default_prefix(), &link_id[..8.min(link_id.len())])
        };
        let mut token_name = base_token_name.clone();
        let exists: Option<i64> = tx
            .query_row(
                "SELECT id FROM tokens WHERE name = ?1 UNION ALL SELECT id FROM sources WHERE name = ?1 LIMIT 1",
                params![token_name],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            token_name = format!("{}-{}", base_token_name, &generate_uuid_v4()[..8]);
        }

        let display_name = if !device_name.is_empty() && link_display_name.is_empty() {
            device_name.to_owned()
        } else if !link_display_name.is_empty() {
            link_display_name
        } else {
            token_name.clone()
        };

        let raw_token = mint_token();
        let token_hash = hash_token(&raw_token);
        let client_label = purpose.client_label();
        let via = format!("pair-link:{}", purpose.as_str());

        tx.execute(
            "INSERT INTO tokens(name, hash, scopes, created_at, client, via, display_name)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                token_name,
                token_hash,
                final_scopes_json,
                now_iso,
                client_label,
                via,
                display_name
            ],
        )?;
        let token_id = tx.last_insert_rowid();

        if let Some(ref sources) = allowed_sources {
            let key = format!("{KV_TOKEN_SOURCES_PREFIX}{token_name}");
            let json = serde_json::to_string(sources)
                .map_err(|e| StoreError::Sqlite(e.to_string()))?;
            tx.execute(
                "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, json, now_iso],
            )?;
        }

        // Strict CAS guard — guarantees zero orphan token commit.
        let updated = tx.execute(
            "UPDATE pairing_links
             SET claimed_at = ?1, claimed_token_id = ?2
             WHERE id = ?3
               AND (claimed_at IS NULL OR claimed_at = '')
               AND (cancelled_at IS NULL OR cancelled_at = '')",
            params![now_iso, token_id, link_id],
        )?;
        if updated != 1 {
            return Err(StoreError::InvalidKind("pairing:already_claimed".into()));
        }

        tx.commit()?;
        Ok(ClaimPairingResult {
            ok: true,
            link_id,
            instance_id,
            purpose: purpose.as_str().to_string(),
            token_id,
            token_name,
            display_name,
            token: raw_token,
            scopes: final_scopes,
            allowed_sources,
            claimed_at: now_iso,
        })
    })
    .map_err(map_claim_store_err)
}

fn map_claim_store_err(err: StoreError) -> PairingError {
    match err {
        StoreError::ReadOnly => PairingError::ReadOnly,
        StoreError::InvalidKind(tag) => {
            if tag == "pairing:not_found" {
                PairingError::NotFound
            } else if tag == "pairing:already_claimed" {
                PairingError::AlreadyClaimed
            } else if tag == "pairing:cancelled" {
                PairingError::Cancelled
            } else if tag == "pairing:expired" {
                PairingError::Expired
            } else if tag == "pairing:instance_mismatch" {
                PairingError::InstanceMismatch
            } else if tag == "pairing:forbidden_scope" {
                PairingError::ForbiddenScope("配对链接包含禁止的权限范围".into())
            } else if let Some(rest) = tag.strip_prefix("pairing:purpose_mismatch:") {
                let (expected, actual) = rest.split_once(':').unwrap_or(("", ""));
                PairingError::PurposeMismatch {
                    expected: expected.to_string(),
                    actual: actual.to_string(),
                }
            } else {
                PairingError::Store(tag)
            }
        }
        other => PairingError::Store(other.to_string()),
    }
}

/// Test/maintenance helper to set a pairing link's `expires_at` timestamp.
pub fn force_pairing_expiry_for_test(
    store: &Store,
    id: &str,
    expires_at: DateTime<Utc>,
) -> Result<(), PairingError> {
    let iso = to_iso(expires_at);
    store
        .with_conn(|conn| {
            ensure_pairing_schema(conn)?;
            conn.execute(
                "UPDATE pairing_links SET expires_at = ?1 WHERE id = ?2",
                params![iso, id],
            )?;
            Ok(())
        })
        .map_err(Into::into)
}
