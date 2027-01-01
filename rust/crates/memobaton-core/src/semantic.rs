//! Semantic / hybrid vector search with isolated embedding configuration,
//! consent gating, lazy unloading, deletion filtering, and RRF fusion.

use crate::llm::is_loopback_host;
use crate::store::{to_iso, Store, StoreError};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const KV_SEMANTIC_CONFIG: &str = "semantic.config.v1";
pub const DEFAULT_EMBEDDING_TIMEOUT_SECS: u64 = 30;
pub const MAX_EMBED_DIMS: usize = 65_536;
pub const DEFAULT_RRF_K: f32 = 60.0;
pub const DEFAULT_MIN_SCORE: f32 = 0.50;
pub const DEFAULT_BATCH_SIZE: usize = 32;

fn default_min_score() -> f32 {
    DEFAULT_MIN_SCORE
}

/// Independent embedding configuration stored in `app_kv` under [`KV_SEMANTIC_CONFIG`].
/// API keys are never persisted in SQLite; they live in `.secrets/embed-<uuid>` files.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct EmbeddingConfig {
    #[serde(default)]
    pub enabled: bool,
    /// `"openai_compat"` | `"ollama"` | `"local_onnx"` | `"host_injected"`
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default = "default_min_score")]
    pub min_score: f32,
    #[serde(default)]
    pub cloud_consent: bool,
    #[serde(default, skip_serializing)]
    pub api_key: String,
}

impl Default for EmbeddingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: String::new(),
            base_url: String::new(),
            model: String::new(),
            min_score: DEFAULT_MIN_SCORE,
            cloud_consent: false,
            api_key: String::new(),
        }
    }
}

impl std::fmt::Debug for EmbeddingConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddingConfig")
            .field("enabled", &self.enabled)
            .field("provider", &self.provider)
            .field("base_url", &self.effective_base_url())
            .field("model", &self.model)
            .field("min_score", &self.min_score)
            .field("cloud_consent", &self.cloud_consent)
            .field("has_api_key", &!self.api_key.trim().is_empty())
            .finish()
    }
}

impl EmbeddingConfig {
    pub fn normalized_provider(&self) -> String {
        self.provider.trim().to_ascii_lowercase()
    }

    pub fn effective_base_url(&self) -> String {
        let trimmed = self.base_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.normalized_provider().as_str() {
            "ollama" => "http://127.0.0.1:11434/v1".to_string(),
            _ => String::new(),
        }
    }

    pub fn requires_cloud_consent(&self) -> bool {
        let provider = self.normalized_provider();
        if provider == "host_injected" || provider == "local_onnx" || provider.is_empty() {
            return false;
        }
        let base = self.effective_base_url();
        !base.is_empty() && !is_loopback_endpoint(&base)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.min_score.is_finite() || !(-1.0..=1.0).contains(&self.min_score) {
            return Err("向量相似度阈值 min_score 必须在 [-1.0, 1.0] 范围内".into());
        }
        if self.api_key.contains(['\r', '\n', '\0']) {
            return Err("向量模型密钥格式无效".into());
        }
        if !self.enabled {
            return Ok(());
        }
        let provider = self.normalized_provider();
        if provider.is_empty() && self.model.is_empty() && self.base_url.is_empty()
            && self.api_key.is_empty() && !self.cloud_consent
        {
            return Ok(()); // Unbound local discovery, with an optional threshold preference.
        }
        if !matches!(
            provider.as_str(),
            "openai_compat" | "ollama" | "local_onnx" | "host_injected"
        ) {
            return Err(
                "不支持的向量模型提供方，仅支持 openai_compat / ollama / local_onnx / host_injected".into(),
            );
        }
        if provider == "host_injected" || provider == "local_onnx" {
            return Ok(());
        }
        if self.model.trim().is_empty() {
            return Err("向量模型名称不能为空".into());
        }
        let base = self.effective_base_url();
        let url = reqwest::Url::parse(&base).map_err(|_| "向量服务地址无效".to_string())?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(
                "向量服务地址格式无效（仅支持无认证参数和查询串的 http/https 地址）".into(),
            );
        }
        if !is_loopback_endpoint(&base) && !self.cloud_consent {
            return Err("使用非本机向量模型前需要明确同意 (cloud_consent)".into());
        }
        Ok(())
    }

    pub fn sanitized_view(&self) -> serde_json::Value {
        serde_json::json!({
            "enabled": self.enabled,
            "provider": self.provider,
            "base_url": self.effective_base_url(),
            "model": self.model,
            "min_score": self.min_score,
            "cloud_consent": self.cloud_consent,
            "has_api_key": !self.api_key.trim().is_empty(),
            "requires_cloud_consent": self.requires_cloud_consent(),
        })
    }
}

/// How to update the separately stored embedding API key when saving config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiKeyUpdate {
    /// Keep existing secret if and only if provider and canonical base URL still match.
    Keep,
    /// Replace secret with the given key (empty/whitespace clears it).
    Set(String),
    /// Explicitly remove any stored secret.
    Clear,
}

#[derive(Serialize, Deserialize)]
struct SavedEmbeddingConfig {
    #[serde(flatten)]
    cfg: EmbeddingConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret_id: Option<String>,
}

// Separate secret file store matching `crate::llm::secrets` (since `llm::secrets` is module-private).
mod embed_secrets {
    use super::EmbeddingConfig;
    use crate::store::{generate_uuid_v4, Store, StoreError};
    use std::{fs, io::Write, path::PathBuf};

    fn secret_path(store: &Store, id: &str, create: bool) -> Result<PathBuf, StoreError> {
        if id.len() != 36 || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(StoreError::Io("向量模型凭据引用无效".into()));
        }
        let dir = store.db_path.with_file_name(".secrets");
        if create {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(e) = builder.create(&dir) {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.into());
                }
            }
        }
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() {
            return Err(StoreError::Io("向量模型凭据目录无效".into()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.mode() & 0o077 != 0 || meta.uid() != store.db_path.metadata()?.uid() {
                return Err(StoreError::Io(
                    "向量模型凭据目录权限过宽或所有者不符".into(),
                ));
            }
        }
        Ok(dir.join(format!("embed-{id}")))
    }

    pub(super) fn write(store: &Store, cfg: &EmbeddingConfig) -> Result<String, StoreError> {
        let id = generate_uuid_v4();
        let file = secret_path(store, &id, true)?;
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // Bind secret to exact provider + effective_base_url so tampered DB rows cannot redirect keys.
        let data = serde_json::to_vec(&(
            cfg.normalized_provider(),
            cfg.effective_base_url(),
            cfg.api_key.trim(),
        ))
        .map_err(|_| StoreError::Io("向量模型凭据编码失败".into()))?;
        #[cfg(windows)]
        let data = dpapi(&data, true)?;
        let mut handle = options.create_new(true).write(true).open(&file)?;
        let result = (|| {
            handle.write_all(&data)?;
            handle.sync_all()?;
            drop(handle);
            #[cfg(unix)]
            fs::File::open(file.parent().unwrap())?.sync_all()?;
            let key = read(store, &id, cfg)?;
            if key != cfg.api_key.trim() {
                return Err(StoreError::Io("向量模型凭据写入校验失败".into()));
            }
            Ok(id)
        })();
        if result.is_err() {
            let _ = fs::remove_file(file);
        }
        result
    }

    pub(super) fn read(
        store: &Store,
        id: &str,
        cfg: &EmbeddingConfig,
    ) -> Result<String, StoreError> {
        let file = secret_path(store, id, false)?;
        let meta = file.symlink_metadata()?;
        if !meta.is_file() {
            return Err(StoreError::Io("向量模型凭据文件无效".into()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.mode() & 0o077 != 0 || meta.uid() != store.db_path.metadata()?.uid() {
                return Err(StoreError::Io("向量模型凭据权限过宽或所有者不符".into()));
            }
        }
        let data = fs::read(file)?;
        #[cfg(windows)]
        let data = dpapi(&data, false)?;
        let (provider, url, key): (String, String, String) =
            serde_json::from_slice(&data).map_err(|_| StoreError::Io("向量模型凭据损坏".into()))?;
        if provider != cfg.normalized_provider()
            || url != cfg.effective_base_url()
            || key.trim().is_empty()
        {
            return Err(StoreError::Io("向量模型凭据与目标不符".into()));
        }
        Ok(key)
    }

    pub(super) fn remove(store: &Store, id: &str) -> Result<(), StoreError> {
        if !store.db_path.with_file_name(".secrets").try_exists()? {
            return Ok(());
        }
        match fs::remove_file(secret_path(store, id, false)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    #[cfg(windows)]
    fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, StoreError> {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
        let input = CRYPT_INTEGER_BLOB {
            cbData: data
                .len()
                .try_into()
                .map_err(|_| StoreError::Io("向量模型凭据过大".into()))?,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: DPAPI borrows input for this call only; copy output and free via LocalFree.
        unsafe {
            let ok = if protect {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            };
            if ok == 0 || output.pbData.is_null() {
                return Err(std::io::Error::last_os_error().into());
            }
            let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(output.pbData.cast());
            Ok(bytes)
        }
    }
}

static SEMANTIC_CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn is_loopback_endpoint(raw_url: &str) -> bool {
    reqwest::Url::parse(raw_url.trim()).ok().is_some_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(is_loopback_host)
    })
}

fn canonical_endpoint_key(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed
            .host_str()
            .map(|h| h.to_ascii_lowercase())
            .unwrap_or_default();
        let port = parsed
            .port_or_known_default()
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let path = parsed.path().trim_end_matches('/');
        return Some(format!("{scheme}://{host}{port}{path}"));
    }
    Some(trimmed.trim_end_matches('/').to_string())
}

fn normalize_embeddings_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/embeddings") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/embeddings")
    }
}

fn decode_saved_config(raw: &str) -> Result<SavedEmbeddingConfig, StoreError> {
    serde_json::from_str(raw)
        .map_err(|_| StoreError::Io("向量模型配置损坏，请重新配置或停用".into()))
}

/// Ensure `semantic_vectors` table and its lookup indexes exist.
pub fn ensure_semantic_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS semantic_vectors (
            kind TEXT NOT NULL CHECK(kind IN ('memory','segment','material')),
            ref_id TEXT NOT NULL,
            scope TEXT NOT NULL DEFAULT '',
            source TEXT NOT NULL DEFAULT '',
            model_signature TEXT NOT NULL,
            dims INTEGER NOT NULL,
            content_hash TEXT NOT NULL,
            vector_blob BLOB NOT NULL,
            user_vector_blob BLOB,
            updated_at TEXT NOT NULL,
            PRIMARY KEY(kind, ref_id)
        );
        CREATE INDEX IF NOT EXISTS semantic_vectors_model_kind
            ON semantic_vectors(model_signature, kind);
        CREATE INDEX IF NOT EXISTS semantic_vectors_scope_kind
            ON semantic_vectors(scope, kind);",
    )?;
    // The combined material vector remains usable for dialogue. The separate
    // user-only vector prevents an assistant's claim from matching user intent.
    if !conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('semantic_vectors') WHERE name='user_vector_blob')", [], |r| r.get::<_, bool>(0))? {
        conn.execute("ALTER TABLE semantic_vectors ADD COLUMN user_vector_blob BLOB", [])?;
    }
    Ok(())
}

/// Load independent embedding config (resolving any separately stored API key).
pub fn load_embedding_config(store: &Store) -> Result<EmbeddingConfig, StoreError> {
    let Some(raw) = store.get_kv(KV_SEMANTIC_CONFIG)? else {
        return Ok(EmbeddingConfig::default());
    };
    if raw.is_empty() {
        return Ok(EmbeddingConfig::default());
    }
    let SavedEmbeddingConfig { mut cfg, secret_id } = decode_saved_config(&raw)?;
    if !cfg.api_key.is_empty() {
        return Err(StoreError::Io("向量模型凭据未隔离，请重新保存配置".into()));
    }
    if let Some(id) = secret_id {
        cfg.api_key = embed_secrets::read(store, &id, &cfg)?;
    }
    Ok(cfg)
}

/// Save embedding config into `app_kv` without ever storing plaintext API keys in SQLite.
pub fn save_embedding_config(
    store: &Store,
    cfg: &EmbeddingConfig,
    api_key_update: ApiKeyUpdate,
) -> Result<(), StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let _guard = SEMANTIC_CONFIG_LOCK.lock().unwrap();
    let previous = store
        .get_kv(KV_SEMANTIC_CONFIG)?
        .filter(|s| !s.is_empty())
        .and_then(|s| decode_saved_config(&s).ok());

    let mut next = cfg.clone();
    next.api_key = String::new();
    next.provider = next.provider.trim().to_string();
    next.base_url = next.base_url.trim().to_string();
    next.model = next.model.trim().to_string();

    let (resolved_key, reuse_secret_id) = match api_key_update {
        ApiKeyUpdate::Clear => (String::new(), None),
        ApiKeyUpdate::Set(k) => {
            let trimmed = k.trim().to_string();
            (trimmed, None)
        }
        ApiKeyUpdate::Keep => {
            let can_reuse = previous.as_ref().is_some_and(|prev| {
                prev.secret_id.is_some()
                    && !prev.cfg.normalized_provider().is_empty()
                    && prev.cfg.normalized_provider() == next.normalized_provider()
                    && canonical_endpoint_key(&prev.cfg.effective_base_url())
                        == canonical_endpoint_key(&next.effective_base_url())
                    && canonical_endpoint_key(&next.effective_base_url()).is_some()
            });
            if can_reuse {
                let prev = previous.as_ref().unwrap();
                let id = prev.secret_id.clone().unwrap();
                // Verify target matches exact stored binding before keeping reference.
                if let Ok(key) = embed_secrets::read(store, &id, &next) {
                    (key, Some(id))
                } else {
                    (String::new(), None)
                }
            } else {
                (String::new(), None)
            }
        }
    };

    next.api_key = resolved_key;
    next.validate().map_err(StoreError::Io)?;

    let mut newly_written_secret: Option<String> = None;
    let secret_id = if let Some(existing_id) = reuse_secret_id {
        Some(existing_id)
    } else if !next.api_key.trim().is_empty() {
        let id = embed_secrets::write(store, &next)?;
        newly_written_secret = Some(id.clone());
        Some(id)
    } else {
        None
    };

    let saved = SavedEmbeddingConfig {
        cfg: EmbeddingConfig {
            api_key: String::new(),
            ..next
        },
        secret_id: secret_id.clone(),
    };
    let raw =
        serde_json::to_string(&saved).map_err(|_| StoreError::Io("向量模型配置编码失败".into()))?;
    if let Err(e) = store.set_kv(KV_SEMANTIC_CONFIG, &raw) {
        if let Some(id) = newly_written_secret {
            let _ = embed_secrets::remove(store, &id);
        }
        return Err(e);
    }

    // Delete old secret file if replaced or cleared.
    if let Some(prev_id) = previous.and_then(|p| p.secret_id) {
        if secret_id.as_deref() != Some(prev_id.as_str()) {
            let _ = embed_secrets::remove(store, &prev_id);
        }
    }
    Ok(())
}

/// Disable semantic embedding without affecting generative LLM config.
/// Deletes any stored embedding API secret to prevent accidental reuse.
pub fn disable_embedding_config(store: &Store) -> Result<(), StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let _guard = SEMANTIC_CONFIG_LOCK.lock().unwrap();
    let previous = store
        .get_kv(KV_SEMANTIC_CONFIG)?
        .filter(|s| !s.is_empty())
        .and_then(|s| decode_saved_config(&s).ok());
    let mut cfg = previous.as_ref().map(|p| p.cfg.clone()).unwrap_or_default();
    cfg.enabled = false;
    cfg.cloud_consent = false;
    cfg.api_key = String::new();
    let saved = SavedEmbeddingConfig {
        cfg,
        secret_id: None,
    };
    let raw =
        serde_json::to_string(&saved).map_err(|_| StoreError::Io("向量模型配置编码失败".into()))?;
    store.set_kv(KV_SEMANTIC_CONFIG, &raw)?;
    if let Some(prev_id) = previous.and_then(|p| p.secret_id) {
        embed_secrets::remove(store, &prev_id)?;
    }
    Ok(())
}

/// Provider abstraction for local, host-injected, or OpenAI-compatible embedding backends.
pub trait EmbeddingProvider: Send + Sync {
    fn name(&self) -> &str;
    fn model_signature(&self) -> String;
    fn is_available(&self) -> bool;
    fn is_loaded(&self) -> bool;
    fn unload(&self);
    fn asset_bytes(&self) -> u64;
    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String>;
}

/// Honest default provider when no embedding endpoint or local model is configured/installed.
#[derive(Debug, Default)]
pub struct UnconfiguredEmbeddingProvider;

impl EmbeddingProvider for UnconfiguredEmbeddingProvider {
    fn name(&self) -> &str {
        "unconfigured"
    }

    fn model_signature(&self) -> String {
        "unconfigured".to_string()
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

    fn embed(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        Err("未配置向量检索模型".into())
    }
}

/// Local ONNX Runtime embedding provider (no Ollama or cloud endpoint required).
pub struct LocalOnnxEmbeddingProvider {
    inner: crate::onnx_embed::LocalOnnxEmbedder,
}

impl LocalOnnxEmbeddingProvider {
    pub fn discover(data_dir: Option<&std::path::Path>) -> Option<Self> {
        let ort_lib = crate::sherpa::find_onnxruntime_library_with_data_dir(data_dir)?;
        let (model_path, vocab_path, model_name) =
            crate::onnx_embed::discover_local_onnx_semantic_model(data_dir)?;
        if !crate::onnx_embed::is_onnx_embedder_compatible(&model_path, &vocab_path) {
            return None;
        }
        Some(Self {
            inner: crate::onnx_embed::LocalOnnxEmbedder::new(
                model_path,
                vocab_path,
                model_name,
                ort_lib,
            ),
        })
    }
}

impl EmbeddingProvider for LocalOnnxEmbeddingProvider {
    fn name(&self) -> &str {
        "local_onnx"
    }

    fn model_signature(&self) -> String {
        let model_len = std::fs::metadata(self.inner.model_path())
            .map(|m| m.len())
            .unwrap_or(0);
        format!("local_onnx:{}:{model_len}", self.inner.model_name())
    }

    fn is_available(&self) -> bool {
        crate::onnx_embed::is_onnx_embedder_compatible(
            self.inner.model_path(),
            self.inner.vocab_path(),
        ) && self.inner.ort_lib_path().is_file()
    }

    fn is_loaded(&self) -> bool {
        self.inner.is_loaded()
    }

    fn unload(&self) {
        self.inner.unload();
    }

    fn asset_bytes(&self) -> u64 {
        let m = std::fs::metadata(self.inner.model_path())
            .map(|x| x.len())
            .unwrap_or(0);
        let v = std::fs::metadata(self.inner.vocab_path())
            .map(|x| x.len())
            .unwrap_or(0);
        m.saturating_add(v)
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        let vecs = self.inner.embed_texts(texts)?;
        normalize_and_validate_vectors(vecs, texts.len())
    }
}

/// Validate embedding batch output and L2-normalize every vector.
/// Rejects count mismatch, empty vectors, mismatched dimensions, NaN/Inf, and zero-norm rows.
pub fn normalize_and_validate_vectors(
    vectors: Vec<Vec<f32>>,
    expected_count: usize,
) -> Result<Vec<Vec<f32>>, String> {
    if vectors.len() != expected_count {
        return Err(format!(
            "向量数量不匹配: expected {expected_count}, got {}",
            vectors.len()
        ));
    }
    if vectors.is_empty() {
        return Ok(Vec::new());
    }
    let dims = vectors[0].len();
    if dims == 0 || dims > MAX_EMBED_DIMS {
        return Err(format!("向量维度无效: {dims}"));
    }
    let mut normalized = Vec::with_capacity(vectors.len());
    for (idx, mut row) in vectors.into_iter().enumerate() {
        if row.len() != dims {
            return Err(format!(
                "向量维度不一致 (row {idx}): expected {dims}, got {}",
                row.len()
            ));
        }
        let mut sq_sum = 0.0f64;
        for &v in &row {
            if !v.is_finite() {
                return Err(format!("向量包含非法数值 NaN/Inf (row {idx})"));
            }
            sq_sum += (v as f64) * (v as f64);
        }
        if !sq_sum.is_finite() || sq_sum <= 0.0 {
            return Err(format!("向量为零向量 (row {idx})"));
        }
        let norm = sq_sum.sqrt();
        for v in &mut row {
            *v = ((*v as f64) / norm) as f32;
        }
        normalized.push(row);
    }
    Ok(normalized)
}

struct CompatClientState {
    loaded: bool,
    client: Option<reqwest::Client>,
}

/// OpenAI-compatible HTTP `/embeddings` provider (also supports local Ollama `/v1`).
pub struct OpenAiCompatEmbeddingProvider {
    provider_name: String,
    endpoint: String,
    model: String,
    api_key: Option<String>,
    cloud_consent: bool,
    timeout: Duration,
    state: Mutex<CompatClientState>,
    available: AtomicBool,
}

impl OpenAiCompatEmbeddingProvider {
    pub fn from_config(cfg: &EmbeddingConfig) -> Result<Self, String> {
        cfg.validate()?;
        let provider = cfg.normalized_provider();
        if !matches!(provider.as_str(), "openai_compat" | "ollama") {
            return Err(format!("无法为提供方 `{provider}` 创建 HTTP 向量客户端"));
        }
        let base = cfg.effective_base_url();
        if base.is_empty() {
            return Err("向量服务地址为空".into());
        }
        if !is_loopback_endpoint(&base) && !cfg.cloud_consent {
            return Err("使用非本机向量模型前需要明确同意 (cloud_consent)".into());
        }
        let api_key = {
            let trimmed = cfg.api_key.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        Ok(Self {
            provider_name: provider,
            endpoint: normalize_embeddings_url(&base),
            model: cfg.model.trim().to_string(),
            api_key,
            cloud_consent: cfg.cloud_consent,
            timeout: Duration::from_secs(DEFAULT_EMBEDDING_TIMEOUT_SECS),
            state: Mutex::new(CompatClientState {
                loaded: false,
                client: None,
            }),
            available: AtomicBool::new(true),
        })
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn build_client(&self) -> Result<reqwest::Client, String> {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(self.timeout)
            .build()
            .map_err(|e| format!("无法创建向量 HTTP 客户端: {e}"))
    }

    fn ensure_consent(&self) -> Result<(), String> {
        if !is_loopback_endpoint(&self.endpoint) && !self.cloud_consent {
            return Err("使用非本机向量模型前需要明确同意 (cloud_consent)".into());
        }
        Ok(())
    }

    fn cached_client(&self) -> Result<reqwest::Client, String> {
        let mut st = self.state.lock().unwrap();
        if let Some(c) = st.client.as_ref() {
            return Ok(c.clone());
        }
        let client = self.build_client()?;
        st.client = Some(client.clone());
        st.loaded = true;
        Ok(client)
    }

    async fn send_embeddings(
        &self,
        client: reqwest::Client,
        texts: &[String],
    ) -> Result<Vec<Vec<f32>>, String> {
        self.ensure_consent()?;
        let payload = serde_json::json!({
            "model": self.model,
            "input": texts,
        });
        let mut req = client.post(&self.endpoint).json(&payload);
        if let Some(key) = &self.api_key {
            req = req.bearer_auth(key);
        }
        let resp = req.send().await.map_err(|e| format!("向量请求失败: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("读取向量响应失败: {e}"))?;
        if !status.is_success() {
            return Err(format!("向量接口返回 HTTP {status}"));
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| format!("向量响应不是有效 JSON: {e}"))?;
        let data = parsed
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "向量响应缺少 data 数组".to_string())?;
        let mut indexed: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
        for (pos, item) in data.iter().enumerate() {
            let idx = item
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(pos);
            let arr = item
                .get("embedding")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "向量响应项缺少 embedding 数组".to_string())?;
            let mut vec = Vec::with_capacity(arr.len());
            for x in arr {
                let f = x
                    .as_f64()
                    .ok_or_else(|| "向量元素不是有效数字".to_string())?;
                if !f.is_finite() {
                    return Err("向量响应包含非法数值 NaN/Inf".into());
                }
                vec.push(f as f32);
            }
            indexed.push((idx, vec));
        }
        indexed.sort_by_key(|(idx, _)| *idx);
        let raw_vecs: Vec<Vec<f32>> = indexed.into_iter().map(|(_, v)| v).collect();
        normalize_and_validate_vectors(raw_vecs, texts.len())
    }

    pub async fn embed_async(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_consent()?;
        let client = self.cached_client()?;
        self.send_embeddings(client, texts).await
    }
}

impl EmbeddingProvider for OpenAiCompatEmbeddingProvider {
    fn name(&self) -> &str {
        &self.provider_name
    }

    fn model_signature(&self) -> String {
        let canonical =
            canonical_endpoint_key(&self.endpoint).unwrap_or_else(|| self.endpoint.clone());
        format!("{}:{}:{}", self.provider_name, self.model, canonical)
    }

    fn is_available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
            && (is_loopback_endpoint(&self.endpoint) || self.cloud_consent)
    }

    fn is_loaded(&self) -> bool {
        self.state.lock().unwrap().loaded
    }

    fn unload(&self) {
        let mut st = self.state.lock().unwrap();
        st.client = None;
        st.loaded = false;
    }

    fn asset_bytes(&self) -> u64 {
        0
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_consent()?;
        // Reuse cached client on multi-threaded Tokio runtime; otherwise execute inside
        // a dedicated thread with a fresh runtime+client to avoid cross-runtime reactor errors.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread {
                let client = self.cached_client()?;
                return tokio::task::block_in_place(|| {
                    handle.block_on(self.send_embeddings(client, texts))
                });
            }
            let owned_texts = texts.to_vec();
            let endpoint = self.endpoint.clone();
            let model = self.model.clone();
            let api_key = self.api_key.clone();
            let cloud_consent = self.cloud_consent;
            let timeout = self.timeout;
            let provider_name = self.provider_name.clone();
            {
                self.state.lock().unwrap().loaded = true;
            }
            let join = std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("无法初始化向量请求运行时: {e}"))?;
                let tmp = OpenAiCompatEmbeddingProvider {
                    provider_name,
                    endpoint,
                    model,
                    api_key,
                    cloud_consent,
                    timeout,
                    state: Mutex::new(CompatClientState {
                        loaded: true,
                        client: None,
                    }),
                    available: AtomicBool::new(true),
                };
                rt.block_on(async {
                    let client = tmp.build_client()?;
                    tmp.send_embeddings(client, &owned_texts).await
                })
            });
            return join
                .join()
                .map_err(|_| "向量请求线程异常退出".to_string())?;
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("无法初始化向量请求运行时: {e}"))?;
        let client = self.build_client()?;
        {
            self.state.lock().unwrap().loaded = true;
        }
        rt.block_on(self.send_embeddings(client, texts))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticStatus {
    pub enabled: bool,
    pub installed: bool,
    pub loaded: bool,
    pub provider: String,
    pub model_signature: String,
    pub indexed_count: i64,
    pub low_power_paused: bool,
    pub asset_bytes: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IndexBatchReport {
    pub indexed: usize,
    pub pruned_stale: usize,
    pub cleaned_old_model: usize,
    pub skipped: bool,
    pub model_signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SemanticHit {
    pub kind: String,
    pub ref_id: String,
    pub scope: String,
    pub source: String,
    pub score: f32,
}

#[derive(Default)]
struct IndexQueue {
    running: bool,
    requested: bool,
}

pub struct SemanticEngine {
    queue: Mutex<IndexQueue>,
    enabled: AtomicBool,
    low_power: AtomicBool,
    min_score: Mutex<f32>,
    injected_provider: Mutex<Option<Arc<dyn EmbeddingProvider>>>,
    active_provider: Mutex<Option<Arc<dyn EmbeddingProvider>>>,
    last_error: Mutex<Option<String>>,
}

impl Default for SemanticEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticEngine {
    pub fn new() -> Self {
        Self {
            queue: Mutex::default(),
            enabled: AtomicBool::new(true),
            low_power: AtomicBool::new(false),
            min_score: Mutex::new(DEFAULT_MIN_SCORE),
            injected_provider: Mutex::new(None),
            active_provider: Mutex::new(None),
            last_error: Mutex::new(None),
        }
    }

    /// Trigger a lightweight background incremental index batch (no-op in low-power or read-only mode).
    pub fn spawn_background_index(self: &Arc<Self>, store: Arc<Store>, max_batch: usize) {
        if store.read_only || !self.is_enabled() || self.is_low_power() {
            return;
        }
        if self.last_error.lock().unwrap().as_deref().is_some_and(|e| e.starts_with("missing_model")) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let mut queue = self.queue.lock().unwrap();
        if queue.running {
            queue.requested = true;
            return;
        }
        queue.running = true;
        let engine = Arc::clone(self);
        let batch = max_batch.clamp(1, 64);
        // One encoder task per instance. Concurrent reports request another pass
        // instead of each scanning and embedding the same unindexed turns.
        handle.spawn_blocking(move || loop {
            let full = engine.index_pending(&store, batch).is_ok_and(|r| r.indexed == batch);
            let mut queue = engine.queue.lock().unwrap();
            if !std::mem::take(&mut queue.requested) && !full {
                queue.running = false;
                break;
            }
        });
    }

    /// Probe loopback Ollama (`http://127.0.0.1:11434/api/tags`) for an already-installed
    /// embedding model (`bge-m3`, `nomic-embed-text`, `mxbai-embed-large`).
    /// STRICTLY loopback-only; NEVER calls any cloud endpoint.
    pub async fn probe_local_ollama_embedding_model() -> Option<String> {
        let preferred = ["bge-m3", "nomic-embed-text", "mxbai-embed-large"];
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(800))
            .timeout(Duration::from_millis(1500))
            .build()
            .ok()?;
        let resp = client
            .get("http://127.0.0.1:11434/api/tags")
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body: serde_json::Value = resp.json().await.ok()?;
        let models = body.get("models").and_then(|v| v.as_array())?;
        let installed: Vec<String> = models
            .iter()
            .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
            .collect();
        for pref in preferred {
            if let Some(found) = installed.iter().find(|n| {
                let base = n.split(':').next().unwrap_or(n.as_str());
                base.eq_ignore_ascii_case(pref)
            }) {
                return Some(found.clone());
            }
        }
        None
    }

    /// Synchronously probe loopback Ollama and activate if an embedding model is found.
    /// Does NOT override an explicitly saved config or cloud choice.
    pub fn try_auto_bind_ollama_blocking(&self, store: &Store) -> Option<String> {
        if store.read_only || !self.is_enabled() || self.is_low_power() {
            return None;
        }
        let current = load_embedding_config(store).ok()?;
        if !current.enabled || !current.normalized_provider().is_empty() {
            return None;
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let model = rt.block_on(Self::probe_local_ollama_embedding_model())?;
        let cfg = EmbeddingConfig {
            enabled: true,
            provider: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            model: model.clone(),
            min_score: current.min_score,
            cloud_consent: false,
            api_key: String::new(),
        };
        if let Ok(p) = OpenAiCompatEmbeddingProvider::from_config(&cfg) {
            *self.active_provider.lock().unwrap() = Some(Arc::new(p));
            *self.last_error.lock().unwrap() = None;
            return Some(model);
        }
        None
    }

    pub fn with_provider(
        provider: Arc<dyn EmbeddingProvider>,
        enabled: bool,
        min_score: f32,
    ) -> Self {
        let clamped = if min_score.is_finite() {
            min_score.clamp(-1.0, 1.0)
        } else {
            DEFAULT_MIN_SCORE
        };
        Self {
            queue: Mutex::default(),
            enabled: AtomicBool::new(enabled),
            low_power: AtomicBool::new(false),
            min_score: Mutex::new(clamped),
            injected_provider: Mutex::new(Some(provider)),
            active_provider: Mutex::new(None),
            last_error: Mutex::new(None),
        }
    }

    pub fn set_provider(&self, provider: Option<Arc<dyn EmbeddingProvider>>) {
        let prev = std::mem::replace(&mut *self.injected_provider.lock().unwrap(), provider);
        if let Some(p) = prev {
            p.unload();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn is_low_power(&self) -> bool {
        self.low_power.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.unload();
        }
    }

    pub fn set_low_power(&self, low_power: bool) {
        self.low_power.store(low_power, Ordering::SeqCst);
        if low_power {
            self.unload();
        }
    }

    pub fn set_min_score(&self, min_score: f32) {
        if min_score.is_finite() && (-1.0..=1.0).contains(&min_score) {
            *self.min_score.lock().unwrap() = min_score;
        }
    }

    pub fn min_score(&self) -> f32 {
        *self.min_score.lock().unwrap()
    }

    pub fn unload(&self) {
        if let Some(p) = self.active_provider.lock().unwrap().take() {
            p.unload();
        }
        if let Some(p) = self.injected_provider.lock().unwrap().as_ref() {
            p.unload();
        }
    }

    /// Synchronize engine runtime flags and HTTP provider with persisted `KV_SEMANTIC_CONFIG`.
    pub fn reload_from_store(&self, store: &Store) -> Result<(), String> {
        let cfg = load_embedding_config(store).map_err(|e| e.to_string())?;
        self.set_min_score(cfg.min_score);
        if !cfg.enabled {
            self.set_enabled(false);
            *self.last_error.lock().unwrap() = None;
            return Ok(());
        }
        self.enabled.store(true, Ordering::SeqCst);
        let data_dir = store.db_path.parent();
        let provider_kind = cfg.normalized_provider();
        if provider_kind == "local_onnx" || provider_kind.is_empty() {
            if let Some(local) = LocalOnnxEmbeddingProvider::discover(data_dir) {
                let new_sig = local.model_signature();
                let prev = self
                    .active_provider
                    .lock()
                    .unwrap()
                    .replace(Arc::new(local) as Arc<dyn EmbeddingProvider>);
                if let Some(p) = prev {
                    p.unload();
                }
                let _ = invalidate_mismatched_vectors(store, &new_sig);
                *self.last_error.lock().unwrap() = None;
                return Ok(());
            }
            if let Some(p) = self.active_provider.lock().unwrap().take() {
                p.unload();
            }
            *self.last_error.lock().unwrap() = Some(
                "missing_model: 本地向量模型正在准备或尚未安装（关键词与原文检索照常可用，不会自动切换云端）".to_string(),
            );
            return Ok(());
        }
        if cfg.normalized_provider() == "host_injected" {
            if let Some(p) = self.active_provider.lock().unwrap().take() {
                p.unload();
            }
            *self.last_error.lock().unwrap() = None;
            return Ok(());
        }
        match OpenAiCompatEmbeddingProvider::from_config(&cfg) {
            Ok(provider) => {
                let new_sig = provider.model_signature();
                let prev = self
                    .active_provider
                    .lock()
                    .unwrap()
                    .replace(Arc::new(provider) as Arc<dyn EmbeddingProvider>);
                if let Some(p) = prev {
                    p.unload();
                }
                let _ = invalidate_mismatched_vectors(store, &new_sig);
                *self.last_error.lock().unwrap() = None;
                Ok(())
            }
            Err(err) => {
                if let Some(p) = self.active_provider.lock().unwrap().take() {
                    p.unload();
                }
                *self.last_error.lock().unwrap() = Some(err.clone());
                Err(err)
            }
        }
    }

    fn resolve_provider(&self, store: &Store) -> Arc<dyn EmbeddingProvider> {
        if let Some(p) = self.injected_provider.lock().unwrap().as_ref() {
            return Arc::clone(p);
        }
        if let Some(p) = self.active_provider.lock().unwrap().as_ref() {
            return Arc::clone(p);
        }
        if self.is_enabled() && !self.is_low_power() {
            if let Ok(cfg) = load_embedding_config(store) {
                let pk = cfg.normalized_provider();
                if cfg.enabled && (pk == "local_onnx" || pk.is_empty()) {
                    if let Some(local) = LocalOnnxEmbeddingProvider::discover(store.db_path.parent()) {
                        let arc: Arc<dyn EmbeddingProvider> = Arc::new(local);
                        *self.active_provider.lock().unwrap() = Some(Arc::clone(&arc));
                        // Offline installation may follow startup with no model.
                        // Discard the stale discovery failure before scheduling work.
                        *self.last_error.lock().unwrap() = None;
                        return arc;
                    }
                } else if cfg.enabled && matches!(pk.as_str(), "openai_compat" | "ollama") {
                    if let Ok(p) = OpenAiCompatEmbeddingProvider::from_config(&cfg) {
                        let arc: Arc<dyn EmbeddingProvider> = Arc::new(p);
                        *self.active_provider.lock().unwrap() = Some(Arc::clone(&arc));
                        return arc;
                    }
                }
            }
        }
        Arc::new(UnconfiguredEmbeddingProvider)
    }

    pub fn status(&self, store: &Store) -> SemanticStatus {
        let provider = if self.is_enabled() && !self.is_low_power() {
            self.resolve_provider(store)
        } else if let Some(p) = self.injected_provider.lock().unwrap().as_ref() {
            Arc::clone(p)
        } else if let Some(p) = self.active_provider.lock().unwrap().as_ref() {
            Arc::clone(p)
        } else {
            // Disabled and low-power instances release sessions. Discover
            // installed local files without creating an inference session.
            let local = load_embedding_config(store)
                .ok()
                .filter(|cfg| matches!(cfg.normalized_provider().as_str(), "" | "local_onnx"))
                .and_then(|_| LocalOnnxEmbeddingProvider::discover(store.db_path.parent()));
            match local {
                Some(p) => Arc::new(p) as Arc<dyn EmbeddingProvider>,
                None => Arc::new(UnconfiguredEmbeddingProvider),
            }
        };
        let model_signature = provider.model_signature();
        let indexed_count = open_store_conn(store)
            .ok()
            .and_then(|conn| {
                if !table_exists(&conn, "semantic_vectors").ok()? {
                    return Some(0);
                }
                conn.query_row(
                    "SELECT COUNT(*) FROM semantic_vectors WHERE model_signature = ?",
                    params![model_signature],
                    |r| r.get::<_, i64>(0),
                )
                .ok()
            })
            .unwrap_or(0);
        SemanticStatus {
            enabled: self.is_enabled(),
            installed: provider.is_available(),
            loaded: provider.is_loaded(),
            provider: provider.name().to_string(),
            model_signature,
            indexed_count,
            low_power_paused: self.is_low_power(),
            asset_bytes: provider.asset_bytes(),
            last_error: self.last_error.lock().unwrap().clone(),
        }
    }

    /// Incrementally embed unindexed or changed rows from `memories`, `segments`, and `agent_materials`.
    /// Cleans stale vectors when `model_signature` changes and excludes soft-deleted rows.
    pub fn index_pending(
        &self,
        store: &Store,
        max_batch: usize,
    ) -> Result<IndexBatchReport, String> {
        if store.read_only {
            return Err(StoreError::ReadOnly.to_string());
        }
        if !self.is_enabled() || self.is_low_power() || max_batch == 0 {
            return Ok(IndexBatchReport {
                skipped: true,
                ..Default::default()
            });
        }
        let provider = self.resolve_provider(store);
        if !provider.is_available() {
            return Ok(IndexBatchReport {
                skipped: true,
                model_signature: provider.model_signature(),
                ..Default::default()
            });
        }
        let model_signature = provider.model_signature();
        let conn = open_store_conn(store).map_err(|e| e.to_string())?;
        ensure_semantic_schema(&conn).map_err(|e| e.to_string())?;

        // Clean vectors built by a previous embedding model signature.
        let cleaned_old_model = conn
            .execute(
                "DELETE FROM semantic_vectors WHERE model_signature != ?",
                params![model_signature],
            )
            .map_err(|e| e.to_string())?;

        let has_mem_del = table_exists(&conn, "memory_deletions").map_err(|e| e.to_string())?;
        let has_mat_del = table_exists(&conn, "material_deletions").map_err(|e| e.to_string())?;
        let has_materials = table_exists(&conn, "agent_materials").map_err(|e| e.to_string())?;
        let has_memories = table_exists(&conn, "memories").map_err(|e| e.to_string())?;
        let has_segments = table_exists(&conn, "segments").map_err(|e| e.to_string())?;

        // Prune vectors pointing to soft-deleted rows.
        let mut pruned_stale = 0usize;
        if has_mem_del {
            pruned_stale += conn
                .execute(
                    "DELETE FROM semantic_vectors
                     WHERE kind = 'memory'
                       AND EXISTS (
                           SELECT 1 FROM memory_deletions md
                           WHERE CAST(md.memory_id AS TEXT) = semantic_vectors.ref_id
                       )",
                    [],
                )
                .map_err(|e| e.to_string())?;
        }
        if has_mat_del {
            pruned_stale += conn
                .execute(
                    "DELETE FROM semantic_vectors
                     WHERE kind = 'material'
                       AND EXISTS (
                           SELECT 1 FROM material_deletions md
                           WHERE md.material_id = semantic_vectors.ref_id
                       )",
                    [],
                )
                .map_err(|e| e.to_string())?;
        }

        // Load existing hashes for current model signature.
        let mut existing: BTreeMap<(String, String), String> = BTreeMap::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT kind, ref_id, CASE WHEN kind='material' AND user_vector_blob IS NULL
                         THEN '' ELSE content_hash END FROM semantic_vectors WHERE model_signature = ?",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![model_signature], |r| {
                    Ok((
                        (r.get::<_, String>(0)?, r.get::<_, String>(1)?),
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (k, h) = row.map_err(|e| e.to_string())?;
                existing.insert(k, h);
            }
        }

        let mut pending: Vec<PendingDoc> = Vec::new();
        let mut live_keys: HashSet<(String, String)> = HashSet::new();

        if has_memories {
            let sql = if has_mem_del {
                "SELECT m.id, s.name, COALESCE(m.title, ''), m.text
                 FROM memories m
                 JOIN sources s ON s.id = m.source_id
                 WHERE NOT EXISTS (SELECT 1 FROM memory_deletions md WHERE md.memory_id = m.id)
                 ORDER BY m.id ASC"
            } else {
                "SELECT m.id, s.name, COALESCE(m.title, ''), m.text
                 FROM memories m
                 JOIN sources s ON s.id = m.source_id
                 ORDER BY m.id ASC"
            };
            let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, source, title, text) = row.map_err(|e| e.to_string())?;
                let combined = if title.trim().is_empty() {
                    text.trim().to_string()
                } else {
                    format!("{}\n{}", title.trim(), text.trim())
                };
                if combined.is_empty() {
                    continue;
                }
                let ref_id = id.to_string();
                let key = ("memory".to_string(), ref_id.clone());
                live_keys.insert(key.clone());
                let hash = sha256_hex(&combined);
                if pending.len() < max_batch
                    && existing.get(&key).map(String::as_str) != Some(hash.as_str())
                {
                    pending.push(PendingDoc {
                        kind: "memory",
                        ref_id,
                        scope: String::new(),
                        source,
                        user_text: None,
                        text: combined,
                        content_hash: hash,
                    });
                }
            }
        }

        if has_segments {
            let mut stmt = conn
                .prepare(
                    "SELECT seg.id, s.name, seg.text
                     FROM segments seg
                     JOIN sources s ON s.id = seg.source_id
                     ORDER BY seg.id ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, source, text) = row.map_err(|e| e.to_string())?;
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let ref_id = id.to_string();
                let key = ("segment".to_string(), ref_id.clone());
                live_keys.insert(key.clone());
                let hash = sha256_hex(trimmed);
                if pending.len() < max_batch
                    && existing.get(&key).map(String::as_str) != Some(hash.as_str())
                {
                    pending.push(PendingDoc {
                        kind: "segment",
                        ref_id,
                        scope: String::new(),
                        source,
                        user_text: None,
                        text: trimmed.to_string(),
                        content_hash: hash,
                    });
                }
            }
        }

        if has_materials {
            let sql = if has_mat_del {
                "SELECT am.id, am.scope, am.source, am.description, am.turn
                 FROM agent_materials am
                 WHERE NOT EXISTS (SELECT 1 FROM material_deletions md WHERE md.material_id = am.id)
                 ORDER BY am.rowid ASC"
            } else {
                "SELECT am.id, am.scope, am.source, am.description, am.turn
                 FROM agent_materials am
                 ORDER BY am.rowid ASC"
            };
            let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, scope, source, description, turn) = row.map_err(|e| e.to_string())?;
                let (body, user_text) = material_text_for_embedding(description.as_deref(), turn.as_deref());
                if body.is_empty() {
                    continue;
                }
                let key = ("material".to_string(), id.clone());
                live_keys.insert(key.clone());
                let hash = sha256_hex(&body);
                if pending.len() < max_batch
                    && existing.get(&key).map(String::as_str) != Some(hash.as_str())
                {
                    pending.push(PendingDoc {
                        kind: "material",
                        ref_id: id,
                        scope,
                        source,
                        user_text,
                        text: body,
                        content_hash: hash,
                    });
                }
            }
        }

        // Prune vectors for hard-deleted or emptied records.
        for key in existing.keys() {
            if !live_keys.contains(key) {
                pruned_stale += conn
                    .execute(
                        "DELETE FROM semantic_vectors WHERE kind = ? AND ref_id = ?",
                        params![key.0, key.1],
                    )
                    .map_err(|e| e.to_string())?;
            }
        }

        if pending.is_empty() {
            *self.last_error.lock().unwrap() = None;
            return Ok(IndexBatchReport {
                indexed: 0,
                pruned_stale,
                cleaned_old_model,
                skipped: false,
                model_signature,
            });
        }

        let mut texts: Vec<String> = pending.iter().map(|d| d.text.clone()).collect();
        texts.extend(pending.iter().filter_map(|d| d.user_text.clone()));
        let raw_vecs = match provider.embed(&texts) {
            Ok(v) => v,
            Err(err) => {
                *self.last_error.lock().unwrap() = Some(err.clone());
                return Err(err);
            }
        };
        let normalized = match normalize_and_validate_vectors(raw_vecs, texts.len()) {
            Ok(v) => v,
            Err(err) => {
                *self.last_error.lock().unwrap() = Some(err.clone());
                return Err(err);
            }
        };

        // Respect concurrent disable / low-power transition before persisting vectors.
        if !self.is_enabled() || self.is_low_power() {
            return Ok(IndexBatchReport {
                indexed: 0,
                pruned_stale,
                cleaned_old_model,
                skipped: true,
                model_signature,
            });
        }

        let now = to_iso(Utc::now());
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let mut user_vectors = normalized[pending.len()..].iter();
        for (doc, vec) in pending.iter().zip(normalized.iter()) {
            let blob = encode_vector(vec);
            let user_blob = if doc.user_text.is_some() {
                Some(encode_vector(user_vectors.next().expect("validated vector count")))
            } else if doc.kind == "material" {
                // The original material itself contains only the user text.
                Some(blob.clone())
            } else {
                None
            };
            tx.execute(
                "INSERT INTO semantic_vectors(
                    kind, ref_id, scope, source, model_signature, dims, content_hash, vector_blob, user_vector_blob, updated_at
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(kind, ref_id) DO UPDATE SET
                    scope = excluded.scope,
                    source = excluded.source,
                    model_signature = excluded.model_signature,
                    dims = excluded.dims,
                    content_hash = excluded.content_hash,
                    vector_blob = excluded.vector_blob,
                    user_vector_blob = excluded.user_vector_blob,
                    updated_at = excluded.updated_at",
                params![
                    doc.kind,
                    doc.ref_id,
                    doc.scope,
                    doc.source,
                    model_signature,
                    vec.len() as i64,
                    doc.content_hash,
                    blob,
                    user_blob,
                    now,
                ],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        *self.last_error.lock().unwrap() = None;

        Ok(IndexBatchReport {
            indexed: pending.len(),
            pruned_stale,
            cleaned_old_model,
            skipped: false,
            model_signature,
        })
    }

    /// Cosine similarity search over vectors matching the active `model_signature`.
    /// Strictly filters by `scope`, `allowed_sources`, `kind_filter`, and deletion tables.
    /// Returns `Ok(None)` when disabled/low-power/unconfigured so callers fall back to FTS5/LIKE.
    pub fn search_vectors(
        &self,
        store: &Store,
        query: &str,
        scope: Option<&str>,
        allowed_sources: Option<&[String]>,
        kind_filter: Option<&str>,
        limit: usize,
    ) -> Result<Option<Vec<SemanticHit>>, String> {
        if !self.is_enabled() || self.is_low_power() {
            return Ok(None);
        }
        let provider = self.resolve_provider(store);
        if !provider.is_available() {
            return Ok(None);
        }
        if query.trim().is_empty() || limit == 0 {
            return Ok(Some(Vec::new()));
        }
        if let Some(allowed) = allowed_sources {
            if allowed.is_empty() {
                return Ok(Some(Vec::new()));
            }
        }
        let conn = open_store_conn(store).map_err(|e| e.to_string())?;
        if !table_exists(&conn, "semantic_vectors").map_err(|e| e.to_string())? {
            return Ok(Some(Vec::new()));
        }

        let query_vec_raw = match provider.embed(&[query.trim().to_string()]) {
            Ok(v) => v,
            Err(err) => {
                *self.last_error.lock().unwrap() = Some(err.clone());
                return Err(err);
            }
        };
        let mut query_vecs = match normalize_and_validate_vectors(query_vec_raw, 1) {
            Ok(v) => v,
            Err(err) => {
                *self.last_error.lock().unwrap() = Some(err.clone());
                return Err(err);
            }
        };
        if !self.is_enabled() || self.is_low_power() {
            return Ok(None);
        }
        let query_vec = query_vecs.pop().unwrap();
        let model_signature = provider.model_signature();
        let min_score = self.min_score();

        let has_mem_del = table_exists(&conn, "memory_deletions").map_err(|e| e.to_string())?;
        let has_mat_del = table_exists(&conn, "material_deletions").map_err(|e| e.to_string())?;
        let allowed_json = allowed_sources
            .map(|list| serde_json::to_string(list).map_err(|e| e.to_string()))
            .transpose()?;

        let inputs_only = kind_filter == Some("user_input");
        let feed = kind_filter == Some("feed");
        let kind_filter = match kind_filter {
            Some("user_input") => Some("material"),
            Some("feed") => None,
            other => other,
        };
        let column = if inputs_only { "v.user_vector_blob" } else { "v.vector_blob" };
        let mut sql = format!(
            "SELECT v.kind, v.ref_id, v.scope, v.source, v.dims, {column}
             FROM semantic_vectors v
             WHERE v.model_signature = ?1
               AND (?2 IS NULL OR v.kind = ?2)
               AND (?3 IS NULL OR v.scope = ?3)
               AND (?4 IS NULL OR v.source IN (SELECT value FROM json_each(?4)))",
        );
        if inputs_only {
            sql.push_str(" AND v.user_vector_blob IS NOT NULL");
        }
        if feed {
            sql.push_str(" AND v.kind IN ('segment', 'memory')");
        }
        if has_mem_del {
            sql.push_str(
                " AND NOT (v.kind = 'memory' AND EXISTS (
                    SELECT 1 FROM memory_deletions md
                    WHERE CAST(md.memory_id AS TEXT) = v.ref_id
                ))",
            );
        }
        if has_mat_del {
            sql.push_str(
                " AND NOT (v.kind = 'material' AND EXISTS (
                    SELECT 1 FROM material_deletions md
                    WHERE md.material_id = v.ref_id
                ))",
            );
        }

        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![model_signature, kind_filter, scope, allowed_json],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Vec<u8>>(5)?,
                    ))
                },
            )
            .map_err(|e| e.to_string())?;

        let mut hits: Vec<SemanticHit> = Vec::new();
        for row in rows {
            let (kind, ref_id, row_scope, source, dims, blob) = row.map_err(|e| e.to_string())?;
            if dims <= 0 || dims as usize != query_vec.len() {
                continue;
            }
            let Some(vec) = decode_vector(&blob, dims as usize) else {
                continue;
            };
            let score = dot_product(&vec, &query_vec);
            if score.is_finite() && score >= min_score {
                hits.push(SemanticHit {
                    kind,
                    ref_id,
                    scope: row_scope,
                    source,
                    score,
                });
            }
        }

        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.ref_id.cmp(&b.ref_id))
        });
        hits.truncate(limit);
        *self.last_error.lock().unwrap() = None;
        Ok(Some(hits))
    }

    /// Delete all stored vectors (for rebuilds or uninstall).
    pub fn clear_vectors(&self, store: &Store) -> Result<usize, StoreError> {
        clear_all_vectors(store)
    }

    /// Purge vectors whose `model_signature` differs from `active_signature` so
    /// vectors produced by different embedding models are never mixed.
    pub fn invalidate_mismatched(&self, store: &Store, active_signature: &str) -> Result<usize, StoreError> {
        invalidate_mismatched_vectors(store, active_signature)
    }
}

/// Remove stored vectors produced by any model other than `active_signature`.
pub fn invalidate_mismatched_vectors(store: &Store, active_signature: &str) -> Result<usize, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let conn = open_store_conn(store)?;
    if !table_exists(&conn, "semantic_vectors")? {
        return Ok(0);
    }
    Ok(conn.execute(
        "DELETE FROM semantic_vectors WHERE model_signature != ?1",
        params![active_signature],
    )?)
}

/// Remove all rows from `semantic_vectors` if the table exists.
pub fn clear_all_vectors(store: &Store) -> Result<usize, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let conn = open_store_conn(store)?;
    if !table_exists(&conn, "semantic_vectors")? {
        return Ok(0);
    }
    let removed = conn.execute("DELETE FROM semantic_vectors", [])?;
    Ok(removed)
}

/// Reciprocal Rank Fusion merging FTS ranked IDs and vector hits.
/// Duplicate IDs within a single list only count once at their highest rank.
pub fn hybrid_merge_rrf(
    fts_ids: &[String],
    vec_hits: &[(String, f32)],
    k: f32,
) -> Vec<(String, f32)> {
    let k_eff = if k.is_finite() && k > 0.0 {
        k
    } else {
        DEFAULT_RRF_K
    };
    let mut scores: BTreeMap<String, f32> = BTreeMap::new();

    let mut seen_fts: HashSet<&str> = HashSet::new();
    let mut fts_rank = 0usize;
    for id in fts_ids {
        if seen_fts.insert(id.as_str()) {
            fts_rank += 1;
            *scores.entry(id.clone()).or_insert(0.0) += 1.0 / (k_eff + fts_rank as f32);
        }
    }

    let mut seen_vec: HashSet<&str> = HashSet::new();
    let mut vec_rank = 0usize;
    for (id, _) in vec_hits {
        if seen_vec.insert(id.as_str()) {
            vec_rank += 1;
            *scores.entry(id.clone()).or_insert(0.0) += 1.0 / (k_eff + vec_rank as f32);
        }
    }

    let mut merged: Vec<(String, f32)> = scores.into_iter().collect();
    merged.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    merged
}

struct PendingDoc {
    kind: &'static str,
    ref_id: String,
    scope: String,
    source: String,
    text: String,
    user_text: Option<String>,
    content_hash: String,
}

fn open_store_conn(store: &Store) -> Result<Connection, StoreError> {
    let flags = if store.read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let conn = Connection::open_with_flags(&store.db_path, flags)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    Ok(conn)
}

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?",
        params![name],
        |_| Ok(true),
    )
    .optional()
    .map(|o| o.unwrap_or(false))
}

fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

fn encode_vector(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for &f in vec {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

fn decode_vector(blob: &[u8], expected_dims: usize) -> Option<Vec<f32>> {
    if blob.len() != expected_dims * 4 {
        return None;
    }
    let mut out = Vec::with_capacity(expected_dims);
    for chunk in blob.chunks_exact(4) {
        let f = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if !f.is_finite() {
            return None;
        }
        out.push(f);
    }
    Some(out)
}

fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = 0.0f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        acc += (x as f64) * (y as f64);
    }
    acc as f32
}

fn material_text_for_embedding(description: Option<&str>, turn_json: Option<&str>) -> (String, Option<String>) {
    if let Some(raw) = turn_json {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
            let mut parts = Vec::new();
            if let Some(u) = val.get("user").and_then(|v| v.as_str()).map(str::trim) {
                if !u.is_empty() {
                    parts.push(u.to_string());
                }
            }
            if let Some(r) = val.get("reply").and_then(|v| v.as_str()).map(str::trim) {
                if !r.is_empty() {
                    parts.push(r.to_string());
                }
            }
            if !parts.is_empty() {
                let user_only = (parts.len() == 2).then(|| parts[0].clone());
                return (parts.join("\n"), user_only);
            }
        }
    }
    (description.unwrap_or("").trim().to_string(), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct HashMockEmbedder {
        sig: String,
        loaded: AtomicBool,
        unload_count: AtomicUsize,
    }

    impl HashMockEmbedder {
        fn new(sig: &str) -> Self {
            Self {
                sig: sig.to_string(),
                loaded: AtomicBool::new(false),
                unload_count: AtomicUsize::new(0),
            }
        }

        fn vec_for(text: &str) -> Vec<f32> {
            let lower = text.to_lowercase();
            // Map synonyms onto shared semantic axes for deterministic tests.
            let mut v = vec![0.0f32; 4];
            if lower.contains("咖啡") || lower.contains("拿铁") || lower.contains("coffee") {
                v[0] = 1.0;
            }
            if lower.contains("数据库") || lower.contains("sqlite") || lower.contains("postgres")
            {
                v[1] = 1.0;
            }
            if lower.contains("部署") || lower.contains("发布") || lower.contains("release") {
                v[2] = 1.0;
            }
            if v.iter().all(|&x| x == 0.0) {
                v[3] = 1.0;
            }
            v
        }
    }

    impl EmbeddingProvider for HashMockEmbedder {
        fn name(&self) -> &str {
            "mock"
        }

        fn model_signature(&self) -> String {
            self.sig.clone()
        }

        fn is_available(&self) -> bool {
            true
        }

        fn is_loaded(&self) -> bool {
            self.loaded.load(Ordering::SeqCst)
        }

        fn unload(&self) {
            self.loaded.store(false, Ordering::SeqCst);
            self.unload_count.fetch_add(1, Ordering::SeqCst);
        }

        fn asset_bytes(&self) -> u64 {
            1024
        }

        fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
            self.loaded.store(true, Ordering::SeqCst);
            Ok(texts.iter().map(|t| Self::vec_for(t)).collect())
        }
    }

    fn temp_store(label: &str) -> (std::path::PathBuf, Store) {
        let dir = std::env::temp_dir().join(format!(
            "memophin-semantic-{label}-{}",
            crate::store::generate_uuid_v4()
        ));
        let store = Store::open(&dir, false).unwrap();
        (dir, store)
    }

    #[test]
    fn validate_and_normalize_vectors_rejects_bad_inputs() {
        assert!(normalize_and_validate_vectors(vec![vec![1.0, 2.0]], 2).is_err());
        assert!(normalize_and_validate_vectors(vec![vec![]], 1).is_err());
        assert!(normalize_and_validate_vectors(vec![vec![1.0, f32::NAN]], 1).is_err());
        assert!(normalize_and_validate_vectors(vec![vec![f32::INFINITY, 0.0]], 1).is_err());
        assert!(normalize_and_validate_vectors(vec![vec![0.0, 0.0]], 1).is_err());
        assert!(
            normalize_and_validate_vectors(vec![vec![1.0, 0.0], vec![1.0, 0.0, 0.0]], 2).is_err()
        );

        let normed = normalize_and_validate_vectors(vec![vec![3.0, 4.0]], 1).unwrap();
        assert!((normed[0][0] - 0.6).abs() < 1e-6);
        assert!((normed[0][1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn rrf_merges_and_deduplicates_deterministically() {
        let fts = vec!["a".into(), "b".into(), "a".into()];
        let vec_hits = vec![("b".into(), 0.9), ("c".into(), 0.8)];
        let merged = hybrid_merge_rrf(&fts, &vec_hits, 60.0);
        // "b" is rank 2 in FTS and rank 1 in vec -> highest combined score.
        assert_eq!(merged[0].0, "b");
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn remote_consent_gate_and_secret_isolation() {
        let (dir, store) = temp_store("secret");
        let remote_no_consent = EmbeddingConfig {
            enabled: true,
            provider: "openai_compat".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: "text-embedding-3-small".into(),
            min_score: 0.25,
            cloud_consent: false,
            api_key: "sk-should-not-persist".into(),
        };
        assert!(remote_no_consent.validate().is_err());
        assert!(OpenAiCompatEmbeddingProvider::from_config(&remote_no_consent).is_err());

        let loopback_ok = EmbeddingConfig {
            enabled: true,
            provider: "ollama".into(),
            base_url: String::new(),
            model: "nomic-embed-text".into(),
            min_score: 0.2,
            cloud_consent: false,
            api_key: String::new(),
        };
        assert!(loopback_ok.validate().is_ok());

        let remote_with_consent = EmbeddingConfig {
            cloud_consent: true,
            ..remote_no_consent
        };
        save_embedding_config(
            &store,
            &remote_with_consent,
            ApiKeyUpdate::Set("sk-secret-embed-123".into()),
        )
        .unwrap();

        let raw_kv = store.get_kv(KV_SEMANTIC_CONFIG).unwrap().unwrap();
        assert!(!raw_kv.contains("sk-secret-embed-123"));
        assert!(!raw_kv.contains("\"api_key\""));

        let loaded = load_embedding_config(&store).unwrap();
        assert_eq!(loaded.api_key, "sk-secret-embed-123");

        disable_embedding_config(&store).unwrap();
        let after_disable = load_embedding_config(&store).unwrap();
        assert!(!after_disable.enabled);
        assert!(after_disable.api_key.is_empty());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn engine_index_search_disable_and_model_switch() {
        let (dir, store) = temp_store("engine");
        store
            .insert_memory(
                "owner",
                "agent",
                "summary",
                "早餐喝了拿铁",
                Some("晨间记录"),
                Utc::now(),
            )
            .unwrap();
        store
            .insert_memory(
                "agent:secret",
                "agent",
                "summary",
                "数据库迁移到 sqlite",
                None,
                Utc::now(),
            )
            .unwrap();

        let mock = Arc::new(HashMockEmbedder::new("mock-v1"));
        let engine = SemanticEngine::with_provider(mock.clone(), true, 0.5);

        let report = engine.index_pending(&store, 32).unwrap();
        assert_eq!(report.indexed, 2);
        assert!(mock.is_loaded());

        // Synonym recall: query "咖啡" matches "拿铁".
        let hits = engine
            .search_vectors(&store, "咖啡", None, None, Some("memory"), 10)
            .unwrap()
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "owner");

        // Allowed-source filter blocks "agent:secret".
        let restricted = engine
            .search_vectors(
                &store,
                "数据库",
                None,
                Some(&["owner".to_string()]),
                Some("memory"),
                10,
            )
            .unwrap()
            .unwrap();
        assert!(restricted.is_empty());

        // Low-power immediately unloads and returns Ok(None) fallback.
        engine.set_low_power(true);
        assert!(!mock.is_loaded());
        assert!(mock.unload_count.load(Ordering::SeqCst) >= 1);
        assert!(engine
            .search_vectors(&store, "咖啡", None, None, None, 10)
            .unwrap()
            .is_none());

        // Resume and switch model signature -> old vectors cleaned and reindexed.
        engine.set_low_power(false);
        let mock_v2 = Arc::new(HashMockEmbedder::new("mock-v2"));
        let mock_v2_dyn: Arc<dyn EmbeddingProvider> = mock_v2.clone();
        engine.set_provider(Some(mock_v2_dyn));
        let r2 = engine.index_pending(&store, 32).unwrap();
        assert_eq!(r2.cleaned_old_model, 2);
        assert_eq!(r2.indexed, 2);

        // Disable unloads and returns Ok(None).
        engine.set_enabled(false);
        assert!(!mock_v2.is_loaded());
        assert!(engine
            .search_vectors(&store, "咖啡", None, None, None, 10)
            .unwrap()
            .is_none());

        let _ = std::fs::remove_dir_all(dir);
    }
}
