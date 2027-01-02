//! Multi-center group membership, invite-bound authenticated encryption, and Stage 1A status exchange.
//!
//! Zero new third-party dependencies: reuses `ring` (Ed25519, HMAC-SHA256, HKDF-SHA256, AES-256-GCM),
//! `crate::pairing::base64url_encode`, `crate::network::backend_url`, and the existing `.sync_secrets/`
//! exclusion in `crate::recovery`.
//!
//! Stage 1A scope ONLY:
//! - One-time `#center-invite=<id>.<secret>.<pub_hex>` invitation & mutual verification
//! - Encrypted bidirectional status/address exchange (`POST /api/centers/exchange`)
//! - Honest revocation, removal, backup-copy detachment, and zero privilege escalation for `center:exchange` tokens
//! - Single-center installations perform zero group work and zero outbound network calls.

use crate::network::backend_url;
use crate::pairing::base64url_encode;
use crate::store::{
    generate_uuid_v4, hash_token, mint_token, revoke_identity, to_iso, Store, StoreError,
};
use chrono::{DateTime, Duration, Utc};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hkdf::{self, HKDF_SHA256};
use ring::hmac::{self, HMAC_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

pub const CENTER_PROTOCOL_VERSION: u32 = 1;
pub const CENTER_EXCHANGE_SCOPE: &str = "center:exchange";
pub const DEFAULT_INVITE_TTL_SECS: i64 = 600;
pub const MAX_INVITE_TTL_SECS: i64 = 3600;
pub const INVITE_FRAGMENT_KEY: &str = "center-invite";
const SYNC_SECRETS_DIR: &str = ".sync_secrets";
const LOCAL_IDENTITY_FILE: &str = "local-identity.json";

pub const CENTERS_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS center_group (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    group_id TEXT NOT NULL,
    local_member_id TEXT NOT NULL,
    local_pub_key TEXT NOT NULL,
    member_version INTEGER NOT NULL DEFAULT 1,
    address_version INTEGER NOT NULL DEFAULT 1,
    state_seq INTEGER NOT NULL DEFAULT 0,
    last_state_summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS center_invites (
    id TEXT PRIMARY KEY,
    secret_hash TEXT NOT NULL UNIQUE,
    group_id TEXT NOT NULL,
    issuer_instance_id TEXT NOT NULL,
    issuer_member_id TEXT NOT NULL,
    display_name TEXT NOT NULL DEFAULT '',
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL,
    claimed_at TEXT,
    cancelled_at TEXT,
    claimed_by_instance_id TEXT,
    claimed_by_member_id TEXT,
    claimed_token_id INTEGER
);

CREATE TABLE IF NOT EXISTS center_members (
    member_id TEXT PRIMARY KEY,
    instance_id TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL DEFAULT '',
    pub_key TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'removed', 'auth_revoked')),
    inbound_token_id INTEGER,
    secret_ref TEXT,
    addresses_json TEXT NOT NULL DEFAULT '[]',
    rejected_addresses_json TEXT NOT NULL DEFAULT '[]',
    active_address TEXT,
    address_version INTEGER NOT NULL DEFAULT 0,
    member_version INTEGER NOT NULL DEFAULT 0,
    protocol_version INTEGER NOT NULL DEFAULT 1,
    remote_state_seq INTEGER NOT NULL DEFAULT 0,
    remote_state_summary TEXT NOT NULL DEFAULT '',
    acked_state_seq INTEGER NOT NULL DEFAULT 0,
    last_seen_at TEXT,
    last_exchange_at TEXT,
    last_error TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    joined_at TEXT NOT NULL,
    removed_at TEXT
);
"#;

pub fn ensure_centers_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(CENTERS_SCHEMA_SQL)?;
    // Additive column for Stage 3·P0 live capture status (safe on existing 1A DBs).
    let _ = conn.execute(
        "ALTER TABLE center_members ADD COLUMN capture_status_json TEXT",
        [],
    );
    // Additive column for peer-advertised supported entity kinds (rolling upgrade safe).
    let _ = conn.execute(
        "ALTER TABLE center_members ADD COLUMN supported_kinds_json TEXT",
        [],
    );
    // Additive column for explicitly verified public HTTPS / Funnel URLs.
    let _ = conn.execute(
        "ALTER TABLE center_members ADD COLUMN public_urls_json TEXT",
        [],
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CenterError {
    InvalidInput(String),
    NotFound,
    AlreadyClaimed,
    Expired,
    Cancelled,
    SelfJoin,
    DuplicateMember,
    AuthFailed(String),
    CryptoFailed(String),
    MemberRemoved,
    TokenRevoked,
    ProtocolMismatch(u32),
    DetachedBackupCopy,
    ReadOnly,
    Store(String),
}

impl std::fmt::Display for CenterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CenterError::InvalidInput(m) => write!(f, "{m}"),
            CenterError::NotFound => write!(f, "邀请或成员不存在"),
            CenterError::AlreadyClaimed => write!(f, "该组网邀请已被使用"),
            CenterError::Expired => write!(f, "该组网邀请已过期"),
            CenterError::Cancelled => write!(f, "该组网邀请已取消"),
            CenterError::SelfJoin => write!(f, "不能把当前中心加入自身"),
            CenterError::DuplicateMember => write!(f, "该记忆中心已在组网中"),
            CenterError::AuthFailed(m) => write!(f, "成员身份校验失败: {m}"),
            CenterError::CryptoFailed(m) => write!(f, "加密校验失败: {m}"),
            CenterError::MemberRemoved => write!(f, "该成员已被移出组网"),
            CenterError::TokenRevoked => write!(f, "成员凭据已失效"),
            CenterError::ProtocolMismatch(v) => write!(f, "不支持的组网协议版本: {v}"),
            CenterError::DetachedBackupCopy => {
                write!(f, "检测到从备份恢复的副本，已停止沿用原成员身份，请作为新中心重新加入")
            }
            CenterError::ReadOnly => write!(f, "数据库当前为只读模式"),
            CenterError::Store(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for CenterError {}

impl From<StoreError> for CenterError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::ReadOnly => CenterError::ReadOnly,
            other => CenterError::Store(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for CenterError {
    fn from(err: rusqlite::Error) -> Self {
        CenterError::Store(err.to_string())
    }
}

impl From<std::io::Error> for CenterError {
    fn from(err: std::io::Error) -> Self {
        CenterError::Store(err.to_string())
    }
}

struct KeyLen(usize);
impl hkdf::KeyType for KeyLen {
    fn len(&self) -> usize {
        self.0
    }
}

pub fn random_bytes<const N: usize>() -> Result<[u8; N], CenterError> {
    let mut out = [0u8; N];
    SystemRandom::new()
        .fill(&mut out)
        .map_err(|_| CenterError::CryptoFailed("CSPRNG failure".into()))?;
    Ok(out)
}

pub fn base64url_decode(input: &str) -> Result<Vec<u8>, CenterError> {
    let clean = input.trim().trim_end_matches('=');
    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in clean.bytes() {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'-' => 62,
            b'_' => 63,
            _ => return Err(CenterError::InvalidInput("邀请密钥编码无效".into())),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    if bits >= 6 || (buf & ((1 << bits) - 1)) != 0 {
        return Err(CenterError::InvalidInput("邀请密钥编码无效".into()));
    }
    Ok(out)
}

fn decode_hex_fixed<const N: usize>(raw: &str, label: &str) -> Result<[u8; N], CenterError> {
    let bytes = hex::decode(raw.trim()).map_err(|_| CenterError::InvalidInput(format!("{label} 无效")))?;
    bytes
        .try_into()
        .map_err(|_| CenterError::InvalidInput(format!("{label} 长度无效")))
}

fn derive_claim_key(secret: &[u8], claim_nonce: &[u8]) -> Result<[u8; 32], CenterError> {
    let salt = hkdf::Salt::new(HKDF_SHA256, claim_nonce);
    let prk = salt.extract(secret);
    let okm = prk
        .expand(&[b"memobaton-center-claim-v1"], KeyLen(32))
        .map_err(|_| CenterError::CryptoFailed("HKDF expand failed".into()))?;
    let mut key = [0u8; 32];
    okm.fill(&mut key)
        .map_err(|_| CenterError::CryptoFailed("HKDF fill failed".into()))?;
    Ok(key)
}

fn preview_mac_hex(secret: &[u8], challenge: &str) -> String {
    let key = hmac::Key::new(HMAC_SHA256, secret);
    let msg = format!("preview:{challenge}");
    hex::encode(hmac::sign(&key, msg.as_bytes()).as_ref())
}

fn verify_preview_mac(secret: &[u8], challenge: &str, mac_hex: &str) -> bool {
    let Ok(got) = hex::decode(mac_hex.trim()) else {
        return false;
    };
    let key = hmac::Key::new(HMAC_SHA256, secret);
    let msg = format!("preview:{challenge}");
    hmac::verify(&key, msg.as_bytes(), &got).is_ok()
}

fn aead_seal(key_bytes: &[u8; 32], nonce_bytes: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, CenterError> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| CenterError::CryptoFailed("invalid AEAD key".into()))?;
    let key = LessSafeKey::new(unbound);
    let mut buf = plaintext.to_vec();
    key.seal_in_place_append_tag(Nonce::assume_unique_for_key(*nonce_bytes), Aad::from(aad), &mut buf)
        .map_err(|_| CenterError::CryptoFailed("AEAD seal failed".into()))?;
    Ok(buf)
}

fn aead_open(key_bytes: &[u8; 32], nonce_bytes: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, CenterError> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| CenterError::CryptoFailed("invalid AEAD key".into()))?;
    let key = LessSafeKey::new(unbound);
    let mut buf = ciphertext.to_vec();
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(*nonce_bytes), Aad::from(aad), &mut buf)
        .map_err(|_| CenterError::AuthFailed("密文认证失败".into()))?;
    Ok(plain.to_vec())
}

fn sign_bytes(kp: &Ed25519KeyPair, aad: &[u8], payload: &[u8]) -> String {
    let mut msg = Vec::with_capacity(aad.len() + 1 + payload.len());
    msg.extend_from_slice(aad);
    msg.push(b'|');
    msg.extend_from_slice(payload);
    hex::encode(kp.sign(&msg).as_ref())
}

fn verify_signature(pub_key_hex: &str, aad: &[u8], payload: &[u8], sig_hex: &str) -> Result<(), CenterError> {
    let pk = decode_hex_fixed::<32>(pub_key_hex, "成员公钥")?;
    let sig = decode_hex_fixed::<64>(sig_hex, "签名")?;
    let mut msg = Vec::with_capacity(aad.len() + 1 + payload.len());
    msg.extend_from_slice(aad);
    msg.push(b'|');
    msg.extend_from_slice(payload);
    UnparsedPublicKey::new(&ED25519, pk)
        .verify(&msg, &sig)
        .map_err(|_| CenterError::AuthFailed("Ed25519 签名验证失败".into()))
}

fn secrets_dir(store: &Store, create: bool) -> Result<PathBuf, CenterError> {
    let dir = store.db_path.with_file_name(SYNC_SECRETS_DIR);
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&dir) {
            if e.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(CenterError::Store(e.to_string()));
            }
        }
    }
    let meta = dir.symlink_metadata().map_err(|_| CenterError::NotFound)?;
    if !meta.is_dir() {
        return Err(CenterError::Store("同步凭据目录无效".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.uid() != store.db_path.metadata()?.uid() {
            return Err(CenterError::Store("同步凭据目录权限过宽或所有者不符".into()));
        }
    }
    Ok(dir)
}

fn write_private_json<T: Serialize>(store: &Store, filename: &str, value: &T) -> Result<(), CenterError> {
    let dir = secrets_dir(store, true)?;
    let path = dir.join(filename);
    let tmp = dir.join(format!(".tmp-{}-{}", filename, generate_uuid_v4()));
    let bytes = serde_json::to_vec(value).map_err(|e| CenterError::Store(e.to_string()))?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let res = (|| {
        let mut f = opts.open(&tmp).map_err(|e| CenterError::Store(e.to_string()))?;
        f.write_all(&bytes).map_err(|e| CenterError::Store(e.to_string()))?;
        f.sync_all().map_err(|e| CenterError::Store(e.to_string()))?;
        drop(f);
        fs::rename(&tmp, &path).map_err(|e| CenterError::Store(e.to_string()))?;
        #[cfg(unix)]
        if let Ok(d) = fs::File::open(&dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn read_private_json<T: for<'de> Deserialize<'de>>(store: &Store, filename: &str) -> Result<Option<T>, CenterError> {
    let dir = match secrets_dir(store, false) {
        Ok(d) => d,
        Err(CenterError::NotFound) => return Ok(None),
        Err(e) => return Err(e),
    };
    let path = dir.join(filename);
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CenterError::Store(e.to_string())),
    };
    if !meta.is_file() {
        return Err(CenterError::Store("同步凭据文件无效".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o077 != 0 || meta.uid() != store.db_path.metadata()?.uid() {
            return Err(CenterError::Store("同步凭据文件权限过宽或所有者不符".into()));
        }
    }
    let bytes = fs::read(path).map_err(|e| CenterError::Store(e.to_string()))?;
    let val = serde_json::from_slice(&bytes).map_err(|_| CenterError::Store("同步凭据损坏".into()))?;
    Ok(Some(val))
}

fn remove_secret_file(store: &Store, filename: &str) {
    if let Ok(dir) = secrets_dir(store, false) {
        let _ = fs::remove_file(dir.join(filename));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IntroKeyFile {
    group_id: String,
    member_a: String,
    member_b: String,
    channel_key_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerIntroduction {
    pub member_id: String,
    pub instance_id: String,
    pub display_name: String,
    pub pub_key: String,
    pub addresses: Vec<String>,
    #[serde(default)]
    pub public_urls: Vec<String>,
    pub channel_key_hex: String,
    pub introducer_member_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LocalIdentityFile {
    member_id: String,
    pub_key_hex: String,
    pkcs8_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MemberSecretFile {
    group_id: String,
    member_id: String,
    instance_id: String,
    pub_key_hex: String,
    channel_key_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InviteSecretFile {
    invite_id: String,
    secret_b64: String,
}

fn load_or_create_local_identity(store: &Store) -> Result<(LocalIdentityFile, Ed25519KeyPair), CenterError> {
    if let Some(id) = read_private_json::<LocalIdentityFile>(store, LOCAL_IDENTITY_FILE)? {
        let pkcs8 = hex::decode(&id.pkcs8_hex).map_err(|_| CenterError::CryptoFailed("本地身份密钥损坏".into()))?;
        let kp = Ed25519KeyPair::from_pkcs8(&pkcs8)
            .map_err(|_| CenterError::CryptoFailed("本地 Ed25519 密钥无效".into()))?;
        return Ok((id, kp));
    }
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| CenterError::CryptoFailed("生成 Ed25519 密钥失败".into()))?;
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref())
        .map_err(|_| CenterError::CryptoFailed("解析 Ed25519 密钥失败".into()))?;
    let id = LocalIdentityFile {
        member_id: generate_uuid_v4(),
        pub_key_hex: hex::encode(kp.public_key().as_ref()),
        pkcs8_hex: hex::encode(pkcs8.as_ref()),
    };
    write_private_json(store, LOCAL_IDENTITY_FILE, &id)?;
    Ok((id, kp))
}

fn load_local_keypair_matching(store: &Store, group: &CenterGroupRow) -> Result<Ed25519KeyPair, CenterError> {
    let Some(id) = read_private_json::<LocalIdentityFile>(store, LOCAL_IDENTITY_FILE)? else {
        return Err(CenterError::DetachedBackupCopy);
    };
    if id.member_id != group.local_member_id || id.pub_key_hex != group.local_pub_key {
        return Err(CenterError::DetachedBackupCopy);
    }
    let pkcs8 = hex::decode(&id.pkcs8_hex).map_err(|_| CenterError::CryptoFailed("本地身份密钥损坏".into()))?;
    Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| CenterError::CryptoFailed("本地 Ed25519 密钥无效".into()))
}

pub fn is_detached_backup_copy(store: &Store) -> bool {
    let Ok(Some(group)) = get_group(store) else {
        return false;
    };
    load_local_keypair_matching(store, &group).is_err()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CenterGroupRow {
    pub group_id: String,
    pub local_member_id: String,
    pub local_pub_key: String,
    pub member_version: i64,
    pub address_version: i64,
    pub state_seq: i64,
    pub last_state_summary: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CenterMemberRecord {
    pub member_id: String,
    pub instance_id: String,
    pub display_name: String,
    pub pub_key: String,
    pub status: String,
    pub addresses: Vec<String>,
    pub rejected_addresses: Vec<String>,
    pub active_address: Option<String>,
    pub address_version: i64,
    pub member_version: i64,
    pub protocol_version: u32,
    pub remote_state_seq: i64,
    pub remote_state_summary: String,
    pub acked_state_seq: i64,
    pub last_seen_at: Option<String>,
    pub last_exchange_at: Option<String>,
    pub last_error: Option<String>,
    pub consecutive_failures: u32,
    pub joined_at: String,
    pub removed_at: Option<String>,
    #[serde(default)]
    pub capture_status: Option<crate::center_sync::CaptureStatusSnapshot>,
    #[serde(default)]
    pub supported_kinds: Option<Vec<String>>,
    #[serde(default)]
    pub public_urls: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CenterInviteRecord {
    pub id: String,
    pub group_id: String,
    pub issuer_instance_id: String,
    pub display_name: String,
    pub expires_at: String,
    pub created_at: String,
    pub claimed_at: Option<String>,
    pub cancelled_at: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParsedCenterInvite {
    pub base_url: String,
    pub invite_id: String,
    pub secret_b64: String,
    pub issuer_pub_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedCenterInvite {
    pub id: String,
    pub url: String,
    pub group_id: String,
    pub issuer_instance_id: String,
    pub issuer_pub_key: String,
    pub display_name: String,
    pub expires_at: String,
    pub created_at: String,
    pub ttl_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CenterInvitePreviewRequest {
    pub invite_id: String,
    pub challenge: String,
    pub invite_mac: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CenterInvitePreviewResponse {
    pub valid: bool,
    pub invite_id: String,
    pub group_id: String,
    pub issuer_instance_id: String,
    pub issuer_member_id: String,
    pub issuer_pub_key: String,
    pub display_name: String,
    pub expires_at: String,
    pub protocol_version: u32,
    pub challenge: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedClaimRequest {
    pub invite_id: String,
    pub claim_nonce: String,
    pub ciphertext: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedClaimResponse {
    pub invite_id: String,
    pub claim_nonce: String,
    pub ciphertext: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaimPayload {
    join_nonce: String,
    joiner_instance_id: String,
    joiner_member_id: String,
    joiner_display_name: String,
    joiner_pub_key: String,
    joiner_addresses: Vec<String>,
    protocol_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaimReplyPayload {
    group_id: String,
    issuer_instance_id: String,
    issuer_member_id: String,
    issuer_display_name: String,
    issuer_pub_key: String,
    issuer_addresses: Vec<String>,
    channel_key_hex: String,
    member_version: i64,
    address_version: i64,
    state_seq: i64,
    state_summary: String,
    protocol_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeEnvelope {
    pub protocol_version: u32,
    pub group_id: String,
    pub sender_member_id: String,
    pub sender_instance_id: String,
    pub nonce: String,
    pub ciphertext: String,
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExchangePayload {
    #[serde(default)]
    req_nonce: String,
    state_seq: i64,
    state_summary: String,
    acked_sender_state_seq: i64,
    display_name: String,
    member_version: i64,
    address_version: i64,
    #[serde(default)]
    addresses: Vec<String>,
    #[serde(default)]
    public_urls: Vec<String>,
    capabilities: Vec<String>,
    has_more: bool,
    #[serde(default)]
    supported_kinds: Option<Vec<String>>,
    #[serde(default)]
    origin_kind_watermarks: std::collections::BTreeMap<String, i64>,
    #[serde(default)]
    acked_origin_kinds: std::collections::BTreeMap<String, i64>,
    #[serde(default)]
    changes: Vec<crate::center_sync::SyncChangeItem>,
    #[serde(default)]
    gossip: Vec<crate::center_sync::MemberGossip>,
    #[serde(default)]
    peer_introductions: Vec<PeerIntroduction>,
    #[serde(default)]
    shared_llm_secret: Option<crate::center_sync::SharedLlmSecret>,
    #[serde(default)]
    capture_status: Option<crate::center_sync::CaptureStatusSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeOutcome {
    pub member_id: String,
    pub instance_id: String,
    pub remote_state_seq: i64,
    pub acked_state_seq: i64,
    pub applied_changes: usize,
    pub has_more: bool,
    pub progressed: bool,
}

fn parse_iso_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn sanitize_display_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect()
}

pub fn clean_addresses(urls: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in urls {
        let trimmed = raw.trim().trim_end_matches('/').to_string();
        if trimmed.is_empty() || backend_url(&trimmed).is_none() {
            continue;
        }
        if !out.contains(&trimmed) {
            out.push(trimmed);
        }
        if out.len() >= 16 {
            break;
        }
    }
    out
}

pub fn parse_center_invite_url(raw: &str) -> Result<ParsedCenterInvite, CenterError> {
    let trimmed = raw.trim();
    let Some((base_part, frag)) = trimmed.split_once('#') else {
        return Err(CenterError::InvalidInput("组网邀请链接缺少 #center-invite= 片段".into()));
    };
    let prefix = format!("{INVITE_FRAGMENT_KEY}=");
    let Some(token_part) = frag.strip_prefix(&prefix) else {
        return Err(CenterError::InvalidInput("不是有效的中心组网邀请链接".into()));
    };
    let base_url = base_part.trim().trim_end_matches('/').to_string();
    if backend_url(&base_url).is_none() {
        return Err(CenterError::InvalidInput(
            "邀请链接需要 HTTPS 或可信局域网 IP 的 HTTP 地址".into(),
        ));
    }
    let parts: Vec<&str> = token_part.split('.').collect();
    if parts.len() != 3 {
        return Err(CenterError::InvalidInput("邀请片段格式无效".into()));
    }
    let invite_id = parts[0].trim();
    let secret_b64 = parts[1].trim();
    let pub_hex = parts[2].trim().to_ascii_lowercase();
    if invite_id.is_empty() || invite_id.len() > 64 || !invite_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(CenterError::InvalidInput("邀请 ID 无效".into()));
    }
    let secret = base64url_decode(secret_b64)?;
    if secret.len() != 32 {
        return Err(CenterError::InvalidInput("邀请密钥长度无效".into()));
    }
    let _ = decode_hex_fixed::<32>(&pub_hex, "邀请方公钥")?;
    Ok(ParsedCenterInvite {
        base_url,
        invite_id: invite_id.to_string(),
        secret_b64: secret_b64.to_string(),
        issuer_pub_key: pub_hex,
    })
}

pub fn get_group(store: &Store) -> Result<Option<CenterGroupRow>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_centers_schema(conn)?;
            Ok(conn
                .query_row(
                    "SELECT group_id, local_member_id, local_pub_key, member_version,
                            address_version, state_seq, last_state_summary, created_at, updated_at
                     FROM center_group WHERE id = 1",
                    [],
                    |r| {
                        Ok(CenterGroupRow {
                            group_id: r.get(0)?,
                            local_member_id: r.get(1)?,
                            local_pub_key: r.get(2)?,
                            member_version: r.get(3)?,
                            address_version: r.get(4)?,
                            state_seq: r.get(5)?,
                            last_state_summary: r.get(6)?,
                            created_at: r.get(7)?,
                            updated_at: r.get(8)?,
                        })
                    },
                )
                .optional()?)
        })
        .map_err(Into::into)
}

fn ensure_local_group(store: &Store) -> Result<(CenterGroupRow, Ed25519KeyPair), CenterError> {
    if let Some(existing) = get_group(store)? {
        let kp = load_local_keypair_matching(store, &existing)?;
        return Ok((existing, kp));
    }
    let (id, _kp) = load_or_create_local_identity(store)?;
    let now = to_iso(Utc::now());
    let group_id = generate_uuid_v4();
    store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        conn.execute(
            "INSERT OR IGNORE INTO center_group(
                id, group_id, local_member_id, local_pub_key, member_version,
                address_version, state_seq, last_state_summary, created_at, updated_at
            ) VALUES (1, ?1, ?2, ?3, 1, 1, 0, '', ?4, ?5)",
            params![group_id, id.member_id, id.pub_key_hex, now, now],
        )?;
        Ok(())
    })?;
    let loaded = get_group(store)?.ok_or_else(|| CenterError::Store("初始化中心组失败".into()))?;
    let matched = load_local_keypair_matching(store, &loaded)?;
    Ok((loaded, matched))
}

fn row_to_member(r: &rusqlite::Row<'_>) -> rusqlite::Result<CenterMemberRecord> {
    let addrs_raw: String = r.get(7)?;
    let rejected_raw: String = r.get(8)?;
    Ok(CenterMemberRecord {
        member_id: r.get(0)?,
        instance_id: r.get(1)?,
        display_name: r.get(2)?,
        pub_key: r.get(3)?,
        status: r.get(4)?,
        addresses: serde_json::from_str(&addrs_raw).unwrap_or_default(),
        rejected_addresses: serde_json::from_str(&rejected_raw).unwrap_or_default(),
        active_address: r.get(9)?,
        address_version: r.get(10)?,
        member_version: r.get(11)?,
        protocol_version: r.get::<_, i64>(12)?.max(0) as u32,
        remote_state_seq: r.get(13)?,
        remote_state_summary: r.get(14)?,
        acked_state_seq: r.get(15)?,
        last_seen_at: r.get(16)?,
        last_exchange_at: r.get(17)?,
        last_error: r.get(18)?,
        consecutive_failures: r.get::<_, i64>(19)?.max(0) as u32,
        joined_at: r.get(20)?,
        removed_at: r.get(21)?,
        capture_status: r
            .get::<_, Option<String>>(22)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        supported_kinds: r
            .get::<_, Option<String>>(23)?
            .and_then(|s| serde_json::from_str(&s).ok()),
        public_urls: r
            .get::<_, Option<String>>(24)?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default(),
    })
}

const MEMBER_SELECT_COLS: &str =
    "member_id, instance_id, display_name, pub_key, status, inbound_token_id, secret_ref,
     addresses_json, rejected_addresses_json, active_address, address_version, member_version,
     protocol_version, remote_state_seq, remote_state_summary, acked_state_seq,
     last_seen_at, last_exchange_at, last_error, consecutive_failures, joined_at, removed_at, capture_status_json, supported_kinds_json, public_urls_json";

pub fn list_members(store: &Store) -> Result<Vec<CenterMemberRecord>, CenterError> {
    store
        .with_conn(|conn| {
            ensure_centers_schema(conn)?;
            let mut stmt = conn.prepare(&format!(
                "SELECT {MEMBER_SELECT_COLS} FROM center_members ORDER BY joined_at ASC"
            ))?;
            let rows = stmt
                .query_map([], row_to_member)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .map_err(Into::into)
}

pub fn list_active_members(store: &Store) -> Result<Vec<CenterMemberRecord>, CenterError> {
    if is_detached_backup_copy(store) {
        return Ok(Vec::new());
    }
    Ok(list_members(store)?
        .into_iter()
        .filter(|m| m.status == "active")
        .collect())
}

pub fn list_invites(store: &Store, limit: usize) -> Result<Vec<CenterInviteRecord>, CenterError> {
    let now = Utc::now();
    store
        .with_conn(|conn| {
            ensure_centers_schema(conn)?;
            let mut stmt = conn.prepare(
                "SELECT id, group_id, issuer_instance_id, display_name, expires_at, created_at,
                        claimed_at, cancelled_at
                 FROM center_invites ORDER BY created_at DESC LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![limit.clamp(1, 50) as i64], |r| {
                    let expires_at: String = r.get(4)?;
                    let claimed_at: Option<String> = r.get::<_, Option<String>>(6)?.filter(|s| !s.is_empty());
                    let cancelled_at: Option<String> = r.get::<_, Option<String>>(7)?.filter(|s| !s.is_empty());
                    let status = if claimed_at.is_some() {
                        "claimed"
                    } else if cancelled_at.is_some() {
                        "cancelled"
                    } else if parse_iso_utc(&expires_at).is_some_and(|dt| dt <= now) {
                        "expired"
                    } else {
                        "active"
                    };
                    Ok(CenterInviteRecord {
                        id: r.get(0)?,
                        group_id: r.get(1)?,
                        issuer_instance_id: r.get(2)?,
                        display_name: r.get(3)?,
                        expires_at,
                        created_at: r.get(5)?,
                        claimed_at,
                        cancelled_at,
                        status: status.to_string(),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .map_err(Into::into)
}

/// Fast no-op when unjoined. Increments local state_seq when part of a group.
pub fn bump_local_state_if_joined(store: &Store, summary: &str) -> Result<bool, CenterError> {
    if store.read_only {
        return Ok(false);
    }
    let clean: String = summary.chars().take(64).collect();
    let now = to_iso(Utc::now());
    let updated = store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        let n = conn.execute(
            "UPDATE center_group SET state_seq = state_seq + 1, last_state_summary = ?1, updated_at = ?2 WHERE id = 1",
            params![clean, now],
        )?;
        Ok(n)
    })?;
    Ok(updated > 0)
}

pub fn create_center_invite(
    store: &Store,
    base_url: &str,
    display_name: &str,
    ttl_secs: Option<i64>,
) -> Result<CreatedCenterInvite, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let clean_base = base_url.trim().trim_end_matches('/');
    if backend_url(clean_base).is_none() {
        return Err(CenterError::InvalidInput(
            "邀请地址需要 HTTPS 或可信局域网 IP 的 HTTP 地址".into(),
        ));
    }
    let ttl = ttl_secs.unwrap_or(DEFAULT_INVITE_TTL_SECS);
    if !(1..=MAX_INVITE_TTL_SECS).contains(&ttl) {
        return Err(CenterError::InvalidInput(format!(
            "邀请有效期须在 1 到 {MAX_INVITE_TTL_SECS} 秒之间"
        )));
    }
    let (group, _kp) = ensure_local_group(store)?;
    let instance_id = store.ensure_instance_id()?;
    let invite_id = generate_uuid_v4();
    let secret = random_bytes::<32>()?;
    let secret_b64 = base64url_encode(&secret);
    let secret_hash = hash_token(&secret_b64);
    let now = Utc::now();
    let created_at = to_iso(now);
    let expires_at = to_iso(now + Duration::seconds(ttl));
    let clean_name = sanitize_display_name(display_name);

    store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        conn.execute(
            "INSERT INTO center_invites(
                id, secret_hash, group_id, issuer_instance_id, issuer_member_id,
                display_name, expires_at, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                invite_id,
                secret_hash,
                group.group_id,
                instance_id,
                group.local_member_id,
                clean_name,
                expires_at,
                created_at,
            ],
        )?;
        Ok(())
    })?;

    write_private_json(
        store,
        &format!("invite-{invite_id}.json"),
        &InviteSecretFile {
            invite_id: invite_id.clone(),
            secret_b64: secret_b64.clone(),
        },
    )?;

    let url = format!(
        "{clean_base}#{INVITE_FRAGMENT_KEY}={invite_id}.{secret_b64}.{}",
        group.local_pub_key
    );
    Ok(CreatedCenterInvite {
        id: invite_id,
        url,
        group_id: group.group_id,
        issuer_instance_id: instance_id,
        issuer_pub_key: group.local_pub_key,
        display_name: clean_name,
        expires_at,
        created_at,
        ttl_secs: ttl,
    })
}

pub fn cancel_center_invite(store: &Store, invite_id: &str) -> Result<bool, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let clean_id = invite_id.trim();
    if clean_id.is_empty() {
        return Err(CenterError::InvalidInput("邀请 ID 不能为空".into()));
    }
    let now = to_iso(Utc::now());
    let changed = store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        let n = conn.execute(
            "UPDATE center_invites SET cancelled_at = ?1
             WHERE id = ?2 AND claimed_at IS NULL AND cancelled_at IS NULL",
            params![now, clean_id],
        )?;
        Ok(n)
    })?;
    if changed > 0 {
        remove_secret_file(store, &format!("invite-{clean_id}.json"));
    }
    Ok(changed > 0)
}

pub fn build_invite_preview_request(invite: &ParsedCenterInvite) -> Result<CenterInvitePreviewRequest, CenterError> {
    let challenge = hex::encode(random_bytes::<16>()?);
    let secret = base64url_decode(&invite.secret_b64)?;
    let invite_mac = preview_mac_hex(&secret, &challenge);
    Ok(CenterInvitePreviewRequest {
        invite_id: invite.invite_id.clone(),
        challenge,
        invite_mac,
    })
}

fn preview_sign_aad(resp: &CenterInvitePreviewResponse) -> Vec<u8> {
    format!(
        "preview|{}|{}|{}|{}|{}|{}|{}",
        resp.invite_id,
        resp.group_id,
        resp.issuer_instance_id,
        resp.issuer_member_id,
        resp.issuer_pub_key,
        resp.display_name,
        resp.expires_at
    )
    .into_bytes()
}

pub fn handle_invite_preview(
    store: &Store,
    req: &CenterInvitePreviewRequest,
) -> Result<CenterInvitePreviewResponse, CenterError> {
    let now = Utc::now();
    let (group_id, issuer_instance_id, issuer_member_id, display_name, expires_at, claimed_at, cancelled_at) =
        store.with_conn(|conn| {
            ensure_centers_schema(conn)?;
            Ok(conn
                .query_row(
                    "SELECT group_id, issuer_instance_id, issuer_member_id, display_name,
                            expires_at, claimed_at, cancelled_at
                     FROM center_invites WHERE id = ?1",
                    params![req.invite_id.trim()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<String>>(5)?,
                            r.get::<_, Option<String>>(6)?,
                        ))
                    },
                )
                .optional()?)
        })?
        .ok_or(CenterError::NotFound)?;

    if claimed_at.is_some_and(|s| !s.is_empty()) {
        return Err(CenterError::AlreadyClaimed);
    }
    if cancelled_at.is_some_and(|s| !s.is_empty()) {
        return Err(CenterError::Cancelled);
    }
    if parse_iso_utc(&expires_at).is_some_and(|dt| dt <= now) {
        return Err(CenterError::Expired);
    }
    let Some(secret_file) = read_private_json::<InviteSecretFile>(store, &format!("invite-{}.json", req.invite_id.trim()))? else {
        return Err(CenterError::NotFound);
    };
    let secret = base64url_decode(&secret_file.secret_b64)?;
    if !verify_preview_mac(&secret, req.challenge.trim(), req.invite_mac.trim()) {
        return Err(CenterError::AuthFailed("邀请凭证不匹配".into()));
    }
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let kp = load_local_keypair_matching(store, &group)?;
    let mut resp = CenterInvitePreviewResponse {
        valid: true,
        invite_id: req.invite_id.trim().to_string(),
        group_id,
        issuer_instance_id,
        issuer_member_id,
        issuer_pub_key: group.local_pub_key,
        display_name,
        expires_at,
        protocol_version: CENTER_PROTOCOL_VERSION,
        challenge: req.challenge.trim().to_string(),
        signature: String::new(),
    };
    let aad = preview_sign_aad(&resp);
    resp.signature = sign_bytes(&kp, &aad, resp.challenge.as_bytes());
    Ok(resp)
}

pub fn verify_invite_preview_response(
    invite: &ParsedCenterInvite,
    expected_challenge: &str,
    resp: &CenterInvitePreviewResponse,
) -> Result<(), CenterError> {
    if !resp.valid
        || resp.invite_id != invite.invite_id
        || resp.challenge != expected_challenge
        || resp.issuer_pub_key.to_ascii_lowercase() != invite.issuer_pub_key
    {
        return Err(CenterError::AuthFailed("预览响应与邀请链接不匹配".into()));
    }
    let aad = preview_sign_aad(resp);
    verify_signature(&invite.issuer_pub_key, &aad, resp.challenge.as_bytes(), &resp.signature)
}

pub struct PendingJoinClaim {
    pub request: EncryptedClaimRequest,
    pub join_nonce: String,
    claim_key: [u8; 32],
    local_member_id: String,
    local_pub_key: String,
}

pub fn build_encrypted_claim(
    store: &Store,
    invite: &ParsedCenterInvite,
    local_display_name: &str,
    local_addresses: Vec<String>,
) -> Result<PendingJoinClaim, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    if is_detached_backup_copy(store) {
        return Err(CenterError::DetachedBackupCopy);
    }
    let (id, kp) = load_or_create_local_identity(store)?;
    let local_instance_id = store.ensure_instance_id()?;
    let claim_nonce_bytes = random_bytes::<12>()?;
    let claim_nonce = hex::encode(claim_nonce_bytes);
    let join_nonce = hex::encode(random_bytes::<16>()?);
    let secret = base64url_decode(&invite.secret_b64)?;
    let claim_key = derive_claim_key(&secret, &claim_nonce_bytes)?;

    let payload = ClaimPayload {
        join_nonce: join_nonce.clone(),
        joiner_instance_id: local_instance_id,
        joiner_member_id: id.member_id.clone(),
        joiner_display_name: sanitize_display_name(local_display_name),
        joiner_pub_key: id.pub_key_hex.clone(),
        joiner_addresses: clean_addresses(local_addresses),
        protocol_version: CENTER_PROTOCOL_VERSION,
    };
    let plain = serde_json::to_vec(&payload).map_err(|e| CenterError::Store(e.to_string()))?;
    let aad = format!("{}|{}|req", invite.invite_id, claim_nonce);
    let ct = aead_seal(&claim_key, &claim_nonce_bytes, aad.as_bytes(), &plain)?;
    let signature = sign_bytes(&kp, aad.as_bytes(), &ct);

    Ok(PendingJoinClaim {
        request: EncryptedClaimRequest {
            invite_id: invite.invite_id.clone(),
            claim_nonce,
            ciphertext: hex::encode(ct),
            signature,
        },
        join_nonce,
        claim_key,
        local_member_id: id.member_id,
        local_pub_key: id.pub_key_hex,
    })
}

pub struct ClaimServerOutcome {
    pub response: EncryptedClaimResponse,
    pub joiner_instance_id: String,
    pub join_nonce: String,
}

/// Atomically claim an invite inside `BEGIN IMMEDIATE`, mint a `center:exchange` token,
/// store the member and channel key, and return an encrypted + signed reply.
pub fn handle_invite_claim(
    store: &Store,
    req: &EncryptedClaimRequest,
    issuer_display_name: &str,
    issuer_addresses: Vec<String>,
) -> Result<ClaimServerOutcome, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let invite_id = req.invite_id.trim();
    let claim_nonce_bytes = decode_hex_fixed::<12>(&req.claim_nonce, "claim_nonce")?;
    let ct = hex::decode(req.ciphertext.trim()).map_err(|_| CenterError::InvalidInput("密文无效".into()))?;
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let kp = load_local_keypair_matching(store, &group)?;
    let issuer_instance_id = store.ensure_instance_id()?;

    let Some(secret_file) = read_private_json::<InviteSecretFile>(store, &format!("invite-{invite_id}.json"))? else {
        // Distinguish already claimed vs missing.
        let claimed: Option<Option<String>> = store.with_conn(|conn| {
            ensure_centers_schema(conn)?;
            Ok(conn
                .query_row("SELECT claimed_at FROM center_invites WHERE id = ?1", params![invite_id], |r| r.get(0))
                .optional()?)
        })?;
        return match claimed {
            Some(Some(s)) if !s.is_empty() => Err(CenterError::AlreadyClaimed),
            Some(_) => Err(CenterError::Cancelled),
            None => Err(CenterError::NotFound),
        };
    };

    let secret = base64url_decode(&secret_file.secret_b64)?;
    let claim_key = derive_claim_key(&secret, &claim_nonce_bytes)?;
    let req_aad = format!("{invite_id}|{}|req", req.claim_nonce.trim());
    let plain = aead_open(&claim_key, &claim_nonce_bytes, req_aad.as_bytes(), &ct)?;
    let payload: ClaimPayload = serde_json::from_slice(&plain)
        .map_err(|_| CenterError::InvalidInput("加入请求载荷无效".into()))?;
    if payload.protocol_version != CENTER_PROTOCOL_VERSION {
        return Err(CenterError::ProtocolMismatch(payload.protocol_version));
    }
    verify_signature(&payload.joiner_pub_key, req_aad.as_bytes(), &ct, &req.signature)?;
    if payload.joiner_instance_id == issuer_instance_id {
        return Err(CenterError::SelfJoin);
    }

    let now = Utc::now();
    let now_iso = to_iso(now);
    let channel_key = random_bytes::<32>()?;
    let channel_key_hex = hex::encode(channel_key);
    let secret_ref = format!("member-{}.json", payload.joiner_member_id);
    let raw_token = mint_token();
    let token_hash = hash_token(&raw_token);
    let token_name = format!("center-{}", &payload.joiner_member_id[..8.min(payload.joiner_member_id.len())]);
    let addrs = clean_addresses(payload.joiner_addresses.clone());
    let addrs_json = serde_json::to_string(&addrs).unwrap_or_else(|_| "[]".into());
    let active_addr = addrs.first().cloned();
    let joiner_name = sanitize_display_name(&payload.joiner_display_name);

    let member_version = store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inv: Option<(String, String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT group_id, expires_at, claimed_at, cancelled_at
                 FROM center_invites WHERE id = ?1",
                params![invite_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((_gid, expires_at, claimed_at, cancelled_at)) = inv else {
            return Err(StoreError::InvalidKind("center:not_found".into()));
        };
        if claimed_at.is_some_and(|s| !s.is_empty()) {
            return Err(StoreError::InvalidKind("center:already_claimed".into()));
        }
        if cancelled_at.is_some_and(|s| !s.is_empty()) {
            return Err(StoreError::InvalidKind("center:cancelled".into()));
        }
        if parse_iso_utc(&expires_at).is_some_and(|dt| dt <= now) {
            return Err(StoreError::InvalidKind("center:expired".into()));
        }
        let existing_status: Option<String> = tx
            .query_row(
                "SELECT status FROM center_members WHERE instance_id = ?1",
                params![payload.joiner_instance_id],
                |r| r.get(0),
            )
            .optional()?;
        if matches!(existing_status.as_deref(), Some("active")) {
            return Err(StoreError::InvalidKind("center:duplicate_member".into()));
        }
        // Mint a strictly scoped `center:exchange` token (zero read/write/admin/MCP access).
        let scopes_json = serde_json::to_string(&[CENTER_EXCHANGE_SCOPE]).unwrap();
        tx.execute(
            "INSERT INTO tokens(name, hash, scopes, created_at, client, via, display_name)
             VALUES (?1, ?2, ?3, ?4, 'center-member', 'center_invite', ?5)",
            params![token_name, token_hash, scopes_json, now_iso, joiner_name],
        )?;
        let token_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO center_members(
                member_id, instance_id, display_name, pub_key, status, inbound_token_id,
                secret_ref, addresses_json, rejected_addresses_json, active_address,
                address_version, member_version, protocol_version, joined_at
            ) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?7, '[]', ?8, 1, 1, ?9, ?10)
            ON CONFLICT(instance_id) DO UPDATE SET
                member_id = excluded.member_id,
                display_name = excluded.display_name,
                pub_key = excluded.pub_key,
                status = 'active',
                inbound_token_id = excluded.inbound_token_id,
                secret_ref = excluded.secret_ref,
                addresses_json = excluded.addresses_json,
                rejected_addresses_json = '[]',
                active_address = excluded.active_address,
                address_version = 1,
                last_error = NULL,
                consecutive_failures = 0,
                joined_at = excluded.joined_at,
                removed_at = NULL",
            params![
                payload.joiner_member_id,
                payload.joiner_instance_id,
                joiner_name,
                payload.joiner_pub_key,
                token_id,
                secret_ref,
                addrs_json,
                active_addr,
                CENTER_PROTOCOL_VERSION as i64,
                now_iso,
            ],
        )?;
        tx.execute(
            "UPDATE center_invites
             SET claimed_at = ?1, claimed_by_instance_id = ?2, claimed_by_member_id = ?3, claimed_token_id = ?4
             WHERE id = ?5",
            params![
                now_iso,
                payload.joiner_instance_id,
                payload.joiner_member_id,
                token_id,
                invite_id
            ],
        )?;
        tx.execute(
            "UPDATE center_group SET member_version = member_version + 1, updated_at = ?1 WHERE id = 1",
            params![now_iso],
        )?;
        let mv: i64 = tx.query_row("SELECT member_version FROM center_group WHERE id = 1", [], |r| r.get(0))?;
        tx.commit()?;
        Ok(mv)
    }).map_err(|e| match e {
        StoreError::InvalidKind(ref k) if k == "center:not_found" => CenterError::NotFound,
        StoreError::InvalidKind(ref k) if k == "center:already_claimed" => CenterError::AlreadyClaimed,
        StoreError::InvalidKind(ref k) if k == "center:cancelled" => CenterError::Cancelled,
        StoreError::InvalidKind(ref k) if k == "center:expired" => CenterError::Expired,
        StoreError::InvalidKind(ref k) if k == "center:duplicate_member" => CenterError::DuplicateMember,
        other => CenterError::from(other),
    })?;

    write_private_json(
        store,
        &secret_ref,
        &MemberSecretFile {
            group_id: group.group_id.clone(),
            member_id: payload.joiner_member_id.clone(),
            instance_id: payload.joiner_instance_id.clone(),
            pub_key_hex: payload.joiner_pub_key.clone(),
            channel_key_hex: channel_key_hex.clone(),
        },
    )?;
    remove_secret_file(store, &format!("invite-{invite_id}.json"));

    let reply = ClaimReplyPayload {
        group_id: group.group_id,
        issuer_instance_id,
        issuer_member_id: group.local_member_id,
        issuer_display_name: sanitize_display_name(issuer_display_name),
        issuer_pub_key: group.local_pub_key,
        issuer_addresses: clean_addresses(issuer_addresses),
        channel_key_hex,
        member_version,
        address_version: group.address_version,
        state_seq: group.state_seq,
        state_summary: group.last_state_summary,
        protocol_version: CENTER_PROTOCOL_VERSION,
    };
    let reply_plain = serde_json::to_vec(&reply).map_err(|e| CenterError::Store(e.to_string()))?;
    let resp_aad = format!("{invite_id}|{}|resp", req.claim_nonce.trim());
    let resp_ct = aead_seal(&claim_key, &claim_nonce_bytes, resp_aad.as_bytes(), &reply_plain)?;
    let resp_sig = sign_bytes(&kp, resp_aad.as_bytes(), &resp_ct);

    Ok(ClaimServerOutcome {
        response: EncryptedClaimResponse {
            invite_id: invite_id.to_string(),
            claim_nonce: req.claim_nonce.trim().to_string(),
            ciphertext: hex::encode(resp_ct),
            signature: resp_sig,
        },
        joiner_instance_id: payload.joiner_instance_id,
        join_nonce: payload.join_nonce,
    })
}

pub fn accept_claim_response(
    store: &Store,
    invite: &ParsedCenterInvite,
    pending: &PendingJoinClaim,
    resp: &EncryptedClaimResponse,
) -> Result<CenterMemberRecord, CenterError> {
    if resp.invite_id != invite.invite_id || resp.claim_nonce != pending.request.claim_nonce {
        return Err(CenterError::AuthFailed("加入响应与请求不匹配".into()));
    }
    let nonce_bytes = decode_hex_fixed::<12>(&resp.claim_nonce, "claim_nonce")?;
    let ct = hex::decode(resp.ciphertext.trim()).map_err(|_| CenterError::InvalidInput("响应密文无效".into()))?;
    let resp_aad = format!("{}|{}|resp", invite.invite_id, resp.claim_nonce);
    verify_signature(&invite.issuer_pub_key, resp_aad.as_bytes(), &ct, &resp.signature)?;
    let plain = aead_open(&pending.claim_key, &nonce_bytes, resp_aad.as_bytes(), &ct)?;
    let reply: ClaimReplyPayload = serde_json::from_slice(&plain)
        .map_err(|_| CenterError::InvalidInput("加入响应载荷无效".into()))?;
    if reply.protocol_version != CENTER_PROTOCOL_VERSION {
        return Err(CenterError::ProtocolMismatch(reply.protocol_version));
    }
    if reply.issuer_pub_key.to_ascii_lowercase() != invite.issuer_pub_key {
        return Err(CenterError::AuthFailed("返回公钥与邀请不一致".into()));
    }
    let mut addrs = clean_addresses(reply.issuer_addresses);
    if !addrs.contains(&invite.base_url) {
        addrs.insert(0, invite.base_url.clone());
    }
    let secret_ref = format!("member-{}.json", reply.issuer_member_id);
    write_private_json(
        store,
        &secret_ref,
        &MemberSecretFile {
            group_id: reply.group_id.clone(),
            member_id: reply.issuer_member_id.clone(),
            instance_id: reply.issuer_instance_id.clone(),
            pub_key_hex: reply.issuer_pub_key.clone(),
            channel_key_hex: reply.channel_key_hex.clone(),
        },
    )?;

    let now_iso = to_iso(Utc::now());
    let addrs_json = serde_json::to_string(&addrs).unwrap_or_else(|_| "[]".into());
    store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO center_group(
                id, group_id, local_member_id, local_pub_key, member_version,
                address_version, state_seq, last_state_summary, created_at, updated_at
            ) VALUES (1, ?1, ?2, ?3, ?4, 1, 0, '', ?5, ?5)
            ON CONFLICT(id) DO UPDATE SET
                group_id = excluded.group_id,
                local_member_id = excluded.local_member_id,
                local_pub_key = excluded.local_pub_key,
                member_version = excluded.member_version,
                updated_at = excluded.updated_at",
            params![
                reply.group_id,
                pending.local_member_id,
                pending.local_pub_key,
                reply.member_version,
                now_iso
            ],
        )?;
        crate::center_sync::ensure_center_sync_schema(&tx)?;
        tx.execute(
            "INSERT INTO center_members(
                member_id, instance_id, display_name, pub_key, status, inbound_token_id,
                secret_ref, addresses_json, rejected_addresses_json, active_address,
                address_version, member_version, protocol_version,
                remote_state_seq, remote_state_summary, last_seen_at, last_exchange_at,
                consecutive_failures, joined_at
            ) VALUES (?1, ?2, ?3, ?4, 'active', NULL, ?5, ?6, '[]', ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, 0, ?13)
            ON CONFLICT(instance_id) DO UPDATE SET
                member_id = excluded.member_id,
                display_name = excluded.display_name,
                pub_key = excluded.pub_key,
                status = 'active',
                secret_ref = excluded.secret_ref,
                addresses_json = excluded.addresses_json,
                rejected_addresses_json = '[]',
                active_address = excluded.active_address,
                address_version = excluded.address_version,
                member_version = excluded.member_version,
                remote_state_seq = excluded.remote_state_seq,
                remote_state_summary = excluded.remote_state_summary,
                last_seen_at = excluded.last_seen_at,
                last_exchange_at = excluded.last_exchange_at,
                last_error = NULL,
                consecutive_failures = 0,
                removed_at = NULL",
            params![
                reply.issuer_member_id,
                reply.issuer_instance_id,
                reply.issuer_display_name,
                reply.issuer_pub_key,
                secret_ref,
                addrs_json,
                invite.base_url,
                reply.address_version,
                reply.member_version,
                CENTER_PROTOCOL_VERSION as i64,
                reply.state_seq,
                reply.state_summary,
                now_iso,
            ],
        )?;
        tx.commit()?;
        Ok(())
    })?;
    store.invalidate_center_snapshot_marker();

    list_members(store)?
        .into_iter()
        .find(|m| m.member_id == reply.issuer_member_id)
        .ok_or_else(|| CenterError::Store("读取新加入成员失败".into()))
}

fn load_member_secret(store: &Store, member_id: &str) -> Result<MemberSecretFile, CenterError> {
    read_private_json::<MemberSecretFile>(store, &format!("member-{member_id}.json"))?
        .ok_or(CenterError::TokenRevoked)
}

pub fn local_supported_kinds(store: &Store) -> Vec<String> {
    if let Ok(Some(raw)) = store.get_kv("center.sync.supported_kinds") {
        if let Ok(list) = serde_json::from_str::<Vec<String>>(&raw) {
            if !list.is_empty() {
                return list;
            }
        }
    }
    crate::center_sync::ALL_SUPPORTED_KINDS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

/// Generic AEAD + Ed25519 envelope sealing for Stage 2 & Stage 3 peer RPCs (reuses channel key).
pub fn seal_peer_rpc<T: Serialize>(
    store: &Store,
    peer: &CenterMemberRecord,
    purpose: &str,
    payload: &T,
) -> Result<ExchangeEnvelope, CenterError> {
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let kp = load_local_keypair_matching(store, &group)?;
    let local_instance_id = store.ensure_instance_id()?;
    let secret = load_member_secret(store, &peer.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let nonce_bytes = random_bytes::<12>()?;
    let nonce_hex = hex::encode(nonce_bytes);
    let plain = serde_json::to_vec(payload).map_err(|e| CenterError::Store(e.to_string()))?;
    let aad = format!("{}|{}|{}|rpc|{purpose}", group.group_id, group.local_member_id, peer.instance_id);
    let ct = aead_seal(&channel_key, &nonce_bytes, aad.as_bytes(), &plain)?;
    let signature = sign_bytes(&kp, aad.as_bytes(), &ct);
    Ok(ExchangeEnvelope {
        protocol_version: CENTER_PROTOCOL_VERSION,
        group_id: group.group_id,
        sender_member_id: group.local_member_id,
        sender_instance_id: local_instance_id,
        nonce: nonce_hex,
        ciphertext: hex::encode(ct),
        signature,
    })
}

/// Verify and decrypt an incoming peer RPC envelope, enforcing active membership & non-revoked token.
fn intro_key_filename(member_a: &str, member_b: &str) -> String {
    let (lo, hi) = if member_a <= member_b {
        (member_a, member_b)
    } else {
        (member_b, member_a)
    };
    format!("intro-{lo}-{hi}.json")
}

fn load_or_create_intro_channel_key(
    store: &Store,
    group_id: &str,
    member_a: &str,
    member_b: &str,
) -> Result<String, CenterError> {
    let filename = intro_key_filename(member_a, member_b);
    if let Some(existing) = read_private_json::<IntroKeyFile>(store, &filename)? {
        if existing.group_id == group_id && decode_hex_fixed::<32>(&existing.channel_key_hex, "intro_key").is_ok() {
            return Ok(existing.channel_key_hex);
        }
    }
    let (lo, hi) = if member_a <= member_b {
        (member_a.to_string(), member_b.to_string())
    } else {
        (member_b.to_string(), member_a.to_string())
    };
    let channel_key_hex = hex::encode(random_bytes::<32>()?);
    write_private_json(
        store,
        &filename,
        &IntroKeyFile {
            group_id: group_id.to_string(),
            member_a: lo,
            member_b: hi,
            channel_key_hex: channel_key_hex.clone(),
        },
    )?;
    Ok(channel_key_hex)
}

fn build_peer_introductions(
    store: &Store,
    group: &CenterGroupRow,
    recipient_member_id: &str,
) -> Result<Vec<PeerIntroduction>, CenterError> {
    if is_detached_backup_copy(store) {
        return Ok(Vec::new());
    }
    let active = list_active_members(store)?;
    let mut out = Vec::new();
    for m in active {
        if m.member_id == recipient_member_id || m.member_id == group.local_member_id {
            continue;
        }
        let Ok(channel_key_hex) =
            load_or_create_intro_channel_key(store, &group.group_id, recipient_member_id, &m.member_id)
        else {
            continue;
        };
        out.push(PeerIntroduction {
            member_id: m.member_id,
            instance_id: m.instance_id,
            display_name: m.display_name,
            pub_key: m.pub_key,
            addresses: m.addresses,
            public_urls: m.public_urls,
            channel_key_hex,
            introducer_member_id: group.local_member_id.clone(),
        });
    }
    Ok(out)
}

/// Apply encrypted member introductions received from a trusted active peer.
/// Removals always take precedence; never reactivates a removed member.
fn apply_peer_introductions(
    store: &Store,
    intros: &[PeerIntroduction],
) -> Result<usize, CenterError> {
    if store.read_only || intros.is_empty() || is_detached_backup_copy(store) {
        return Ok(0);
    }
    let Some(group) = get_group(store)? else {
        return Ok(0);
    };
    let local_instance_id = store.ensure_instance_id()?;
    let now_iso = to_iso(Utc::now());
    let mut added = 0usize;

    for intro in intros {
        let mid = intro.member_id.trim();
        let iid = intro.instance_id.trim();
        if mid.is_empty()
            || iid.is_empty()
            || mid == group.local_member_id
            || iid == local_instance_id
        {
            continue;
        }
        if decode_hex_fixed::<32>(&intro.pub_key, "intro_pub_key").is_err()
            || decode_hex_fixed::<32>(&intro.channel_key_hex, "intro_channel_key").is_err()
        {
            continue;
        }
        let clean_addrs = clean_addresses(intro.addresses.clone());
        let clean_pub_urls = clean_addresses(intro.public_urls.clone());
        let existing: Option<(String, String, String, String)> = store.with_conn(|conn| {
            ensure_centers_schema(conn)?;
            Ok(conn
                .query_row(
                    "SELECT member_id, status, addresses_json, rejected_addresses_json
                     FROM center_members WHERE member_id = ?1 OR instance_id = ?2 LIMIT 1",
                    params![mid, iid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?)
        })?;

        if let Some((ex_mid, status, cur_raw, rej_raw)) = existing {
            if status == "removed" {
                continue;
            }
            if status == "active" {
                let mut cur: Vec<String> = serde_json::from_str(&cur_raw).unwrap_or_default();
                let rej: Vec<String> = serde_json::from_str(&rej_raw).unwrap_or_default();
                let mut changed = false;
                for u in clean_addrs {
                    if !cur.contains(&u) && !rej.contains(&u) {
                        cur.push(u);
                        changed = true;
                    }
                }
                if changed {
                    let addrs_json = serde_json::to_string(&cur).unwrap_or_else(|_| "[]".into());
                    let active_addr = cur.first().cloned();
                    let pub_json = serde_json::to_string(&clean_pub_urls).unwrap_or_else(|_| "[]".into());
                    let _ = store.with_conn_mut_preserving_snapshot_marker(|conn| {
                        conn.execute(
                            "UPDATE center_members SET
                                addresses_json = ?1,
                                active_address = COALESCE(active_address, ?2),
                                public_urls_json = CASE WHEN ?3 <> '[]' THEN ?3 ELSE public_urls_json END
                             WHERE member_id = ?4 AND status = 'active'",
                            params![addrs_json, active_addr, pub_json, ex_mid],
                        )?;
                        Ok(())
                    });
                }
            }
            continue;
        }

        // Brand-new peer introduced by an active member: store pairwise key & create minimal exchange token.
        let secret_ref = format!("member-{mid}.json");
        write_private_json(
            store,
            &secret_ref,
            &MemberSecretFile {
                group_id: group.group_id.clone(),
                member_id: mid.to_string(),
                instance_id: iid.to_string(),
                pub_key_hex: intro.pub_key.trim().to_ascii_lowercase(),
                channel_key_hex: intro.channel_key_hex.trim().to_ascii_lowercase(),
            },
        )?;
        let raw_token = mint_token();
        let token_hash = hash_token(&raw_token);
        let token_name = format!("center-{}", &mid[..8.min(mid.len())]);
        let display_name = sanitize_display_name(&intro.display_name);
        let addrs_json = serde_json::to_string(&clean_addrs).unwrap_or_else(|_| "[]".into());
        let pub_json = serde_json::to_string(&clean_pub_urls).unwrap_or_else(|_| "[]".into());
        let active_addr = clean_addrs.first().cloned();
        let scopes_json = serde_json::to_string(&vec![CENTER_EXCHANGE_SCOPE]).unwrap();

        let inserted = store.with_conn_mut_preserving_snapshot_marker(|conn| {
            ensure_centers_schema(conn)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let already: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM center_members WHERE member_id = ?1 OR instance_id = ?2 LIMIT 1",
                    params![mid, iid],
                    |r| r.get(0),
                )
                .optional()?;
            if already.is_some() {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO tokens(name, hash, scopes, created_at, client, via, display_name)
                 VALUES (?1, ?2, ?3, ?4, 'center-member', 'center_intro', ?5)",
                params![token_name, token_hash, scopes_json, now_iso, display_name],
            )?;
            let token_id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO center_members(
                    member_id, instance_id, display_name, pub_key, status, inbound_token_id,
                    secret_ref, addresses_json, rejected_addresses_json, active_address,
                    address_version, member_version, protocol_version, joined_at, public_urls_json
                ) VALUES (?1, ?2, ?3, ?4, 'active', ?5, ?6, ?7, '[]', ?8, 0, 1, ?9, ?10, ?11)",
                params![
                    mid,
                    iid,
                    display_name,
                    intro.pub_key.trim().to_ascii_lowercase(),
                    token_id,
                    secret_ref,
                    addrs_json,
                    active_addr,
                    CENTER_PROTOCOL_VERSION as i64,
                    now_iso,
                    pub_json,
                ],
            )?;
            tx.execute(
                "UPDATE center_group SET member_version = member_version + 1, updated_at = ?1 WHERE id = 1",
                params![now_iso],
            )?;
            tx.commit()?;
            Ok(true)
        })?;
        if inserted {
            added += 1;
        }
    }
    Ok(added)
}

pub fn open_peer_rpc_request<T: for<'de> Deserialize<'de>>(
    store: &Store,
    purpose: &str,
    req: &ExchangeEnvelope,
) -> Result<(CenterGroupRow, CenterMemberRecord, T), CenterError> {
    if req.protocol_version != CENTER_PROTOCOL_VERSION {
        return Err(CenterError::ProtocolMismatch(req.protocol_version));
    }
    let group = get_group(store)?.ok_or(CenterError::MemberRemoved)?;
    let local_instance_id = store.ensure_instance_id()?;
    if req.group_id != group.group_id {
        return Err(CenterError::AuthFailed("组标识不匹配".into()));
    }
    let (member_opt, inbound_token_revoked): (Option<CenterMemberRecord>, bool) = store.with_conn(|conn| {
        ensure_centers_schema(conn)?;
        let row = conn
            .query_row(
                &format!("SELECT {MEMBER_SELECT_COLS} FROM center_members WHERE member_id = ?1"),
                params![req.sender_member_id],
                |r| {
                    let token_id: Option<i64> = r.get(5)?;
                    Ok((row_to_member(r)?, token_id))
                },
            )
            .optional()?;
        let Some((m, token_id)) = row else {
            return Ok((None, false));
        };
        let revoked = if let Some(tid) = token_id {
            conn.query_row("SELECT revoked_at FROM tokens WHERE id = ?1", params![tid], |r| r.get::<_, Option<String>>(0))
                .optional()?
                .flatten()
                .is_some_and(|s| !s.is_empty())
        } else {
            false
        };
        Ok((Some(m), revoked))
    })?;
    let member = member_opt.ok_or(CenterError::NotFound)?;
    if member.status == "removed" {
        return Err(CenterError::MemberRemoved);
    }
    if member.status != "active" || inbound_token_revoked {
        return Err(CenterError::TokenRevoked);
    }
    if member.instance_id != req.sender_instance_id {
        return Err(CenterError::AuthFailed("发送方实例 ID 不符".into()));
    }
    let nonce_bytes = decode_hex_fixed::<12>(&req.nonce, "nonce")?;
    let ct = hex::decode(req.ciphertext.trim()).map_err(|_| CenterError::InvalidInput("密文无效".into()))?;
    let aad = format!("{}|{}|{}|rpc|{purpose}", group.group_id, req.sender_member_id, local_instance_id);
    verify_signature(&member.pub_key, aad.as_bytes(), &ct, &req.signature)?;
    let secret = load_member_secret(store, &member.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let plain = aead_open(&channel_key, &nonce_bytes, aad.as_bytes(), &ct)?;
    let val: T = serde_json::from_slice(&plain)
        .map_err(|_| CenterError::InvalidInput("RPC 载荷无效".into()))?;
    Ok((group, member, val))
}

pub fn seal_peer_rpc_reply<T: Serialize>(
    store: &Store,
    peer: &CenterMemberRecord,
    purpose: &str,
    req_nonce: &str,
    payload: &T,
) -> Result<ExchangeEnvelope, CenterError> {
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let kp = load_local_keypair_matching(store, &group)?;
    let local_instance_id = store.ensure_instance_id()?;
    let secret = load_member_secret(store, &peer.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let nonce_bytes = random_bytes::<12>()?;
    let plain = serde_json::to_vec(payload).map_err(|e| CenterError::Store(e.to_string()))?;
    let aad = format!("{}|{}|{}|{}|rpc_resp|{purpose}", group.group_id, group.local_member_id, peer.instance_id, req_nonce);
    let ct = aead_seal(&channel_key, &nonce_bytes, aad.as_bytes(), &plain)?;
    let signature = sign_bytes(&kp, aad.as_bytes(), &ct);
    Ok(ExchangeEnvelope {
        protocol_version: CENTER_PROTOCOL_VERSION,
        group_id: group.group_id,
        sender_member_id: group.local_member_id,
        sender_instance_id: local_instance_id,
        nonce: hex::encode(nonce_bytes),
        ciphertext: hex::encode(ct),
        signature,
    })
}

pub fn open_peer_rpc_reply<T: for<'de> Deserialize<'de>>(
    store: &Store,
    peer: &CenterMemberRecord,
    purpose: &str,
    req_nonce: &str,
    resp: &ExchangeEnvelope,
) -> Result<T, CenterError> {
    if resp.protocol_version != CENTER_PROTOCOL_VERSION {
        return Err(CenterError::ProtocolMismatch(resp.protocol_version));
    }
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let local_instance_id = store.ensure_instance_id()?;
    if resp.group_id != group.group_id
        || resp.sender_member_id != peer.member_id
        || resp.sender_instance_id != peer.instance_id
    {
        return Err(CenterError::AuthFailed("响应方成员身份与预期不符".into()));
    }
    let nonce_bytes = decode_hex_fixed::<12>(&resp.nonce, "nonce")?;
    let ct = hex::decode(resp.ciphertext.trim()).map_err(|_| CenterError::InvalidInput("响应密文无效".into()))?;
    let aad = format!("{}|{}|{}|{}|rpc_resp|{purpose}", group.group_id, peer.member_id, local_instance_id, req_nonce);
    verify_signature(&peer.pub_key, aad.as_bytes(), &ct, &resp.signature)?;
    let secret = load_member_secret(store, &peer.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let plain = aead_open(&channel_key, &nonce_bytes, aad.as_bytes(), &ct)?;
    serde_json::from_slice(&plain).map_err(|_| CenterError::InvalidInput("RPC 响应载荷无效".into()))
}

pub fn build_exchange_request(
    store: &Store,
    peer: &CenterMemberRecord,
    local_display_name: &str,
    local_addresses: Vec<String>,
) -> Result<ExchangeEnvelope, CenterError> {
    build_exchange_request_with_status(store, peer, local_display_name, local_addresses, None)
}

pub fn build_exchange_request_with_status(
    store: &Store,
    peer: &CenterMemberRecord,
    local_display_name: &str,
    local_addresses: Vec<String>,
    capture_status: Option<crate::center_sync::CaptureStatusSnapshot>,
) -> Result<ExchangeEnvelope, CenterError> {
    build_exchange_request_with_meta(store, peer, local_display_name, local_addresses, Vec::new(), capture_status)
}

pub fn build_exchange_request_with_meta(
    store: &Store,
    peer: &CenterMemberRecord,
    local_display_name: &str,
    local_addresses: Vec<String>,
    local_public_urls: Vec<String>,
    capture_status: Option<crate::center_sync::CaptureStatusSnapshot>,
) -> Result<ExchangeEnvelope, CenterError> {
    let _ = crate::center_sync::snapshot_local_state_into_log(store);
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let kp = load_local_keypair_matching(store, &group)?;
    let local_instance_id = store.ensure_instance_id()?;
    let secret = load_member_secret(store, &peer.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let nonce_bytes = random_bytes::<12>()?;
    let nonce_hex = hex::encode(nonce_bytes);
    let origin_kind_watermarks = crate::center_sync::local_origin_kind_watermarks(store).unwrap_or_default();
    let empty_wm = std::collections::BTreeMap::new();
    let (changes, has_more) = crate::center_sync::export_changes_for_peer(
        store,
        &peer.member_id,
        &empty_wm,
        peer.supported_kinds.as_deref(),
        crate::center_sync::DEFAULT_EXPORT_LIMIT,
    )
    .unwrap_or_default();
    let peer_introductions = build_peer_introductions(store, &group, &peer.member_id).unwrap_or_default();
    let payload = ExchangePayload {
        req_nonce: nonce_hex.clone(),
        state_seq: group.state_seq,
        state_summary: group.last_state_summary,
        acked_sender_state_seq: peer.remote_state_seq,
        display_name: sanitize_display_name(local_display_name),
        member_version: group.member_version,
        address_version: group.address_version,
        addresses: clean_addresses(local_addresses),
        public_urls: clean_addresses(local_public_urls),
        capabilities: crate::center_sync::CENTER_CAPABILITIES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        has_more,
        supported_kinds: Some(local_supported_kinds(store)),
        origin_kind_watermarks,
        acked_origin_kinds: std::collections::BTreeMap::new(),
        changes,
        gossip: crate::center_sync::build_member_gossip(store).unwrap_or_default(),
        peer_introductions,
        shared_llm_secret: crate::center_sync::load_shareable_llm_secret(store),
        capture_status,
    };
    let plain = serde_json::to_vec(&payload).map_err(|e| CenterError::Store(e.to_string()))?;
    let aad = format!("{}|{}|{}|req", group.group_id, group.local_member_id, peer.instance_id);
    let ct = aead_seal(&channel_key, &nonce_bytes, aad.as_bytes(), &plain)?;
    let signature = sign_bytes(&kp, aad.as_bytes(), &ct);
    Ok(ExchangeEnvelope {
        protocol_version: CENTER_PROTOCOL_VERSION,
        group_id: group.group_id,
        sender_member_id: group.local_member_id,
        sender_instance_id: local_instance_id,
        nonce: nonce_hex,
        ciphertext: hex::encode(ct),
        signature,
    })
}

pub fn handle_exchange_request(
    store: &Store,
    req: &ExchangeEnvelope,
    local_display_name: &str,
    local_addresses: Vec<String>,
) -> Result<ExchangeEnvelope, CenterError> {
    handle_exchange_request_with_status(store, req, local_display_name, local_addresses, None)
}

pub fn handle_exchange_request_with_status(
    store: &Store,
    req: &ExchangeEnvelope,
    local_display_name: &str,
    local_addresses: Vec<String>,
    capture_status: Option<crate::center_sync::CaptureStatusSnapshot>,
) -> Result<ExchangeEnvelope, CenterError> {
    handle_exchange_request_with_meta(store, req, local_display_name, local_addresses, Vec::new(), capture_status)
}

pub fn handle_exchange_request_with_meta(
    store: &Store,
    req: &ExchangeEnvelope,
    local_display_name: &str,
    local_addresses: Vec<String>,
    local_public_urls: Vec<String>,
    capture_status: Option<crate::center_sync::CaptureStatusSnapshot>,
) -> Result<ExchangeEnvelope, CenterError> {
    if req.protocol_version != CENTER_PROTOCOL_VERSION {
        return Err(CenterError::ProtocolMismatch(req.protocol_version));
    }
    let group = get_group(store)?.ok_or(CenterError::MemberRemoved)?;
    let kp = load_local_keypair_matching(store, &group)?;
    let local_instance_id = store.ensure_instance_id()?;
    if req.group_id != group.group_id {
        return Err(CenterError::AuthFailed("组标识不匹配".into()));
    }

    let (member_opt, inbound_token_revoked): (Option<CenterMemberRecord>, bool) = store
        .with_conn(|conn| {
            ensure_centers_schema(conn)?;
            let row = conn
                .query_row(
                    &format!("SELECT {MEMBER_SELECT_COLS} FROM center_members WHERE member_id = ?1"),
                    params![req.sender_member_id],
                    |r| {
                        let token_id: Option<i64> = r.get(5)?;
                        let m = row_to_member(r)?;
                        Ok((m, token_id))
                    },
                )
                .optional()?;
            let Some((m, token_id)) = row else {
                return Ok((None, false));
            };
            let revoked = if let Some(tid) = token_id {
                let r: Option<String> = conn
                    .query_row("SELECT revoked_at FROM tokens WHERE id = ?1", params![tid], |r| r.get(0))
                    .optional()?
                    .flatten();
                r.is_some_and(|s| !s.is_empty())
            } else {
                false
            };
            Ok((Some(m), revoked))
        })?;
    let member = member_opt.ok_or(CenterError::NotFound)?;

    if member.status == "removed" {
        return Err(CenterError::MemberRemoved);
    }
    if member.status != "active" || inbound_token_revoked {
        return Err(CenterError::TokenRevoked);
    }
    if member.instance_id != req.sender_instance_id {
        return Err(CenterError::AuthFailed("发送方实例 ID 不符".into()));
    }
    let nonce_bytes = decode_hex_fixed::<12>(&req.nonce, "nonce")?;
    let ct = hex::decode(req.ciphertext.trim()).map_err(|_| CenterError::InvalidInput("密文无效".into()))?;
    let req_aad = format!("{}|{}|{}|req", group.group_id, req.sender_member_id, local_instance_id);
    verify_signature(&member.pub_key, req_aad.as_bytes(), &ct, &req.signature)?;
    let secret = load_member_secret(store, &member.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let plain = aead_open(&channel_key, &nonce_bytes, req_aad.as_bytes(), &ct)?;
    let payload: ExchangePayload = serde_json::from_slice(&plain)
        .map_err(|_| CenterError::InvalidInput("交换载荷无效".into()))?;

    // Snapshot local state BEFORE applying incoming changes so idle polls avoid rescanning synced rows.
    let _ = crate::center_sync::snapshot_local_state_into_log(store);
    // Apply incoming gossip (removals always win), then peer introductions, LLM secret, and incremental changes.
    let _ = crate::center_sync::apply_member_gossip(store, &payload.gossip);
    let _ = apply_peer_introductions(store, &payload.peer_introductions);
    if let Some(ref llm_secret) = payload.shared_llm_secret {
        let _ = crate::center_sync::apply_shared_llm_secret(store, llm_secret);
    }
    let _ = crate::center_sync::record_peer_kind_watermarks(
        store,
        &member.member_id,
        &payload.origin_kind_watermarks,
    );
    let apply_stats = crate::center_sync::apply_incoming_changes(store, &payload.changes)?;

    let now_iso = to_iso(Utc::now());
    let clean_remote_addrs = clean_addresses(payload.addresses);
    let remote_name = sanitize_display_name(&payload.display_name);
    let update_addrs = payload.address_version > member.address_version && !clean_remote_addrs.is_empty();
    let new_addrs_json = if update_addrs {
        serde_json::to_string(&clean_remote_addrs).unwrap_or_else(|_| "[]".into())
    } else {
        serde_json::to_string(&member.addresses).unwrap_or_else(|_| "[]".into())
    };
    let next_addr_ver = if update_addrs { payload.address_version } else { member.address_version };
    let acked = payload.acked_sender_state_seq.max(member.acked_state_seq);
    let rseq = payload.state_seq.max(member.remote_state_seq);
    let rsum = if payload.state_seq >= member.remote_state_seq {
        payload.state_summary
    } else {
        member.remote_state_summary
    };
    let cap_json = payload
        .capture_status
        .as_ref()
        .and_then(|c| serde_json::to_string(c).ok());

    let supported_kinds_json = payload
        .supported_kinds
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok());
    let clean_remote_pub_urls = clean_addresses(payload.public_urls);
    let pub_urls_json = serde_json::to_string(&clean_remote_pub_urls).unwrap_or_else(|_| "[]".into());

    store.with_conn_mut_preserving_snapshot_marker(|conn| {
        conn.execute(
            "UPDATE center_members SET
                display_name = CASE WHEN ?1 <> '' THEN ?1 ELSE display_name END,
                addresses_json = ?2,
                address_version = ?3,
                member_version = MAX(member_version, ?4),
                remote_state_seq = ?5,
                remote_state_summary = ?6,
                acked_state_seq = ?7,
                last_seen_at = ?8,
                last_exchange_at = ?8,
                last_error = NULL,
                consecutive_failures = 0,
                capture_status_json = COALESCE(?9, capture_status_json),
                supported_kinds_json = COALESCE(?10, supported_kinds_json),
                public_urls_json = ?11
             WHERE member_id = ?12",
            params![
                remote_name,
                new_addrs_json,
                next_addr_ver,
                payload.member_version,
                rseq,
                rsum,
                acked,
                now_iso,
                cap_json,
                supported_kinds_json,
                pub_urls_json,
                member.member_id,
            ],
        )?;
        Ok(())
    })?;

    // Compute delta reply respecting peer's advertised `supported_kinds` (rolling upgrade safe!).
    let (reply_changes, reply_has_more) = crate::center_sync::export_changes_for_peer(
        store,
        &member.member_id,
        &payload.origin_kind_watermarks,
        payload.supported_kinds.as_deref(),
        crate::center_sync::DEFAULT_EXPORT_LIMIT,
    )
    .unwrap_or_default();
    let local_kind_wm = crate::center_sync::local_origin_kind_watermarks(store).unwrap_or_default();
    let peer_introductions = build_peer_introductions(store, &group, &member.member_id).unwrap_or_default();

    let resp_nonce_bytes = random_bytes::<12>()?;
    let resp_nonce_hex = hex::encode(resp_nonce_bytes);
    let reply = ExchangePayload {
        req_nonce: req.nonce.clone(),
        state_seq: group.state_seq,
        state_summary: group.last_state_summary,
        acked_sender_state_seq: rseq,
        display_name: sanitize_display_name(local_display_name),
        member_version: group.member_version,
        address_version: group.address_version,
        addresses: clean_addresses(local_addresses),
        public_urls: clean_addresses(local_public_urls),
        capabilities: crate::center_sync::CENTER_CAPABILITIES
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        has_more: reply_has_more,
        supported_kinds: Some(local_supported_kinds(store)),
        origin_kind_watermarks: local_kind_wm,
        acked_origin_kinds: apply_stats.acked_origin_kinds,
        changes: reply_changes,
        gossip: crate::center_sync::build_member_gossip(store).unwrap_or_default(),
        peer_introductions,
        shared_llm_secret: crate::center_sync::load_shareable_llm_secret(store),
        capture_status,
    };
    let reply_plain = serde_json::to_vec(&reply).map_err(|e| CenterError::Store(e.to_string()))?;
    let resp_aad = format!(
        "{}|{}|{}|{}|resp",
        group.group_id, group.local_member_id, member.instance_id, req.nonce
    );
    let resp_ct = aead_seal(&channel_key, &resp_nonce_bytes, resp_aad.as_bytes(), &reply_plain)?;
    let resp_sig = sign_bytes(&kp, resp_aad.as_bytes(), &resp_ct);
    Ok(ExchangeEnvelope {
        protocol_version: CENTER_PROTOCOL_VERSION,
        group_id: group.group_id,
        sender_member_id: group.local_member_id,
        sender_instance_id: local_instance_id,
        nonce: resp_nonce_hex,
        ciphertext: hex::encode(resp_ct),
        signature: resp_sig,
    })
}

pub fn apply_exchange_response(
    store: &Store,
    peer: &CenterMemberRecord,
    req_nonce: &str,
    used_address: &str,
    resp: &ExchangeEnvelope,
) -> Result<ExchangeOutcome, CenterError> {
    if resp.protocol_version != CENTER_PROTOCOL_VERSION {
        return Err(CenterError::ProtocolMismatch(resp.protocol_version));
    }
    let group = get_group(store)?.ok_or(CenterError::NotFound)?;
    let local_instance_id = store.ensure_instance_id()?;
    if resp.group_id != group.group_id
        || resp.sender_member_id != peer.member_id
        || resp.sender_instance_id != peer.instance_id
    {
        return Err(CenterError::AuthFailed("响应方成员身份与预期不符".into()));
    }
    let nonce_bytes = decode_hex_fixed::<12>(&resp.nonce, "nonce")?;
    let ct = hex::decode(resp.ciphertext.trim()).map_err(|_| CenterError::InvalidInput("响应密文无效".into()))?;
    let resp_aad = format!(
        "{}|{}|{}|{}|resp",
        group.group_id, peer.member_id, local_instance_id, req_nonce
    );
    verify_signature(&peer.pub_key, resp_aad.as_bytes(), &ct, &resp.signature)?;
    let secret = load_member_secret(store, &peer.member_id)?;
    let channel_key = decode_hex_fixed::<32>(&secret.channel_key_hex, "channel_key")?;
    let plain = aead_open(&channel_key, &nonce_bytes, resp_aad.as_bytes(), &ct)?;
    let payload: ExchangePayload = serde_json::from_slice(&plain)
        .map_err(|_| CenterError::InvalidInput("交换响应载荷无效".into()))?;
    if payload.req_nonce != req_nonce {
        return Err(CenterError::AuthFailed("响应 nonce 不匹配".into()));
    }

    // Apply incoming gossip, peer introductions, encrypted LLM secret, acked watermarks, and changes.
    let _ = crate::center_sync::apply_member_gossip(store, &payload.gossip);
    let intro_added = apply_peer_introductions(store, &payload.peer_introductions).unwrap_or(0);
    if let Some(ref llm_secret) = payload.shared_llm_secret {
        let _ = crate::center_sync::apply_shared_llm_secret(store, llm_secret);
    }
    let wm_adv1 = crate::center_sync::record_peer_kind_watermarks(
        store,
        &peer.member_id,
        &payload.acked_origin_kinds,
    )
    .unwrap_or(0);
    let wm_adv2 = crate::center_sync::record_peer_kind_watermarks(
        store,
        &peer.member_id,
        &payload.origin_kind_watermarks,
    )
    .unwrap_or(0);
    let apply_stats = crate::center_sync::apply_incoming_changes(store, &payload.changes)?;

    let now_iso = to_iso(Utc::now());
    let clean_remote_addrs = clean_addresses(payload.addresses);
    let update_addrs = payload.address_version > peer.address_version && !clean_remote_addrs.is_empty();
    let new_addrs_json = if update_addrs {
        serde_json::to_string(&clean_remote_addrs).unwrap_or_else(|_| "[]".into())
    } else {
        serde_json::to_string(&peer.addresses).unwrap_or_else(|_| "[]".into())
    };
    let next_addr_ver = if update_addrs { payload.address_version } else { peer.address_version };
    let rseq = payload.state_seq.max(peer.remote_state_seq);
    let acked = payload.acked_sender_state_seq.max(peer.acked_state_seq);
    let rsum = if payload.state_seq >= peer.remote_state_seq {
        payload.state_summary
    } else {
        peer.remote_state_summary.clone()
    };
    let clean_used = used_address.trim().trim_end_matches('/');
    let remote_name = sanitize_display_name(&payload.display_name);
    let cap_json = payload
        .capture_status
        .as_ref()
        .and_then(|c| serde_json::to_string(c).ok());
    let supported_kinds_changed = payload.supported_kinds.is_some()
        && payload.supported_kinds != peer.supported_kinds;
    let next_supported_kinds = payload
        .supported_kinds
        .clone()
        .or_else(|| peer.supported_kinds.clone());
    let supported_kinds_json = payload
        .supported_kinds
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok());
    let clean_remote_pub_urls = clean_addresses(payload.public_urls);
    let pub_urls_json = serde_json::to_string(&clean_remote_pub_urls).unwrap_or_else(|_| "[]".into());

    store.with_conn_mut_preserving_snapshot_marker(|conn| {
        conn.execute(
            "UPDATE center_members SET
                display_name = CASE WHEN ?1 <> '' THEN ?1 ELSE display_name END,
                addresses_json = ?2,
                address_version = ?3,
                member_version = MAX(member_version, ?4),
                active_address = ?5,
                remote_state_seq = ?6,
                remote_state_summary = ?7,
                acked_state_seq = ?8,
                last_seen_at = ?9,
                last_exchange_at = ?9,
                last_error = NULL,
                consecutive_failures = 0,
                capture_status_json = COALESCE(?10, capture_status_json),
                supported_kinds_json = COALESCE(?11, supported_kinds_json),
                public_urls_json = ?12
             WHERE member_id = ?13",
            params![
                remote_name,
                new_addrs_json,
                next_addr_ver,
                payload.member_version,
                clean_used,
                rseq,
                rsum,
                acked,
                now_iso,
                cap_json,
                supported_kinds_json,
                pub_urls_json,
                peer.member_id,
            ],
        )?;
        Ok(())
    })?;

    let outgoing_more = crate::center_sync::pending_count_for_peer_kinds(
        store,
        &peer.member_id,
        next_supported_kinds.as_deref(),
    )
    .unwrap_or(0)
        > 0;
    let progressed = apply_stats.applied > 0 || wm_adv1 > 0 || wm_adv2 > 0 || supported_kinds_changed || intro_added > 0;
    Ok(ExchangeOutcome {
        member_id: peer.member_id.clone(),
        instance_id: peer.instance_id.clone(),
        remote_state_seq: rseq,
        acked_state_seq: acked,
        applied_changes: apply_stats.applied,
        has_more: payload.has_more || outgoing_more,
        progressed,
    })
}

pub fn mark_address_rejected(store: &Store, member_id: &str, bad_addr: &str, err: &str) -> Result<(), CenterError> {
    let clean_bad = bad_addr.trim().trim_end_matches('/').to_string();
    store.with_conn_mut_preserving_snapshot_marker(|conn| {
        ensure_centers_schema(conn)?;
        let row: Option<(String, Option<String>)> = conn
            .query_row(
                "SELECT rejected_addresses_json, active_address FROM center_members WHERE member_id = ?1",
                params![member_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((rej_raw, active)) = row {
            let mut rej: Vec<String> = serde_json::from_str(&rej_raw).unwrap_or_default();
            if !rej.contains(&clean_bad) {
                rej.push(clean_bad.clone());
            }
            let next_active = active.filter(|a| a.trim_end_matches('/') != clean_bad);
            conn.execute(
                "UPDATE center_members SET rejected_addresses_json = ?1, active_address = ?2, last_error = ?3 WHERE member_id = ?4",
                params![serde_json::to_string(&rej).unwrap_or_else(|_| "[]".into()), next_active, err, member_id],
            )?;
        }
        Ok(())
    })?;
    Ok(())
}

pub fn record_exchange_failure(store: &Store, member_id: &str, err: &str) -> Result<(), CenterError> {
    store.with_conn_mut_preserving_snapshot_marker(|conn| {
        ensure_centers_schema(conn)?;
        conn.execute(
            "UPDATE center_members SET consecutive_failures = consecutive_failures + 1, last_error = ?1 WHERE member_id = ?2 AND status = 'active'",
            params![err, member_id],
        )?;
        Ok(())
    })?;
    Ok(())
}

pub fn mark_member_status(store: &Store, member_id: &str, status: &str, err: Option<&str>) -> Result<(), CenterError> {
    let clean_status = if matches!(status, "active" | "removed" | "auth_revoked") {
        status
    } else {
        return Err(CenterError::InvalidInput("无效成员状态".into()));
    };
    let now = to_iso(Utc::now());
    store.with_conn_mut_preserving_snapshot_marker(|conn| {
        ensure_centers_schema(conn)?;
        conn.execute(
            "UPDATE center_members SET status = ?1, last_error = ?2, removed_at = CASE WHEN ?1 = 'removed' THEN ?3 ELSE removed_at END WHERE member_id = ?4",
            params![clean_status, err, now, member_id],
        )?;
        Ok(())
    })?;
    Ok(())
}

pub fn update_member_addresses(
    store: &Store,
    member_id: &str,
    new_urls: Vec<String>,
) -> Result<CenterMemberRecord, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let cleaned = clean_addresses(new_urls);
    if cleaned.is_empty() {
        return Err(CenterError::InvalidInput(
            "至少需要一个 HTTPS 或可信局域网 IP 的 HTTP 地址".into(),
        ));
    }
    store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT addresses_json, rejected_addresses_json FROM center_members WHERE member_id = ?1",
                params![member_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((cur_raw, rej_raw)) = row else {
            return Err(StoreError::InvalidKind("center:not_found".into()));
        };
        let mut merged = cleaned.clone();
        let existing: Vec<String> = serde_json::from_str(&cur_raw).unwrap_or_default();
        for u in existing {
            if !merged.contains(&u) {
                merged.push(u);
            }
        }
        // Explicitly supplied addresses clear prior rejection so permanent IP changes recover cleanly.
        let mut rejected: Vec<String> = serde_json::from_str(&rej_raw).unwrap_or_default();
        rejected.retain(|r| !cleaned.iter().any(|c| c == r));
        tx.execute(
            "UPDATE center_members SET
                addresses_json = ?1,
                rejected_addresses_json = ?2,
                active_address = ?3,
                consecutive_failures = 0,
                last_error = NULL
             WHERE member_id = ?4",
            params![
                serde_json::to_string(&merged).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&rejected).unwrap_or_else(|_| "[]".into()),
                cleaned.first().cloned(),
                member_id
            ],
        )?;
        tx.commit()?;
        Ok(())
    }).map_err(|e| match e {
        StoreError::InvalidKind(ref k) if k == "center:not_found" => CenterError::NotFound,
        other => CenterError::from(other),
    })?;
    list_members(store)?
        .into_iter()
        .find(|m| m.member_id == member_id)
        .ok_or(CenterError::NotFound)
}

pub fn remove_member(store: &Store, member_id: &str) -> Result<bool, CenterError> {
    if store.read_only {
        return Err(CenterError::ReadOnly);
    }
    let now = to_iso(Utc::now());
    let (removed, secret_ref) = store.with_conn_mut(|conn| {
        ensure_centers_schema(conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(Option<i64>, Option<String>)> = tx
            .query_row(
                "SELECT inbound_token_id, secret_ref FROM center_members WHERE member_id = ?1 AND status <> 'removed'",
                params![member_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((token_id, secret_ref)) = row else {
            return Ok((false, None));
        };
        if let Some(tid) = token_id {
            let _ = revoke_identity(&tx, tid)?;
        }
        tx.execute(
            "UPDATE center_members SET status = 'removed', removed_at = ?1, inbound_token_id = NULL, secret_ref = NULL WHERE member_id = ?2",
            params![now, member_id],
        )?;
        tx.execute(
            "UPDATE center_group SET member_version = member_version + 1, updated_at = ?1 WHERE id = 1",
            params![now],
        )?;
        tx.commit()?;
        Ok((true, secret_ref))
    })?;
    if let Some(sref) = secret_ref {
        remove_secret_file(store, &sref);
    } else {
        remove_secret_file(store, &format!("member-{member_id}.json"));
    }
    // Remove pairwise intro keys involving the removed member so it is never re-introduced.
    if let Ok(dir) = secrets_dir(store, false) {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with("intro-") && name.ends_with(".json") && name.contains(member_id) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Principal;

    fn temp_store(label: &str) -> (PathBuf, Store) {
        let mut b = [0u8; 6];
        SystemRandom::new().fill(&mut b).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "memobaton-centers-test-{label}-{}-{}",
            std::process::id(),
            hex::encode(b)
        ));
        fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir, false).unwrap();
        (dir, store)
    }

    #[test]
    fn invite_preview_claim_exchange_and_tamper_rejection() {
        let (dir_a, store_a) = temp_store("a");
        let (dir_b, store_b) = temp_store("b");

        let invite = create_center_invite(&store_a, "http://192.168.1.10:8766", "Hub A", None).unwrap();
        let parsed = parse_center_invite_url(&invite.url).unwrap();
        assert_eq!(parsed.base_url, "http://192.168.1.10:8766");

        // Preview verifies Ed25519 signature without consuming invite.
        let prev_req = build_invite_preview_request(&parsed).unwrap();
        let prev_resp = handle_invite_preview(&store_a, &prev_req).unwrap();
        verify_invite_preview_response(&parsed, &prev_req.challenge, &prev_resp).unwrap();

        // Wrong challenge fails verification.
        assert!(verify_invite_preview_response(&parsed, "deadbeef", &prev_resp).is_err());

        // Claim encrypts credentials and mints strictly scoped token.
        let pending = build_encrypted_claim(&store_b, &parsed, "Hub B", vec![]).unwrap();
        let claim_out = handle_invite_claim(
            &store_a,
            &pending.request,
            "Hub A",
            vec!["http://192.168.1.10:8766".into()],
        )
        .unwrap();
        let peer_a = accept_claim_response(&store_b, &parsed, &pending, &claim_out.response).unwrap();
        assert_eq!(peer_a.status, "active");

        // Reusing claimed invite fails.
        let pending2 = build_encrypted_claim(&store_b, &parsed, "Hub B", vec![]).unwrap();
        assert!(matches!(
            handle_invite_claim(&store_a, &pending2.request, "Hub A", vec![]),
            Err(CenterError::AlreadyClaimed)
        ));

        // Bidirectional state exchange round-trip.
        assert!(bump_local_state_if_joined(&store_a, "note-a").unwrap());
        assert!(bump_local_state_if_joined(&store_b, "note-b").unwrap());
        let env_req = build_exchange_request(&store_b, &peer_a, "Hub B", vec![]).unwrap();
        let env_resp = handle_exchange_request(
            &store_a,
            &env_req,
            "Hub A",
            vec!["http://192.168.1.10:8766".into()],
        )
        .unwrap();
        let outcome = apply_exchange_response(
            &store_b,
            &peer_a,
            &env_req.nonce,
            "http://192.168.1.10:8766",
            &env_resp,
        )
        .unwrap();
        assert_eq!(outcome.remote_state_seq, 1);

        let members_a = list_members(&store_a).unwrap();
        assert_eq!(members_a[0].remote_state_seq, 1);

        // Tampered ciphertext rejected.
        let mut bad_req = env_req.clone();
        bad_req.ciphertext = format!("ff{}", &bad_req.ciphertext[2..]);
        assert!(handle_exchange_request(&store_a, &bad_req, "Hub A", vec![]).is_err());

        // Removal revokes inbound token and stops further exchange.
        assert!(remove_member(&store_a, &members_a[0].member_id).unwrap());
        assert!(matches!(
            handle_exchange_request(&store_a, &env_req, "Hub A", vec![]),
            Err(CenterError::MemberRemoved)
        ));

        let _ = fs::remove_dir_all(&dir_a);
        let _ = fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn detached_backup_copy_refuses_impersonation() {
        let (dir_a, store_a) = temp_store("detach-src");
        let _ = create_center_invite(&store_a, "http://192.168.1.10:8766", "Hub A", None).unwrap();
        assert!(!is_detached_backup_copy(&store_a));

        // Remove .sync_secrets to simulate DB restored/copied to another machine.
        fs::remove_dir_all(dir_a.join(SYNC_SECRETS_DIR)).unwrap();
        assert!(is_detached_backup_copy(&store_a));
        assert!(list_active_members(&store_a).unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir_a);
    }

    #[test]
    fn center_exchange_scope_grants_zero_permissions() {
        let p = Principal {
            id: 42,
            name: "center-1".into(),
            scopes: vec![CENTER_EXCHANGE_SCOPE.into()],
            client: "center-member".into(),
            allowed_sources: None,
        };
        assert!(!p.is_owner());
        assert!(!p.can_admin());
        assert!(!p.can_read_projects());
        assert!(!p.can_write_projects());
        assert!(!p.can_read_activity());
        assert!(!p.can_write_activity());
        assert!(!p.can_read_profile());
        assert!(!p.can_write_profile());
        assert!(!p.can_read_commitments());
        assert!(!p.can_write_commitments());
        assert!(!p.can_read_transcripts());
    }
}
