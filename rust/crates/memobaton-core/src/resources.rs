//! Reusable signed resource-pack lifecycle (`resources/`).
//!
//! Supports model, dictionary, template, and compatible resource bundles
//! (e.g. `semantic` embedding packs, `sherpa` ASR packs) with:
//! - Real Ed25519 signature verification via `ring::signature`
//! - Trusted public keys stored in SQLite (`resource_trusted_keys`) and/or
//!   `MEMOBATON_RESOURCE_TRUSTED_KEYS` (fallback `MEMOPHIN_RESOURCE_TRUSTED_KEYS`) (`key_id:pubkey_hex,...`)
//! - Strict checks for platform, arch, engine compatibility, SHA-256 digest,
//!   path traversal, and available disk space
//! - Local compatible model discovery/reuse without re-downloading
//! - Staged install -> verify -> trial load -> atomic `active`/`previous` pointer switch
//! - Clean failure rollback (discards staging, keeps previous working version untouched)
//! - Semantic vector index invalidation when active semantic model signature changes
//! - Reference-checked delete (refuses active or referenced versions; never deletes user data)

use crate::semantic::clear_all_vectors;
use crate::sherpa::{discover_asr_model, inspect_model_dir};
use crate::store::{to_iso, Store, StoreError};
use chrono::Utc;
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use tokio::io::AsyncWriteExt;

pub const ENV_TRUSTED_KEYS: &str = "MEMOBATON_RESOURCE_TRUSTED_KEYS";
pub const LEGACY_ENV_TRUSTED_KEYS: &str = "MEMOPHIN_RESOURCE_TRUSTED_KEYS";
pub const ENV_ALLOW_LOOPBACK_DOWNLOAD: &str = "MEMOBATON_RESOURCE_ALLOW_LOOPBACK";
pub const LEGACY_ENV_ALLOW_LOOPBACK_DOWNLOAD: &str = "MEMOPHIN_RESOURCE_ALLOW_LOOPBACK";
pub const DEFAULT_FREE_SPACE_MARGIN_BYTES: u64 = 1024 * 1024; // 1 MiB safety buffer
pub const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB cap for large ASR/embedding models
pub const DEFAULT_DOWNLOAD_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_READ_TIMEOUT_SECS: u64 = 60;
const MAX_DOWNLOAD_REDIRECTS: usize = 5;

static DOWNLOAD_LOCKS: std::sync::OnceLock<
    std::sync::Mutex<BTreeMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::OnceLock::new();

fn acquire_download_lock_handle(id: &str, version: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    let map = DOWNLOAD_LOCKS.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()));
    let key = format!("{id}@{version}");
    let mut guard = map.lock().unwrap();
    guard
        .entry(key)
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub const RESOURCES_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS resource_packs (
    id TEXT NOT NULL,
    version TEXT NOT NULL,
    kind TEXT NOT NULL,
    engine TEXT NOT NULL DEFAULT '',
    platform TEXT NOT NULL DEFAULT 'any',
    arch TEXT NOT NULL DEFAULT 'any',
    sha256 TEXT NOT NULL,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    key_id TEXT NOT NULL DEFAULT '',
    signature TEXT NOT NULL DEFAULT '',
    install_path TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    model_signature TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'installed',
    installed_at TEXT NOT NULL,
    last_error TEXT,
    PRIMARY KEY (id, version)
);
CREATE TABLE IF NOT EXISTS resource_pointers (
    id TEXT PRIMARY KEY,
    active_version TEXT,
    previous_version TEXT,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resource_refs (
    resource_id TEXT NOT NULL,
    version TEXT NOT NULL,
    consumer_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (resource_id, version, consumer_id)
);
CREATE TABLE IF NOT EXISTS resource_trusted_keys (
    key_id TEXT PRIMARY KEY,
    public_key_hex TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    added_at TEXT NOT NULL
);
"#;

pub fn ensure_resources_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(RESOURCES_SCHEMA_SQL)
}

pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

pub fn current_arch() -> &'static str {
    std::env::consts::ARCH
}

pub fn default_supported_engines() -> Vec<String> {
    vec![
        "sherpa-onnx".to_string(),
        "sherpa".to_string(),
        "onnx".to_string(),
        "semantic-local".to_string(),
        "dict".to_string(),
        "rules".to_string(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceManifest {
    pub id: String,
    pub version: String,
    pub kind: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default = "default_any")]
    pub platform: String,
    #[serde(default = "default_any")]
    pub arch: String,
    pub sha256: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub min_free_bytes: Option<u64>,
    #[serde(default)]
    pub key_id: String,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub model_signature: String,
    #[serde(default = "default_entry_file")]
    pub entry_file: String,
}

fn default_any() -> String {
    "any".to_string()
}

fn default_entry_file() -> String {
    "model.bin".to_string()
}

impl ResourceManifest {
    /// Deterministic canonical payload signed by Ed25519 publishers.
    pub fn canonical_signing_bytes(&self) -> Vec<u8> {
        self.canonical_signing_bytes_with_domain("memobaton-resource-v1")
    }

    /// Legacy canonical payload accepted as fallback for pre-signed Memophin resource packs.
    pub fn legacy_canonical_signing_bytes(&self) -> Vec<u8> {
        self.canonical_signing_bytes_with_domain("memophin-resource-v1")
    }

    fn canonical_signing_bytes_with_domain(&self, domain: &str) -> Vec<u8> {
        format!(
            "{domain}\n\
id={}\n\
version={}\n\
kind={}\n\
engine={}\n\
platform={}\n\
arch={}\n\
sha256={}\n\
size_bytes={}\n\
key_id={}\n\
model_signature={}\n\
entry_file={}\n",
            self.id.trim(),
            self.version.trim(),
            self.kind.trim(),
            self.engine.trim(),
            self.platform.trim(),
            self.arch.trim(),
            self.sha256.trim().to_ascii_lowercase(),
            self.size_bytes,
            self.key_id.trim(),
            self.model_signature.trim(),
            self.entry_file.trim(),
        )
        .into_bytes()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckReason {
    pub code: String,
    pub field: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestCheckResult {
    pub accepted: bool,
    pub signature_verified: bool,
    pub digest_verified: Option<bool>,
    pub platform: String,
    pub arch: String,
    pub reasons: Vec<CheckReason>,
}

#[derive(Debug, Clone, Default)]
pub struct CheckOptions {
    pub actual_sha256: Option<String>,
    pub available_bytes: Option<u64>,
    pub supported_engines: Option<Vec<String>>,
    pub require_signature: bool,
}

impl CheckOptions {
    pub fn strict() -> Self {
        Self {
            actual_sha256: None,
            available_bytes: None,
            supported_engines: Some(default_supported_engines()),
            require_signature: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourcePackRecord {
    pub id: String,
    pub version: String,
    pub kind: String,
    pub engine: String,
    pub platform: String,
    pub arch: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub key_id: String,
    pub install_path: String,
    pub model_signature: String,
    pub status: String,
    pub installed_at: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourcePointerRecord {
    pub id: String,
    pub active_version: Option<String>,
    pub previous_version: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceRefRecord {
    pub resource_id: String,
    pub version: String,
    pub consumer_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredLocalModel {
    pub id: String,
    pub kind: String,
    pub path: String,
    pub size_bytes: u64,
    pub engine: String,
    pub reusable: bool,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourcesReport {
    pub platform: String,
    pub arch: String,
    pub resources_dir: String,
    pub trusted_key_ids: Vec<String>,
    pub packs: Vec<ResourcePackRecord>,
    pub pointers: Vec<ResourcePointerRecord>,
    pub refs: Vec<ResourceRefRecord>,
    pub discovered_local: Vec<DiscoveredLocalModel>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallOutcome {
    pub ok: bool,
    pub id: String,
    pub version: String,
    pub kind: String,
    pub active_version: Option<String>,
    pub previous_version: Option<String>,
    pub install_path: String,
    pub signature_verified: bool,
    pub cleared_stale_vectors: usize,
    pub model_signature: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RollbackOutcome {
    pub ok: bool,
    pub id: String,
    pub active_version: String,
    pub previous_version: Option<String>,
    pub cleared_stale_vectors: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeleteOutcome {
    pub ok: bool,
    pub id: String,
    pub version: String,
    pub freed_bytes: u64,
    pub preserves: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum ResourceError {
    Rejected(ManifestCheckResult),
    TrialLoadFailed {
        id: String,
        version: String,
        reason: String,
    },
    InUse(String),
    NotFound(String),
    InvalidInput(String),
    InsufficientSpace(String),
    ReadOnly,
    Io(String),
    Store(String),
}

impl std::fmt::Display for ResourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResourceError::Rejected(r) => {
                let msgs: Vec<&str> = r.reasons.iter().map(|c| c.message.as_str()).collect();
                write!(f, "资源包校验未通过: {}", msgs.join("; "))
            }
            ResourceError::TrialLoadFailed { id, version, reason } => {
                write!(f, "资源包 {id}@{version} 试载失败，已保留原可用版本: {reason}")
            }
            ResourceError::InUse(m) => write!(f, "{m}"),
            ResourceError::NotFound(m) => write!(f, "{m}"),
            ResourceError::InvalidInput(m) => write!(f, "{m}"),
            ResourceError::InsufficientSpace(m) => write!(f, "{m}"),
            ResourceError::ReadOnly => write!(f, "database opened in read-only mode"),
            ResourceError::Io(m) => write!(f, "io error: {m}"),
            ResourceError::Store(m) => write!(f, "store error: {m}"),
        }
    }
}

impl std::error::Error for ResourceError {}

impl From<StoreError> for ResourceError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::ReadOnly => ResourceError::ReadOnly,
            other => ResourceError::Store(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for ResourceError {
    fn from(err: rusqlite::Error) -> Self {
        ResourceError::Store(err.to_string())
    }
}

impl From<std::io::Error> for ResourceError {
    fn from(err: std::io::Error) -> Self {
        ResourceError::Io(err.to_string())
    }
}

pub fn resources_root(store: &Store) -> PathBuf {
    store
        .db_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("resources")
}

/// Generate a fresh Ed25519 keypair (PKCS#8 bytes, 32-byte raw public key hex).
pub fn generate_ed25519_keypair() -> Result<(Vec<u8>, String), ResourceError> {
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| ResourceError::InvalidInput("failed to generate Ed25519 keypair".into()))?;
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| ResourceError::InvalidInput("failed to parse generated PKCS#8".into()))?;
    Ok((pkcs8.as_ref().to_vec(), hex::encode(kp.public_key().as_ref())))
}

/// Sign a `ResourceManifest`'s canonical bytes with an Ed25519 PKCS#8 private key.
/// Returns lowercase hex signature (128 hex chars = 64 bytes).
pub fn sign_manifest(manifest: &ResourceManifest, pkcs8: &[u8]) -> Result<String, ResourceError> {
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8)
        .map_err(|_| ResourceError::InvalidInput("invalid Ed25519 PKCS#8 private key".into()))?;
    let sig = kp.sign(&manifest.canonical_signing_bytes());
    Ok(hex::encode(sig.as_ref()))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

/// Validate a resource `id`, `version`, or `key_id` against path traversal and odd characters.
pub fn validate_safe_token(raw: &str, field: &str) -> Result<String, CheckReason> {
    let s = raw.trim();
    if s.is_empty()
        || s.len() > 96
        || s.starts_with('.')
        || s.contains("..")
        || s.contains('/')
        || s.contains('\\')
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(CheckReason {
            code: "path_traversal".to_string(),
            field: field.to_string(),
            message: format!("{field} 包含非法字符或路径穿越特征"),
        });
    }
    Ok(s.to_string())
}

/// Validate a relative entry path inside a resource pack.
pub fn validate_safe_rel_path(raw: &str, field: &str) -> Result<PathBuf, CheckReason> {
    let s = raw.trim();
    if s.is_empty() || s.contains('\0') || s.contains('\\') || s.starts_with('/') {
        return Err(CheckReason {
            code: "path_traversal".to_string(),
            field: field.to_string(),
            message: format!("{field} 不是安全的相对路径"),
        });
    }
    let path = Path::new(s);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            _ => {
                return Err(CheckReason {
                    code: "path_traversal".to_string(),
                    field: field.to_string(),
                    message: format!("{field} 包含不允许的路径片段"),
                });
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(CheckReason {
            code: "path_traversal".to_string(),
            field: field.to_string(),
            message: format!("{field} 不能为空"),
        });
    }
    Ok(clean)
}

pub fn add_trusted_key(
    store: &Store,
    key_id: &str,
    public_key_hex: &str,
    label: &str,
) -> Result<(), ResourceError> {
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }
    validate_safe_token(key_id, "key_id")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let key_bytes = hex::decode(public_key_hex.trim())
        .map_err(|_| ResourceError::InvalidInput("public_key_hex 必须是合法十六进制".into()))?;
    if key_bytes.len() != 32 {
        return Err(ResourceError::InvalidInput(
            "Ed25519 公钥长度必须为 32 字节 (64 位十六进制)".into(),
        ));
    }
    let norm_hex = hex::encode(&key_bytes);
    let now = to_iso(Utc::now());
    store
        .with_conn(|conn| {
            ensure_resources_schema(conn)?;
            conn.execute(
                "INSERT INTO resource_trusted_keys(key_id, public_key_hex, label, added_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(key_id) DO UPDATE SET public_key_hex = excluded.public_key_hex, label = excluded.label",
                params![key_id.trim(), norm_hex, label.trim(), now],
            )?;
            Ok(())
        })
        .map_err(Into::into)
}

pub fn load_trusted_keys(store: &Store) -> BTreeMap<String, Vec<u8>> {
    let mut keys = BTreeMap::new();
    if let Some(env_raw) = crate::env_var_compat(ENV_TRUSTED_KEYS, LEGACY_ENV_TRUSTED_KEYS) {
        for pair in env_raw.split(',') {
            let trimmed = pair.trim();
            if let Some((kid, hex_pub)) = trimmed.split_once(':') {
                if let Ok(bytes) = hex::decode(hex_pub.trim()) {
                    if bytes.len() == 32 {
                        keys.insert(kid.trim().to_string(), bytes);
                    }
                }
            }
        }
    }
    if let Ok(db_keys) = store.with_conn(|conn| {
        ensure_resources_schema(conn)?;
        let mut stmt = conn.prepare("SELECT key_id, public_key_hex FROM resource_trusted_keys")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }) {
        for (kid, hex_pub) in db_keys {
            if let Ok(bytes) = hex::decode(hex_pub.trim()) {
                if bytes.len() == 32 {
                    keys.insert(kid, bytes);
                }
            }
        }
    }
    keys
}

/// Decode base64 (standard or URL-safe, with or without padding).
pub fn decode_base64_flexible(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(format!("invalid base64 byte: 0x{b:02x}")),
        }
    };
    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    let mut i = 0;
    while i < clean.len() {
        let rem = clean.len() - i;
        if rem == 1 {
            return Err("invalid base64 length".into());
        }
        let a = val(clean[i])?;
        let b = val(clean[i + 1])?;
        out.push((a << 2) | (b >> 4));
        if rem >= 3 {
            let c = val(clean[i + 2])?;
            out.push((b << 4) | (c >> 2));
            if rem >= 4 {
                let d = val(clean[i + 3])?;
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    Ok(out)
}

fn decode_signature_bytes(sig: &str) -> Result<Vec<u8>, String> {
    let trimmed = sig.trim();
    if trimmed.is_empty() {
        return Err("missing signature".into());
    }
    if trimmed.len() == 128 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex::decode(trimmed).map_err(|e| e.to_string());
    }
    decode_base64_flexible(trimmed)
}

/// Query free bytes on the filesystem containing `path` (Unix `df -kP`, Windows `GetDiskFreeSpaceExW`).
pub fn available_disk_bytes(path: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        let probe = if path.exists() {
            path
        } else {
            path.parent().filter(|p| p.exists()).unwrap_or(Path::new("/"))
        };
        let output = std::process::Command::new("df")
            .arg("-kP")
            .arg(probe)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let line = text.lines().nth(1)?;
        let avail_kb: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
        Some(avail_kb.saturating_mul(1024))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let probe = if path.exists() {
            path
        } else {
            path.parent().filter(|p| p.exists()).unwrap_or(Path::new("."))
        };
        let mut wide: Vec<u16> = probe.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        };
        if ok != 0 {
            Some(free_avail)
        } else {
            None
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// Verify manifest fields, Ed25519 signature, platform/arch/engine compatibility,
/// SHA-256 digest (when `actual_sha256` supplied), and available disk space.
pub fn check_manifest(
    store: &Store,
    manifest: &ResourceManifest,
    opts: &CheckOptions,
) -> ManifestCheckResult {
    let mut reasons = Vec::new();
    let plat = current_platform().to_string();
    let arch = current_arch().to_string();

    if let Err(r) = validate_safe_token(&manifest.id, "id") {
        reasons.push(r);
    }
    if let Err(r) = validate_safe_token(&manifest.version, "version") {
        reasons.push(r);
    }
    if manifest.kind.trim().is_empty() {
        reasons.push(CheckReason {
            code: "invalid_kind".into(),
            field: "kind".into(),
            message: "资源类型 kind 不能为空".into(),
        });
    }
    if let Err(r) = validate_safe_rel_path(&manifest.entry_file, "entry_file") {
        reasons.push(r);
    }

    let m_plat = manifest.platform.trim();
    if !m_plat.is_empty() && m_plat != "any" && !m_plat.eq_ignore_ascii_case(&plat) {
        reasons.push(CheckReason {
            code: "platform_mismatch".into(),
            field: "platform".into(),
            message: format!("资源平台 {m_plat} 与当前宿主 {plat} 不匹配"),
        });
    }
    let m_arch = manifest.arch.trim();
    if !m_arch.is_empty() && m_arch != "any" && !m_arch.eq_ignore_ascii_case(&arch) {
        reasons.push(CheckReason {
            code: "arch_mismatch".into(),
            field: "arch".into(),
            message: format!("资源架构 {m_arch} 与当前宿主 {arch} 不匹配"),
        });
    }

    let m_engine = manifest.engine.trim();
    if let Some(ref supported) = opts.supported_engines {
        if !m_engine.is_empty()
            && m_engine != "any"
            && !supported.iter().any(|e| e.eq_ignore_ascii_case(m_engine))
        {
            reasons.push(CheckReason {
                code: "engine_incompatible".into(),
                field: "engine".into(),
                message: format!("宿主不支持推理引擎 {m_engine}"),
            });
        }
    }

    let sha = manifest.sha256.trim().to_ascii_lowercase();
    let sha_syntax_ok = sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit());
    let mut digest_verified = None;
    if !sha_syntax_ok {
        reasons.push(CheckReason {
            code: "invalid_sha256".into(),
            field: "sha256".into(),
            message: "manifest sha256 必须为 64 位十六进制摘要".into(),
        });
        digest_verified = Some(false);
    } else if let Some(ref actual) = opts.actual_sha256 {
        let actual_lower = actual.trim().to_ascii_lowercase();
        if actual_lower == sha {
            digest_verified = Some(true);
        } else {
            digest_verified = Some(false);
            reasons.push(CheckReason {
                code: "sha256_mismatch".into(),
                field: "sha256".into(),
                message: "资源内容 SHA-256 与清单不符".into(),
            });
        }
    }

    let needed = manifest
        .min_free_bytes
        .unwrap_or_else(|| manifest.size_bytes.saturating_add(DEFAULT_FREE_SPACE_MARGIN_BYTES));
    let avail = opts
        .available_bytes
        .or_else(|| available_disk_bytes(&resources_root(store)));
    if let Some(free) = avail {
        if free < needed {
            reasons.push(CheckReason {
                code: "insufficient_space".into(),
                field: "size_bytes".into(),
                message: format!("磁盘可用空间不足: 需要 {needed} 字节，可用 {free} 字节"),
            });
        }
    }

    // Real Ed25519 signature verification via `ring`.
    let mut signature_verified = false;
    if manifest.signature.trim().is_empty() {
        if opts.require_signature {
            reasons.push(CheckReason {
                code: "missing_signature".into(),
                field: "signature".into(),
                message: "缺少资源包 Ed25519 签名".into(),
            });
        }
    } else if manifest.key_id.trim().is_empty() {
        reasons.push(CheckReason {
            code: "missing_key_id".into(),
            field: "key_id".into(),
            message: "缺少签名公钥标识 key_id".into(),
        });
    } else {
        let trusted = load_trusted_keys(store);
        let Some(pubkey_bytes) = trusted.get(manifest.key_id.trim()) else {
            reasons.push(CheckReason {
                code: "untrusted_key".into(),
                field: "key_id".into(),
                message: format!("签名公钥 {} 不在受信列表中", manifest.key_id.trim()),
            });
            return ManifestCheckResult {
                accepted: false,
                signature_verified: false,
                digest_verified,
                platform: plat,
                arch,
                reasons,
            };
        };
        match decode_signature_bytes(&manifest.signature) {
            Ok(sig_bytes) if sig_bytes.len() == 64 => {
                let pubkey = UnparsedPublicKey::new(&ED25519, pubkey_bytes);
                let ok_primary = pubkey
                    .verify(&manifest.canonical_signing_bytes(), &sig_bytes)
                    .is_ok();
                let ok_legacy = !ok_primary
                    && pubkey
                        .verify(&manifest.legacy_canonical_signing_bytes(), &sig_bytes)
                        .is_ok();
                if ok_primary || ok_legacy {
                    signature_verified = true;
                } else {
                    reasons.push(CheckReason {
                        code: "invalid_signature".into(),
                        field: "signature".into(),
                        message: "Ed25519 签名验签失败，清单可能已被篡改".into(),
                    });
                }
            }
            _ => reasons.push(CheckReason {
                code: "invalid_signature".into(),
                field: "signature".into(),
                message: "签名格式无效，期望 64 字节 Ed25519 签名".into(),
            }),
        }
    }

    ManifestCheckResult {
        accepted: reasons.is_empty(),
        signature_verified,
        digest_verified,
        platform: plat,
        arch,
        reasons,
    }
}

/// Default trial-load validator invoked before switching the `active` pointer.
pub fn default_trial_load(staged_dir: &Path, manifest: &ResourceManifest) -> Result<(), String> {
    let entry_rel = validate_safe_rel_path(&manifest.entry_file, "entry_file")
        .map_err(|r| r.message)?;
    let entry_path = staged_dir.join(&entry_rel);
    let meta = std::fs::metadata(&entry_path)
        .map_err(|e| format!("entry_file {} 缺失或不可读: {e}", entry_rel.display()))?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(format!("entry_file {} 为空文件", entry_rel.display()));
    }

    match manifest.kind.trim() {
        "asr" | "sherpa" => {
            // ASR packs must contain tokens.txt (or asr-tokens.txt) and a valid ONNX model structure.
            let has_tokens = staged_dir.join("tokens.txt").is_file()
                || staged_dir.join("asr-tokens.txt").is_file();
            if !has_tokens {
                return Err("ASR 资源包缺少 tokens.txt".into());
            }
            if inspect_model_dir(staged_dir, "auto").is_none() {
                return Err("Sherpa ASR 模型目录结构校验失败（缺少有效的 .onnx 模型文件或 tokens.txt）".into());
            }
        }
        "semantic" | "embedding" => {
            // If entry file is JSON descriptor/weights, validate it parses cleanly.
            if entry_rel
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("json"))
            {
                let data = std::fs::read(&entry_path)
                    .map_err(|e| format!("读取 semantic 模型描述失败: {e}"))?;
                let v: serde_json::Value = serde_json::from_slice(&data)
                    .map_err(|e| format!("semantic 模型描述 JSON 损坏: {e}"))?;
                if !v.is_object() {
                    return Err("semantic 模型描述必须为 JSON 对象".into());
                }
                if let Some(dims) = v.get("dims").and_then(|d| d.as_u64()) {
                    if dims == 0 || dims > 16384 {
                        return Err(format!("semantic 模型维度无效: {dims}"));
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// Compute deterministic SHA-256 over a directory's sorted relative file list and contents.
pub fn directory_sha256(dir: &Path) -> Result<(String, u64), ResourceError> {
    let mut files = Vec::new();
    collect_files_sorted(dir, dir, &mut files)?;
    let mut hasher = Sha256::new();
    let mut total_bytes = 0u64;
    for (rel, full) in files {
        let bytes = std::fs::read(&full)?;
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        let file_hash = sha256_hex(&bytes);
        hasher.update(rel.as_bytes());
        hasher.update(b":");
        hasher.update(file_hash.as_bytes());
        hasher.update(b"\n");
    }
    Ok((hex::encode(hasher.finalize()), total_bytes))
}

fn collect_files_sorted(
    root: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), ResourceError> {
    let mut entries: Vec<_> = std::fs::read_dir(cur)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            return Err(ResourceError::InvalidInput(
                "资源包目录禁止包含符号链接".into(),
            ));
        }
        let path = entry.path();
        if ftype.is_dir() {
            collect_files_sorted(root, &path, out)?;
        } else if ftype.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|_| ResourceError::InvalidInput("路径前缀校验失败".into()))?
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else if let Ok(m) = entry.metadata() {
                total = total.saturating_add(m.len());
            }
        }
    }
    total
}

fn copy_dir_safe(src: &Path, dst: &Path) -> Result<(), ResourceError> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ftype = entry.file_type()?;
        if ftype.is_symlink() {
            return Err(ResourceError::InvalidInput("禁止导入符号链接".into()));
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        validate_safe_token(&name_str, "file_name")
            .map_err(|r| ResourceError::InvalidInput(r.message))?;
        let dst_path = dst.join(&name);
        if ftype.is_dir() {
            copy_dir_safe(&entry.path(), &dst_path)?;
        } else if ftype.is_file() {
            std::fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

pub enum ResourceSource<'a> {
    SingleFile(&'a [u8]),
    LocalDir(&'a Path),
}

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Allow loopback (`127.0.0.1`, `::1`, `localhost`) URLs (including plain `http://`).
    /// Defaults to `allow_loopback_from_env()` so loopback is only permitted via explicit opt-in.
    pub allow_loopback: bool,
    pub max_bytes: u64,
    pub timeout_secs: u64,
    pub check_opts: CheckOptions,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            allow_loopback: allow_loopback_from_env(),
            max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
            timeout_secs: DEFAULT_DOWNLOAD_TIMEOUT_SECS,
            check_opts: CheckOptions::strict(),
        }
    }
}

pub fn allow_loopback_from_env() -> bool {
    crate::env_var_compat(ENV_ALLOW_LOOPBACK_DOWNLOAD, LEGACY_ENV_ALLOW_LOOPBACK_DOWNLOAD)
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadOutcome {
    pub ok: bool,
    pub id: String,
    pub version: String,
    pub kind: String,
    pub url: String,
    pub resumed_from_bytes: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub fallback_reset: bool,
    pub sha256: String,
    pub active_version: Option<String>,
    pub previous_version: Option<String>,
    pub install_path: String,
    pub signature_verified: bool,
    pub cleared_stale_vectors: usize,
    pub model_signature: String,
}

fn is_blocked_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return !allow_loopback;
            }
            let oct = v4.octets();
            let is_this_network = oct[0] == 0; // 0.0.0.0/8
            let is_cgnat = oct[0] == 100 && (64..=127).contains(&oct[1]);
            v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || is_this_network
                || is_cgnat
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4), allow_loopback);
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }
            let segs = v6.segments();
            let is_unique_local = (segs[0] & 0xfe00) == 0xfc00;
            let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
            let is_nat64 = segs[0] == 0x0064
                && segs[1] == 0xff9b
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0;
            let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;
            let is_6to4 = segs[0] == 0x2002;
            v6.is_unspecified()
                || v6.is_multicast()
                || is_unique_local
                || is_link_local
                || is_nat64
                || is_teredo
                || is_6to4
        }
    }
}

/// Strictly validate a resource pack download URL against SSRF and unsafe schemes.
/// - Allows only `http` / `https`
/// - Rejects credentials in URL (`user:pass@host`)
/// - Blocks private, link-local (including `169.254.169.254`), CGNAT, `0.0.0.0/8`,
///   NAT64/Teredo/6to4, unspecified, and multicast IPs
/// - Allows plain `http://` and loopback hosts ONLY when `allow_loopback == true`
pub fn validate_download_url(raw: &str, allow_loopback: bool) -> Result<reqwest::Url, ResourceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ResourceError::InvalidInput("下载 URL 不能为空".into()));
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| ResourceError::InvalidInput(format!("下载 URL 无效: {e}")))?;

    let scheme = url.scheme();
    if !matches!(scheme, "http" | "https") {
        return Err(ResourceError::InvalidInput(format!(
            "不支持的下载协议: {scheme}（仅允许 https 或显式启用的 loopback http）"
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ResourceError::InvalidInput(
            "下载 URL 禁止包含用户名或密码凭据".into(),
        ));
    }
    let Some(host_raw) = url.host_str() else {
        return Err(ResourceError::InvalidInput("下载 URL 缺少主机名".into()));
    };
    let host = host_raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host_raw)
        .trim_end_matches('.')
        .to_ascii_lowercase();

    let is_loopback_name = host == "localhost"
        || host
            .parse::<IpAddr>()
            .ok()
            .is_some_and(|ip| ip.is_loopback());

    if scheme == "http" && !(allow_loopback && is_loopback_name) {
        return Err(ResourceError::InvalidInput(
            "资源下载必须使用 HTTPS（loopback HTTP 需显式启用）".into(),
        ));
    }

    if is_loopback_name && !allow_loopback {
        return Err(ResourceError::InvalidInput(
            "未启用 loopback 资源下载，已拒绝本机回环地址".into(),
        ));
    }

    if host == "metadata.google.internal"
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err(ResourceError::InvalidInput(format!(
            "禁止从内网或元数据域名下载资源: {host}"
        )));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip, allow_loopback) {
            return Err(ResourceError::InvalidInput(format!(
                "禁止从受保护的私有/链路本地/回环地址下载资源: {ip}"
            )));
        }
    }

    Ok(url)
}

async fn resolve_and_guard_url(
    url: &reqwest::Url,
    allow_loopback: bool,
) -> Result<Vec<std::net::SocketAddr>, ResourceError> {
    let host_raw = url
        .host_str()
        .ok_or_else(|| ResourceError::InvalidInput("下载 URL 缺少主机名".into()))?;
    let host = host_raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host_raw);
    let port = url
        .port_or_known_default()
        .ok_or_else(|| ResourceError::InvalidInput("下载 URL 端口无效".into()))?;

    let addrs: Vec<std::net::SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![std::net::SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| ResourceError::Io(format!("域名解析失败 ({host}): {e}")))?
            .collect()
    };
    if addrs.is_empty() {
        return Err(ResourceError::Io(format!("域名未解析到可用地址: {host}")));
    }
    for addr in &addrs {
        if is_blocked_ip(addr.ip(), allow_loopback) {
            return Err(ResourceError::InvalidInput(format!(
                "下载目标解析到受保护地址，已阻止请求: {}",
                addr.ip()
            )));
        }
    }
    Ok(addrs)
}

fn sha256_file_hex(path: &Path) -> Result<(String, u64), ResourceError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((hex::encode(hasher.finalize()), total))
}

fn content_range_matches_start(header_val: &str, expected_start: u64) -> Option<Option<u64>> {
    // Format: "bytes <start>-<end>/<total|*>"
    let rest = header_val.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    let end: u64 = end_s.trim().parse().ok()?;
    if start != expected_start || end < start {
        return None;
    }
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some(total)
}

fn part_file_path(root: &Path, id: &str, version: &str) -> PathBuf {
    root.join("staging")
        .join("downloads")
        .join(format!("{id}-{version}.part"))
}

/// Shared staging -> trial-load -> atomic `active`/`previous` pointer commit.
/// Expects `staging_dir` to already contain the unpacked payload files and `manifest.json`.
fn finalize_staged_install<F>(
    store: &Store,
    manifest: &ResourceManifest,
    id: &str,
    version: &str,
    actual_size: u64,
    signature_verified: bool,
    staging_dir: &Path,
    trial_loader: F,
) -> Result<InstallOutcome, ResourceError>
where
    F: FnOnce(&Path, &ResourceManifest) -> Result<(), String>,
{
    if let Err(reason) = trial_loader(staging_dir, manifest) {
        let _ = std::fs::remove_dir_all(staging_dir);
        return Err(ResourceError::TrialLoadFailed {
            id: id.to_string(),
            version: version.to_string(),
            reason,
        });
    }

    let root = resources_root(store);
    let installed_dir = root.join("installed").join(id).join(version);
    if let Some(parent) = installed_dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let backup_existing = root.join("staging").join(format!(".bak-{id}-{version}"));
    let _ = std::fs::remove_dir_all(&backup_existing);
    let had_existing = installed_dir.exists();
    if had_existing {
        std::fs::rename(&installed_dir, &backup_existing)?;
    }
    if let Err(e) = std::fs::rename(staging_dir, &installed_dir) {
        if had_existing {
            let _ = std::fs::rename(&backup_existing, &installed_dir);
        }
        let _ = std::fs::remove_dir_all(staging_dir);
        return Err(ResourceError::Io(e.to_string()));
    }

    let model_sig = if manifest.model_signature.trim().is_empty() {
        format!("{}:{}@{}", manifest.kind.trim(), id, version)
    } else {
        manifest.model_signature.trim().to_string()
    };
    let manifest_json = serde_json::to_string(manifest)
        .map_err(|e| ResourceError::InvalidInput(e.to_string()))?;
    let install_path_str = installed_dir.to_string_lossy().to_string();
    let now = to_iso(Utc::now());
    let size_bytes = actual_size.max(manifest.size_bytes);

    let db_res = store.with_conn_mut(|conn| {
        ensure_resources_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let prev_active: Option<String> = tx
            .query_row(
                "SELECT active_version FROM resource_pointers WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        let prev_model_sig: Option<String> = if let Some(ref pv) = prev_active {
            tx.query_row(
                "SELECT model_signature FROM resource_packs WHERE id = ?1 AND version = ?2",
                params![id, pv],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };

        let new_previous = match prev_active.as_deref() {
            Some(pv) if pv != version => Some(pv.to_string()),
            _ => None,
        };

        if let Some(ref pv) = new_previous {
            tx.execute(
                "UPDATE resource_packs SET status = 'previous' WHERE id = ?1 AND version = ?2",
                params![id, pv],
            )?;
            tx.execute(
                "UPDATE resource_packs SET status = 'installed'
                 WHERE id = ?1 AND version != ?2 AND version != ?3 AND status IN ('active', 'previous')",
                params![id, version, pv],
            )?;
        }

        tx.execute(
            "INSERT INTO resource_packs(
                id, version, kind, engine, platform, arch, sha256, size_bytes,
                key_id, signature, install_path, manifest_json, model_signature,
                status, installed_at, last_error
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'active', ?14, NULL)
            ON CONFLICT(id, version) DO UPDATE SET
                kind = excluded.kind,
                engine = excluded.engine,
                platform = excluded.platform,
                arch = excluded.arch,
                sha256 = excluded.sha256,
                size_bytes = excluded.size_bytes,
                key_id = excluded.key_id,
                signature = excluded.signature,
                install_path = excluded.install_path,
                manifest_json = excluded.manifest_json,
                model_signature = excluded.model_signature,
                status = 'active',
                installed_at = excluded.installed_at,
                last_error = NULL",
            params![
                id,
                version,
                manifest.kind.trim(),
                manifest.engine.trim(),
                manifest.platform.trim(),
                manifest.arch.trim(),
                manifest.sha256.trim().to_ascii_lowercase(),
                size_bytes as i64,
                manifest.key_id.trim(),
                manifest.signature.trim(),
                install_path_str,
                manifest_json,
                model_sig,
                now,
            ],
        )?;

        tx.execute(
            "INSERT INTO resource_pointers(id, active_version, previous_version, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
                active_version = excluded.active_version,
                previous_version = COALESCE(excluded.previous_version, resource_pointers.previous_version),
                updated_at = excluded.updated_at",
            params![id, version, new_previous, now],
        )?;

        tx.commit()?;
        Ok((new_previous, prev_model_sig))
    });

    let (previous_version, prev_model_sig) = match db_res {
        Ok(res) => {
            let _ = std::fs::remove_dir_all(&backup_existing);
            res
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&installed_dir);
            if had_existing {
                let _ = std::fs::rename(&backup_existing, &installed_dir);
            }
            return Err(err.into());
        }
    };

    // Never mix old & new semantic vectors when switching semantic model/version.
    let mut cleared_stale_vectors = 0usize;
    if matches!(manifest.kind.trim(), "semantic" | "embedding")
        && prev_model_sig.as_deref() != Some(model_sig.as_str())
    {
        cleared_stale_vectors = clear_all_vectors(store).unwrap_or(0);
    }

    Ok(InstallOutcome {
        ok: true,
        id: id.to_string(),
        version: version.to_string(),
        kind: manifest.kind.trim().to_string(),
        active_version: Some(version.to_string()),
        previous_version,
        install_path: install_path_str,
        signature_verified,
        cleared_stale_vectors,
        model_signature: model_sig,
    })
}

/// Real HTTP/HTTPS streaming download into a `.part` staging file with:
/// - Strict URL + SSRF + redirect validation
/// - Disk-space precheck and `max_bytes` cap
/// - `Range` resume on `206 Partial Content`, safe restart on `200 OK`, `.part` reset on `416`
/// - Streaming SHA-256 verification and Ed25519 signature verification before activation
/// - Atomic `active`/`previous` swap preserving previous working version on any failure
pub async fn download_and_install_resource_pack<F>(
    store: &Store,
    manifest: &ResourceManifest,
    raw_url: &str,
    opts: &DownloadOptions,
    trial_loader: F,
) -> Result<DownloadOutcome, ResourceError>
where
    F: FnOnce(&Path, &ResourceManifest) -> Result<(), String>,
{
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }
    if opts.max_bytes == 0 {
        return Err(ResourceError::InvalidInput("max_bytes 必须大于 0".into()));
    }
    if manifest.size_bytes > opts.max_bytes {
        return Err(ResourceError::InvalidInput(format!(
            "资源大小 {} 字节超过下载上限 {} 字节",
            manifest.size_bytes, opts.max_bytes
        )));
    }

    // Pre-flight check before touching network: tokens, platform/arch/engine, SHA syntax,
    // Ed25519 signature, and disk space.
    let mut pre_opts = opts.check_opts.clone();
    pre_opts.actual_sha256 = None;
    let pre_check = check_manifest(store, manifest, &pre_opts);
    if !pre_check.accepted {
        return Err(ResourceError::Rejected(pre_check));
    }

    let id = validate_safe_token(&manifest.id, "id")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let version = validate_safe_token(&manifest.version, "version")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let entry_rel = validate_safe_rel_path(&manifest.entry_file, "entry_file")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;

    let initial_url = validate_download_url(raw_url, opts.allow_loopback)?;
    let dl_lock = acquire_download_lock_handle(&id, &version);
    let _dl_guard = dl_lock.lock().await;

    let root = resources_root(store);
    let part_path = part_file_path(&root, &id, &version);
    if let Some(parent) = part_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let needed = manifest
        .min_free_bytes
        .unwrap_or_else(|| manifest.size_bytes.saturating_add(DEFAULT_FREE_SPACE_MARGIN_BYTES));
    let avail = opts
        .check_opts
        .available_bytes
        .or_else(|| available_disk_bytes(&part_path));
    if let Some(free) = avail {
        if free < needed {
            return Err(ResourceError::InsufficientSpace(format!(
                "磁盘可用空间不足: 需要 {needed} 字节，可用 {free} 字节"
            )));
        }
    }

    let mut existing_len = std::fs::metadata(&part_path)
        .map(|m| if m.is_file() { m.len() } else { 0 })
        .unwrap_or(0);
    if existing_len > opts.max_bytes
        || (manifest.size_bytes > 0 && existing_len > manifest.size_bytes)
    {
        let _ = std::fs::remove_file(&part_path);
        existing_len = 0;
    }

    let mut resumed_from_bytes = existing_len;
    let mut downloaded_bytes = 0u64;
    let mut fallback_reset = false;

    // If `.part` is already complete, skip Range request (avoids spurious HTTP 416 deletion)
    // and proceed directly to SHA-256 verification.
    let skip_network = manifest.size_bytes > 0 && existing_len == manifest.size_bytes;

    if !skip_network {
        let read_timeout = std::time::Duration::from_secs(opts.timeout_secs.max(DEFAULT_READ_TIMEOUT_SECS));
        let connect_timeout = std::time::Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS);
        let mut cur_url = initial_url;
        let mut resp_opt = None;

        for hop in 0..=MAX_DOWNLOAD_REDIRECTS {
            let addrs = resolve_and_guard_url(&cur_url, opts.allow_loopback).await?;
            let mut builder = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(connect_timeout)
                .read_timeout(read_timeout);
            if let Some(host_raw) = cur_url.host_str() {
                let host = host_raw
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(host_raw);
                if host.parse::<IpAddr>().is_err() {
                    builder = builder.resolve_to_addrs(host, &addrs);
                }
            }
            let client = builder
                .build()
                .map_err(|e| ResourceError::Io(format!("创建 HTTP 客户端失败: {e}")))?;

            let mut req = client.get(cur_url.clone());
            if existing_len > 0 {
                req = req.header(reqwest::header::RANGE, format!("bytes={existing_len}-"));
            }
            let resp = req
                .send()
                .await
                .map_err(|e| ResourceError::Io(format!("下载请求失败: {e}")))?;

            let status = resp.status();
            if status.is_redirection() {
                if hop == MAX_DOWNLOAD_REDIRECTS {
                    return Err(ResourceError::InvalidInput("下载重定向次数超过上限".into()));
                }
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| ResourceError::InvalidInput("重定向响应缺少 Location".into()))?;
                let next_url = cur_url
                    .join(loc)
                    .map_err(|e| ResourceError::InvalidInput(format!("重定向 URL 无效: {e}")))?;
                cur_url = validate_download_url(next_url.as_str(), opts.allow_loopback)?;
                continue;
            }
            resp_opt = Some(resp);
            break;
        }

        let mut resp = resp_opt
            .ok_or_else(|| ResourceError::Io("未收到有效下载响应".into()))?;
        let status = resp.status();
        resumed_from_bytes = 0;
        let mut file = match status {
            reqwest::StatusCode::PARTIAL_CONTENT => {
                if existing_len == 0 {
                    return Err(ResourceError::Io(
                        "服务端在未请求 Range 时返回 206 Partial Content".into(),
                    ));
                }
                let content_range = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let Some(maybe_total) = content_range_matches_start(content_range, existing_len) else {
                    let _ = std::fs::remove_file(&part_path);
                    return Err(ResourceError::InvalidInput(format!(
                        "服务端 Content-Range 与续传偏移 {existing_len} 不匹配: {content_range}"
                    )));
                };
                if let Some(total) = maybe_total {
                    if total > opts.max_bytes {
                        let _ = std::fs::remove_file(&part_path);
                        return Err(ResourceError::InvalidInput(format!(
                            "资源总大小 {total} 字节超过下载上限 {} 字节",
                            opts.max_bytes
                        )));
                    }
                }
                resumed_from_bytes = existing_len;
                tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&part_path)
                    .await
                    .map_err(|e| ResourceError::Io(format!("打开 .part 续传文件失败: {e}")))?
            }
            reqwest::StatusCode::OK => {
                if existing_len > 0 {
                    fallback_reset = true;
                }
                tokio::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&part_path)
                    .await
                    .map_err(|e| ResourceError::Io(format!("创建 .part 暂存文件失败: {e}")))?
            }
            reqwest::StatusCode::RANGE_NOT_SATISFIABLE => {
                let _ = std::fs::remove_file(&part_path);
                return Err(ResourceError::InvalidInput(
                    "服务端返回 416 Range Not Satisfiable，已重置 .part 暂存文件，请重新下载".into(),
                ));
            }
            other => {
                return Err(ResourceError::Io(format!(
                    "资源下载失败，HTTP 状态码: {other}"
                )));
            }
        };

        if let Some(cl) = resp.content_length() {
            let projected = resumed_from_bytes.saturating_add(cl);
            if projected > opts.max_bytes {
                drop(file);
                if resumed_from_bytes == 0 {
                    let _ = std::fs::remove_file(&part_path);
                }
                return Err(ResourceError::InvalidInput(format!(
                    "响应长度超出下载上限: 预计 {projected} 字节，上限 {} 字节",
                    opts.max_bytes
                )));
            }
            if let Some(free) = opts
                .check_opts
                .available_bytes
                .or_else(|| available_disk_bytes(&part_path))
            {
                if free < cl.saturating_add(DEFAULT_FREE_SPACE_MARGIN_BYTES) {
                    return Err(ResourceError::InsufficientSpace(format!(
                        "磁盘可用空间不足以写入剩余 {cl} 字节，可用 {free} 字节"
                    )));
                }
            }
        }

        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    downloaded_bytes = downloaded_bytes.saturating_add(chunk.len() as u64);
                    let total_so_far = resumed_from_bytes.saturating_add(downloaded_bytes);
                    if total_so_far > opts.max_bytes {
                        drop(file);
                        let _ = std::fs::remove_file(&part_path);
                        return Err(ResourceError::InvalidInput(format!(
                            "下载内容超过上限 {} 字节，已中止并清理 .part",
                            opts.max_bytes
                        )));
                    }
                    if let Err(e) = file.write_all(&chunk).await {
                        drop(file);
                        return Err(ResourceError::Io(format!("写入 .part 文件失败: {e}")));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    // Keep `.part` intact on transient network failure so retry can resume with Range/206.
                    let _ = file.flush().await;
                    drop(file);
                    return Err(ResourceError::Io(format!("流式下载中断，已保留 .part 以便续传: {e}")));
                }
            }
        }
        file.flush()
            .await
            .map_err(|e| ResourceError::Io(format!("刷新 .part 文件失败: {e}")))?;
        file.sync_all()
            .await
            .map_err(|e| ResourceError::Io(format!("同步 .part 文件失败: {e}")))?;
        drop(file);
    }

    let (actual_sha256, total_bytes) = sha256_file_hex(&part_path)?;
    let mut final_opts = opts.check_opts.clone();
    final_opts.actual_sha256 = Some(actual_sha256.clone());
    let final_check = check_manifest(store, manifest, &final_opts);
    if !final_check.accepted {
        let _ = std::fs::remove_file(&part_path);
        return Err(ResourceError::Rejected(final_check));
    }

    let staging_dir = root.join("staging").join(&id).join(&version);
    let _ = std::fs::remove_dir_all(&staging_dir);
    std::fs::create_dir_all(&staging_dir)?;

    let target = staging_dir.join(&entry_rel);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Err(e) = std::fs::rename(&part_path, &target) {
        if let Err(copy_err) = std::fs::copy(&part_path, &target) {
            let _ = std::fs::remove_dir_all(&staging_dir);
            return Err(ResourceError::Io(format!(
                "移动下载文件至暂存目录失败: {e}; copy: {copy_err}"
            )));
        }
        let _ = std::fs::remove_file(&part_path);
    }
    // Safely unpack multi-file archives (.tar.gz / .tar.bz2 / .tar / .zip) inside staging.
    if is_archive_filename(&raw_url) || is_archive_filename(&manifest.entry_file) {
        let archive_hint = if is_archive_filename(&manifest.entry_file) {
            manifest.entry_file.as_str()
        } else {
            raw_url
        };
        if let Err(e) = extract_archive_safely(&target, archive_hint, &staging_dir) {
            let _ = std::fs::remove_dir_all(&staging_dir);
            return Err(e);
        }
        let _ = std::fs::remove_file(&target);
    }
    let manifest_json = serde_json::to_string_pretty(manifest)
        .map_err(|e| ResourceError::InvalidInput(e.to_string()))?;
    if let Err(e) = std::fs::write(staging_dir.join("manifest.json"), manifest_json) {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(ResourceError::Io(e.to_string()));
    }

    let installed = finalize_staged_install(
        store,
        manifest,
        &id,
        &version,
        total_bytes,
        final_check.signature_verified,
        &staging_dir,
        trial_loader,
    )?;

    Ok(DownloadOutcome {
        ok: true,
        id: installed.id,
        version: installed.version,
        kind: installed.kind,
        url: raw_url.trim().to_string(),
        resumed_from_bytes,
        downloaded_bytes,
        total_bytes,
        fallback_reset,
        sha256: actual_sha256,
        active_version: installed.active_version,
        previous_version: installed.previous_version,
        install_path: installed.install_path,
        signature_verified: installed.signature_verified,
        cleared_stale_vectors: installed.cleared_stale_vectors,
        model_signature: installed.model_signature,
    })
}

/// Staged install -> Ed25519 signature + digest + compat + disk check -> trial load ->
/// atomic `active`/`previous` pointer switch. On ANY failure, staging is discarded and
/// previous active version stays completely untouched.
pub fn install_resource_pack<F>(
    store: &Store,
    manifest: &ResourceManifest,
    source: ResourceSource<'_>,
    opts: &CheckOptions,
    trial_loader: F,
) -> Result<InstallOutcome, ResourceError>
where
    F: FnOnce(&Path, &ResourceManifest) -> Result<(), String>,
{
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }

    let (actual_sha256, actual_size) = match source {
        ResourceSource::SingleFile(bytes) => (sha256_hex(bytes), bytes.len() as u64),
        ResourceSource::LocalDir(dir) => {
            if !dir.is_dir() {
                return Err(ResourceError::InvalidInput(format!(
                    "本地模型目录不存在: {}",
                    dir.display()
                )));
            }
            directory_sha256(dir)?
        }
    };

    let mut check_opts = opts.clone();
    check_opts.actual_sha256 = Some(actual_sha256);
    let check = check_manifest(store, manifest, &check_opts);
    if !check.accepted {
        return Err(ResourceError::Rejected(check));
    }

    let id = validate_safe_token(&manifest.id, "id")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let version = validate_safe_token(&manifest.version, "version")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let entry_rel = validate_safe_rel_path(&manifest.entry_file, "entry_file")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;

    let root = resources_root(store);
    let staging_dir = root.join("staging").join(&id).join(&version);

    // Clean any leftover staging directory first.
    let _ = std::fs::remove_dir_all(&staging_dir);
    std::fs::create_dir_all(&staging_dir)?;

    let stage_result = (|| -> Result<(), ResourceError> {
        match source {
            ResourceSource::SingleFile(bytes) => {
                let target = staging_dir.join(&entry_rel);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, bytes)?;
            }
            ResourceSource::LocalDir(dir) => {
                copy_dir_safe(dir, &staging_dir)?;
            }
        }
        let manifest_json = serde_json::to_string_pretty(manifest)
            .map_err(|e| ResourceError::InvalidInput(e.to_string()))?;
        std::fs::write(staging_dir.join("manifest.json"), manifest_json)?;
        Ok(())
    })();

    if let Err(err) = stage_result {
        let _ = std::fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    finalize_staged_install(
        store,
        manifest,
        &id,
        &version,
        actual_size,
        check.signature_verified,
        &staging_dir,
        trial_loader,
    )
}

/// Atomically swap `active_version` and `previous_version` for a resource ID.
pub fn rollback_resource(store: &Store, id: &str) -> Result<RollbackOutcome, ResourceError> {
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }
    let clean_id = validate_safe_token(id, "id")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let now = to_iso(Utc::now());

    let (new_active, new_prev, kind, changed_sig) = store.with_conn_mut(|conn| {
        ensure_resources_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ptr = tx
            .query_row(
                "SELECT active_version, previous_version FROM resource_pointers WHERE id = ?1",
                params![clean_id],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        let Some((cur_active, cur_prev)) = ptr else {
            return Err(StoreError::InvalidKind("resource:not_found".into()));
        };
        let Some(target) = cur_prev.filter(|s| !s.is_empty()) else {
            return Err(StoreError::InvalidKind("resource:no_previous".into()));
        };
        let pack_row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT install_path, kind, model_signature FROM resource_packs WHERE id = ?1 AND version = ?2",
                params![clean_id, target],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((install_path, kind, target_sig)) = pack_row else {
            return Err(StoreError::InvalidKind("resource:no_previous".into()));
        };
        if !Path::new(&install_path).is_dir() {
            return Err(StoreError::InvalidKind("resource:missing_files".into()));
        }
        let prev_sig: Option<String> = if let Some(ref ca) = cur_active {
            tx.query_row(
                "SELECT model_signature FROM resource_packs WHERE id = ?1 AND version = ?2",
                params![clean_id, ca],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };

        tx.execute(
            "UPDATE resource_packs SET status = 'active' WHERE id = ?1 AND version = ?2",
            params![clean_id, target],
        )?;
        if let Some(ref ca) = cur_active {
            if ca != &target {
                tx.execute(
                    "UPDATE resource_packs SET status = 'previous' WHERE id = ?1 AND version = ?2",
                    params![clean_id, ca],
                )?;
            }
        }
        tx.execute(
            "UPDATE resource_pointers
             SET active_version = ?1, previous_version = ?2, updated_at = ?3
             WHERE id = ?4",
            params![target, cur_active, now, clean_id],
        )?;
        tx.commit()?;
        Ok((target, cur_active, kind, prev_sig.as_deref() != Some(target_sig.as_str())))
    }).map_err(|e| match e {
        StoreError::InvalidKind(ref tag) if tag == "resource:not_found" => {
            ResourceError::NotFound(format!("未找到资源 {clean_id}"))
        }
        StoreError::InvalidKind(ref tag) if tag == "resource:no_previous" => {
            ResourceError::NotFound(format!("资源 {clean_id} 没有可回退的上一版本"))
        }
        StoreError::InvalidKind(ref tag) if tag == "resource:missing_files" => {
            ResourceError::NotFound(format!("资源 {clean_id} 的上一版本文件缺失"))
        }
        other => other.into(),
    })?;

    let mut cleared_stale_vectors = 0usize;
    if matches!(kind.as_str(), "semantic" | "embedding") && changed_sig {
        cleared_stale_vectors = clear_all_vectors(store).unwrap_or(0);
    }

    Ok(RollbackOutcome {
        ok: true,
        id: clean_id,
        active_version: new_active,
        previous_version: new_prev,
        cleared_stale_vectors,
    })
}

pub fn add_resource_ref(
    store: &Store,
    resource_id: &str,
    version: &str,
    consumer_id: &str,
) -> Result<(), ResourceError> {
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }
    let now = to_iso(Utc::now());
    store
        .with_conn(|conn| {
            ensure_resources_schema(conn)?;
            conn.execute(
                "INSERT OR IGNORE INTO resource_refs(resource_id, version, consumer_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![resource_id.trim(), version.trim(), consumer_id.trim(), now],
            )?;
            Ok(())
        })
        .map_err(Into::into)
}

pub fn remove_resource_ref(
    store: &Store,
    resource_id: &str,
    version: &str,
    consumer_id: &str,
) -> Result<bool, ResourceError> {
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }
    store
        .with_conn(|conn| {
            ensure_resources_schema(conn)?;
            let changed = conn.execute(
                "DELETE FROM resource_refs
                 WHERE resource_id = ?1 AND version = ?2 AND consumer_id = ?3",
                params![resource_id.trim(), version.trim(), consumer_id.trim()],
            )?;
            Ok(changed > 0)
        })
        .map_err(Into::into)
}

/// Delete a non-active, unreferenced resource version.
/// NEVER deletes user memories, segments, recordings, transcripts, or todos.
pub fn delete_resource_version(
    store: &Store,
    id: &str,
    version: &str,
) -> Result<DeleteOutcome, ResourceError> {
    if store.read_only {
        return Err(ResourceError::ReadOnly);
    }
    let clean_id = validate_safe_token(id, "id")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;
    let clean_ver = validate_safe_token(version, "version")
        .map_err(|r| ResourceError::InvalidInput(r.message))?;

    let (install_path, recorded_size) = store
        .with_conn_mut(|conn| {
            ensure_resources_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row: Option<(String, i64)> = tx
                .query_row(
                    "SELECT install_path, size_bytes FROM resource_packs WHERE id = ?1 AND version = ?2",
                    params![clean_id, clean_ver],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((install_path, size_bytes)) = row else {
                return Err(StoreError::InvalidKind("resource:not_found".into()));
            };

            let active: Option<String> = tx
                .query_row(
                    "SELECT active_version FROM resource_pointers WHERE id = ?1",
                    params![clean_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            if active.as_deref() == Some(clean_ver.as_str()) {
                return Err(StoreError::InvalidKind("resource:active".into()));
            }

            let ref_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM resource_refs WHERE resource_id = ?1 AND version = ?2",
                params![clean_id, clean_ver],
                |r| r.get(0),
            )?;
            if ref_count > 0 {
                return Err(StoreError::InvalidKind(format!("resource:refs:{ref_count}")));
            }

            tx.execute(
                "DELETE FROM resource_packs WHERE id = ?1 AND version = ?2",
                params![clean_id, clean_ver],
            )?;
            tx.execute(
                "UPDATE resource_pointers SET previous_version = NULL
                 WHERE id = ?1 AND previous_version = ?2",
                params![clean_id, clean_ver],
            )?;
            tx.commit()?;
            Ok((install_path, size_bytes.max(0) as u64))
        })
        .map_err(|e| match e {
            StoreError::InvalidKind(ref tag) if tag == "resource:not_found" => {
                ResourceError::NotFound(format!("未找到资源 {clean_id}@{clean_ver}"))
            }
            StoreError::InvalidKind(ref tag) if tag == "resource:active" => {
                ResourceError::InUse(format!("资源 {clean_id}@{clean_ver} 正在使用中，请先回退或停用"))
            }
            StoreError::InvalidKind(ref tag) if tag.starts_with("resource:refs:") => {
                let n = tag.strip_prefix("resource:refs:").unwrap_or("1");
                ResourceError::InUse(format!("资源 {clean_id}@{clean_ver} 仍被 {n} 个组件引用，拒绝删除"))
            }
            other => other.into(),
        })?;

    // Strict canonical containment guard before removing directory on disk.
    let installed_base = resources_root(store).join("installed");
    let target = PathBuf::from(&install_path);
    let mut freed_bytes = recorded_size;
    if target.exists() {
        if let (Ok(base_canon), Ok(target_canon)) =
            (installed_base.canonicalize(), target.canonicalize())
        {
            if target_canon.starts_with(&base_canon) && target_canon != base_canon {
                freed_bytes = dir_size_bytes(&target_canon).max(recorded_size);
                let _ = std::fs::remove_dir_all(&target_canon);
            }
        }
    }

    Ok(DeleteOutcome {
        ok: true,
        id: clean_id,
        version: clean_ver,
        freed_bytes,
        preserves: vec![
            "memories".to_string(),
            "segments".to_string(),
            "audio".to_string(),
            "recording_receipts".to_string(),
            "agent_materials".to_string(),
            "todos".to_string(),
        ],
    })
}

/// Discover already-present compatible local models on the execution host
/// so they can be reused without re-downloading.
pub fn discover_local_models(store: &Store) -> Vec<DiscoveredLocalModel> {
    let mut out = Vec::new();
    let data_dir = store.db_path.parent().unwrap_or_else(|| Path::new("."));

    if let Some(asr) = discover_asr_model(None, Some(data_dir)) {
        let dir = asr.dir();
        out.push(DiscoveredLocalModel {
            id: format!("asr.{}", asr.name()),
            kind: "asr".to_string(),
            path: dir.to_string_lossy().to_string(),
            size_bytes: asr.asset_bytes(),
            engine: "sherpa-onnx".to_string(),
            reusable: true,
            source: "host_discovered".to_string(),
        });
    }

    let models_dir = data_dir.join("models");
    if models_dir.is_dir() {
        for kind_dir in ["semantic", "embedding", "vad", "voiceprint"] {
            let p = models_dir.join(kind_dir);
            if p.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&p) {
                    for entry in rd.flatten() {
                        let ep = entry.path();
                        let name = entry.file_name().to_string_lossy().to_string();
                        if !name.starts_with('.') && (ep.is_dir() || ep.is_file()) {
                            let sz = if ep.is_dir() {
                                dir_size_bytes(&ep)
                            } else {
                                ep.metadata().map(|m| m.len()).unwrap_or(0)
                            };
                            out.push(DiscoveredLocalModel {
                                id: format!("{kind_dir}.{name}"),
                                kind: kind_dir.to_string(),
                                path: ep.to_string_lossy().to_string(),
                                size_bytes: sz,
                                engine: if kind_dir == "semantic" || kind_dir == "embedding" {
                                    "semantic-local".to_string()
                                } else {
                                    "sherpa-onnx".to_string()
                                },
                                reusable: true,
                                source: "data_dir".to_string(),
                            });
                        }
                    }
                }
            }
        }
    }

    out
}

pub fn list_resources(store: &Store) -> Result<ResourcesReport, ResourceError> {
    let trusted_key_ids: Vec<String> = load_trusted_keys(store).into_keys().collect();
    let (packs, pointers, refs) = store.with_conn(|conn| {
        ensure_resources_schema(conn)?;
        let mut p_stmt = conn.prepare(
            "SELECT id, version, kind, engine, platform, arch, sha256, size_bytes,
                    key_id, install_path, model_signature, status, installed_at, last_error
             FROM resource_packs
             ORDER BY id ASC, installed_at DESC",
        )?;
        let packs = p_stmt
            .query_map([], |r| {
                Ok(ResourcePackRecord {
                    id: r.get(0)?,
                    version: r.get(1)?,
                    kind: r.get(2)?,
                    engine: r.get(3)?,
                    platform: r.get(4)?,
                    arch: r.get(5)?,
                    sha256: r.get(6)?,
                    size_bytes: r.get::<_, i64>(7)?.max(0) as u64,
                    key_id: r.get(8)?,
                    install_path: r.get(9)?,
                    model_signature: r.get(10)?,
                    status: r.get(11)?,
                    installed_at: r.get(12)?,
                    last_error: r.get(13)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut ptr_stmt = conn.prepare(
            "SELECT id, active_version, previous_version, updated_at
             FROM resource_pointers
             ORDER BY id ASC",
        )?;
        let pointers = ptr_stmt
            .query_map([], |r| {
                Ok(ResourcePointerRecord {
                    id: r.get(0)?,
                    active_version: r.get(1)?,
                    previous_version: r.get(2)?,
                    updated_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut r_stmt = conn.prepare(
            "SELECT resource_id, version, consumer_id, created_at
             FROM resource_refs
             ORDER BY resource_id ASC, version ASC, consumer_id ASC",
        )?;
        let refs = r_stmt
            .query_map([], |r| {
                Ok(ResourceRefRecord {
                    resource_id: r.get(0)?,
                    version: r.get(1)?,
                    consumer_id: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok((packs, pointers, refs))
    })?;

    Ok(ResourcesReport {
        platform: current_platform().to_string(),
        arch: current_arch().to_string(),
        resources_dir: resources_root(store).to_string_lossy().to_string(),
        trusted_key_ids,
        packs,
        pointers,
        refs,
        discovered_local: discover_local_models(store),
    })
}

/// Check whether an active resource pack of the given `kind` exists on disk.
pub fn has_active_resource_of_kind(store: &Store, kind: &str) -> bool {
    store
        .with_conn(|conn| {
            ensure_resources_schema(conn)?;
            let found: Option<String> = conn
                .query_row(
                    "SELECT rp.install_path
                     FROM resource_pointers p
                     JOIN resource_packs rp ON rp.id = p.id AND rp.version = p.active_version
                     WHERE rp.kind = ?1
                     LIMIT 1",
                    params![kind],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(found.is_some_and(|p| Path::new(&p).is_dir()))
        })
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Safe archive validation & extraction (zip-slip / symlink / hardlink guards)
// ---------------------------------------------------------------------------

pub fn is_archive_filename(name_or_url: &str) -> bool {
    let clean = name_or_url
        .split('?')
        .next()
        .unwrap_or(name_or_url)
        .split('#')
        .next()
        .unwrap_or(name_or_url)
        .to_ascii_lowercase();
    clean.ends_with(".tar.gz")
        || clean.ends_with(".tgz")
        || clean.ends_with(".tar.bz2")
        || clean.ends_with(".tbz2")
        || clean.ends_with(".tar")
        || clean.ends_with(".zip")
}

/// Strictly validate an archive entry path against traversal, absolute paths,
/// Windows drive letters, backslashes, and NUL bytes.
pub fn validate_archive_entry_path(raw: &str) -> Result<PathBuf, ResourceError> {
    if raw.is_empty() || raw.contains('\0') || raw.contains('\\') {
        return Err(ResourceError::InvalidInput(format!(
            "归档包含非法路径字符: {raw}"
        )));
    }
    if raw.starts_with('/') {
        return Err(ResourceError::InvalidInput(format!(
            "归档禁止包含绝对路径: {raw}"
        )));
    }
    // Reject Windows drive-letter prefixes like `C:...`.
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ResourceError::InvalidInput(format!(
            "归档禁止包含盘符路径: {raw}"
        )));
    }
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(p) => clean.push(p),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ResourceError::InvalidInput(format!(
                    "归档包含路径穿越 (zip-slip): {raw}"
                )));
            }
        }
    }
    Ok(clean)
}

/// Inspect a ZIP file's central directory & local headers in pure Rust.
/// Rejects path traversal, absolute paths, backslashes, and symlink entries (`0o120000`).
pub fn validate_zip_archive_bytes(data: &[u8]) -> Result<Vec<String>, ResourceError> {
    // Locate End of Central Directory (EOCD) signature `PK\x05\x06`.
    let min_eocd = 22usize;
    if data.len() < min_eocd {
        return Err(ResourceError::InvalidInput("ZIP 文件过短或损坏".into()));
    }
    let search_start = data.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (search_start..=data.len() - min_eocd).rev() {
        if &data[i..i + 4] == b"PK\x05\x06" {
            eocd_pos = Some(i);
            break;
        }
    }
    let Some(eocd) = eocd_pos else {
        return Err(ResourceError::InvalidInput("ZIP 缺少中央目录尾标".into()));
    };
    let cd_entries = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
    let cd_offset =
        u32::from_le_bytes([data[eocd + 16], data[eocd + 17], data[eocd + 18], data[eocd + 19]])
            as usize;
    let mut cursor = cd_offset;
    let mut names = Vec::with_capacity(cd_entries);
    for _ in 0..cd_entries {
        if cursor + 46 > data.len() || &data[cursor..cursor + 4] != b"PK\x01\x02" {
            return Err(ResourceError::InvalidInput("ZIP 中央目录记录损坏".into()));
        }
        let version_made_by = u16::from_le_bytes([data[cursor + 4], data[cursor + 5]]);
        let name_len = u16::from_le_bytes([data[cursor + 28], data[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[cursor + 30], data[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[cursor + 32], data[cursor + 33]]) as usize;
        let ext_attr = u32::from_le_bytes([
            data[cursor + 38],
            data[cursor + 39],
            data[cursor + 40],
            data[cursor + 41],
        ]);
        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        if name_end > data.len() {
            return Err(ResourceError::InvalidInput("ZIP 文件名越界".into()));
        }
        let name = std::str::from_utf8(&data[name_start..name_end])
            .map_err(|_| ResourceError::InvalidInput("ZIP 条目名不是有效 UTF-8".into()))?;
        validate_archive_entry_path(name)?;
        // Unix creator OS (3) encodes POSIX mode in upper 16 bits of external attributes.
        let creator_os = (version_made_by >> 8) as u8;
        if creator_os == 3 {
            let mode = (ext_attr >> 16) as u32;
            let file_type = mode & 0o170000;
            if file_type == 0o120000 {
                return Err(ResourceError::InvalidInput(format!(
                    "ZIP 禁止包含符号链接: {name}"
                )));
            }
            if matches!(file_type, 0o020000 | 0o060000 | 0o010000 | 0o140000) {
                return Err(ResourceError::InvalidInput(format!(
                    "ZIP 禁止包含特殊设备文件: {name}"
                )));
            }
        }
        names.push(name.to_string());
        cursor = name_end + extra_len + comment_len;
    }
    Ok(names)
}

/// Inspect raw POSIX tar header blocks for unsafe entries (traversal, symlinks, hardlinks, devices).
pub fn validate_tar_header_bytes(tar_bytes: &[u8]) -> Result<Vec<String>, ResourceError> {
    let mut offset = 0usize;
    let mut names = Vec::new();
    while offset + 512 <= tar_bytes.len() {
        let hdr = &tar_bytes[offset..offset + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let raw_name = hdr[..100]
            .split(|&b| b == 0)
            .next()
            .unwrap_or(&[]);
        let name = std::str::from_utf8(raw_name)
            .map_err(|_| ResourceError::InvalidInput("TAR 条目名不是有效 UTF-8".into()))?;
        let prefix_raw = hdr[345..500]
            .split(|&b| b == 0)
            .next()
            .unwrap_or(&[]);
        let prefix = std::str::from_utf8(prefix_raw).unwrap_or("");
        let full_name = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        let typeflag = hdr[156];
        match typeflag {
            b'2' => {
                return Err(ResourceError::InvalidInput(format!(
                    "TAR 禁止包含符号链接: {full_name}"
                )));
            }
            b'1' => {
                return Err(ResourceError::InvalidInput(format!(
                    "TAR 禁止包含硬链接: {full_name}"
                )));
            }
            b'3' | b'4' | b'6' => {
                return Err(ResourceError::InvalidInput(format!(
                    "TAR 禁止包含特殊设备文件: {full_name}"
                )));
            }
            _ => {}
        }
        if !full_name.is_empty() && typeflag != b'x' && typeflag != b'g' && typeflag != b'L' {
            validate_archive_entry_path(&full_name)?;
            names.push(full_name);
        }
        let size_str = std::str::from_utf8(&hdr[124..136])
            .unwrap_or("")
            .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
        let size = if size_str.is_empty() {
            0usize
        } else {
            usize::from_str_radix(size_str, 8)
                .map_err(|_| ResourceError::InvalidInput("TAR 条目大小字段损坏".into()))?
        };
        let blocks = (size + 511) / 512;
        offset = offset.saturating_add(512 + blocks.saturating_mul(512));
    }
    Ok(names)
}

fn verify_no_symlinks_recursive(dir: &Path) -> Result<(), ResourceError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let meta = std::fs::symlink_metadata(entry.path())?;
        if meta.file_type().is_symlink() {
            return Err(ResourceError::InvalidInput(format!(
                "解压结果包含禁止的符号链接: {}",
                entry.path().display()
            )));
        }
        if meta.file_type().is_dir() {
            verify_no_symlinks_recursive(&entry.path())?;
        } else if !meta.file_type().is_file() {
            return Err(ResourceError::InvalidInput(format!(
                "解压结果包含非常规文件: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// Safely extract `.zip`, `.tar`, `.tar.gz`/`.tgz`, or `.tar.bz2`/`.tbz2` into `dest_dir`.
/// Pre-validates archive entries against path traversal, symlinks, hardlinks, and device nodes,
/// and post-validates the extracted directory tree.
pub fn extract_archive_safely(
    archive_path: &Path,
    hint_name: &str,
    dest_dir: &Path,
) -> Result<(), ResourceError> {
    let lower = hint_name
        .split('?')
        .next()
        .unwrap_or(hint_name)
        .to_ascii_lowercase();
    std::fs::create_dir_all(dest_dir)?;

    if lower.ends_with(".zip") {
        let data = std::fs::read(archive_path)?;
        validate_zip_archive_bytes(&data)?;
        let status = std::process::Command::new("unzip")
            .arg("-q")
            .arg("-o")
            .arg(archive_path)
            .arg("-d")
            .arg(dest_dir)
            .status()
            .map_err(|e| ResourceError::Io(format!("执行 unzip 解压失败: {e}")))?;
        if !status.success() {
            return Err(ResourceError::InvalidInput("ZIP 解压失败".into()));
        }
    } else if lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tbz2")
        || lower.ends_with(".tar")
    {
        let flag = if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            "z"
        } else if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
            "j"
        } else {
            ""
        };
        // Validate raw tar header bytes for uncompressed `.tar` only (never decompress
        // compressed archives into stdout RAM!).
        if flag.is_empty() {
            if let Ok(bytes) = std::fs::read(archive_path) {
                validate_tar_header_bytes(&bytes)?;
            }
        }
        let name_flag = format!("-t{flag}f");
        let name_out = std::process::Command::new("tar")
            .arg(&name_flag)
            .arg(archive_path)
            .output()
            .map_err(|e| ResourceError::Io(format!("检查 TAR 归档失败: {e}")))?;
        if !name_out.status.success() {
            return Err(ResourceError::InvalidInput("TAR 归档校验失败或文件损坏".into()));
        }
        for line in String::from_utf8_lossy(&name_out.stdout).lines() {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.is_empty() {
                continue;
            }
            validate_archive_entry_path(trimmed)?;
        }
        let list_flag = format!("-tv{flag}f");
        let list_out = std::process::Command::new("tar")
            .arg(&list_flag)
            .arg(archive_path)
            .output()
            .map_err(|e| ResourceError::Io(format!("检查 TAR 归档失败: {e}")))?;
        if !list_out.status.success() {
            return Err(ResourceError::InvalidInput("TAR 归档校验失败或文件损坏".into()));
        }
        let listing = String::from_utf8_lossy(&list_out.stdout);
        for line in listing.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let first = trimmed.chars().next().unwrap_or('-');
            if matches!(first, 'l' | 'h' | 'b' | 'c' | 'p' | 's') {
                return Err(ResourceError::InvalidInput(format!(
                    "TAR 禁止包含链接或特殊文件: {trimmed}"
                )));
            }
        }
        let extract_flag = format!("-x{flag}f");
        let status = std::process::Command::new("tar")
            .arg(&extract_flag)
            .arg(archive_path)
            .arg("-C")
            .arg(dest_dir)
            .status()
            .map_err(|e| ResourceError::Io(format!("执行 tar 解压失败: {e}")))?;
        if !status.success() {
            return Err(ResourceError::InvalidInput("TAR 解压失败".into()));
        }
    } else {
        return Err(ResourceError::InvalidInput(format!(
            "不支持的归档格式: {hint_name}"
        )));
    }

    verify_no_symlinks_recursive(dest_dir)?;
    Ok(())
}
