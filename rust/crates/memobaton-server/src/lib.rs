//! MemoBaton Memo HTTP server library.

pub mod api;
mod rule_updates;
pub mod connect;
pub mod stdio;
pub mod tools;
mod policy;
mod oauth;
mod activity;

use memobaton_core::asr::{AsrCancelToken, AsrError, AsrErrorCode, AsrProvider, AsrRequest, AsrUtterance};
use memobaton_core::guided::{ResourceJobRegistry, SharedJobRegistry};
use memobaton_core::host::{build_host_capabilities_with_asr, HostCapabilities};
use memobaton_core::llm::{migrate_llm_secret, LlmConfig};
use memobaton_core::network;
use memobaton_core::ops::VoiceprintProvider;
use memobaton_core::organizer::{OrganizeManager, DEFAULT_ORGANIZE_SETTLE_SECS};
use memobaton_core::plugins::PluginManager;
use memobaton_core::semantic::SemanticEngine;
use memobaton_core::sherpa::SherpaFfiAsrProvider;
use memobaton_core::store::Store;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// In-memory single-use loopback tickets allowing the native desktop host to
/// open the local web console already signed in without putting bearer tokens
/// in URLs, command lines, or logs.
#[derive(Default)]
pub struct ConsoleLaunchTickets {
    inner: Mutex<HashMap<String, (String, Instant)>>,
}

impl ConsoleLaunchTickets {
    const TTL: Duration = Duration::from_secs(60);
    const MAX_ACTIVE: usize = 8;

    fn hash_ticket(ticket: &str) -> String {
        hex::encode(Sha256::digest(ticket.as_bytes()))
    }

    pub fn issue(&self, raw_token: &str) -> String {
        let ticket = memobaton_core::store::mint_token()
            .trim_start_matches("lk_")
            .to_string();
        let key = Self::hash_ticket(&ticket);
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap();
        map.retain(|_, (_, exp)| *exp > now);
        if map.len() >= Self::MAX_ACTIVE {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, (_, exp))| *exp)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(key, (raw_token.to_string(), now + Self::TTL));
        ticket
    }

    pub fn consume(&self, ticket: &str) -> Option<String> {
        let clean = ticket.trim();
        if clean.is_empty() {
            return None;
        }
        let key = Self::hash_ticket(clean);
        let now = Instant::now();
        let mut map = self.inner.lock().unwrap();
        map.retain(|_, (_, exp)| *exp > now);
        map.remove(&key).and_then(|(tok, exp)| (exp > now).then_some(tok))
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub data_dir: std::path::PathBuf,
    pub host: String,
    pub port: u16,
    pub require_token: bool,
    pub read_only_db: bool,
    pub web_dir: Option<std::path::PathBuf>,
    pub mobile_dir: Option<std::path::PathBuf>,
    pub advertised_urls: Vec<String>,
    pub external_access: bool,
    pub organize_settle_secs: u64,
    pub llm_env_override: Option<LlmConfig>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            data_dir: std::path::PathBuf::from("./data"),
            host: "127.0.0.1".to_string(),
            port: 8766,
            require_token: false,
            read_only_db: false,
            web_dir: None,
            mobile_dir: None,
            advertised_urls: Vec::new(),
            external_access: false,
            organize_settle_secs: DEFAULT_ORGANIZE_SETTLE_SECS,
            llm_env_override: None,
        }
    }
}

/// Thin ASR wrapper that routes `TranscriptionWorker` audio to a designated
/// peer center when configured, honors `asr_disabled`, and stays completely
/// transparent (zero overhead) for standalone single-center users.
struct DelegatingAsrProvider {
    inner: Arc<dyn AsrProvider>,
    store: Arc<Store>,
    state: std::sync::OnceLock<std::sync::Weak<AppState>>,
}

impl DelegatingAsrProvider {
    fn new(inner: Arc<dyn AsrProvider>, store: Arc<Store>) -> Self {
        Self {
            inner,
            store,
            state: std::sync::OnceLock::new(),
        }
    }

    fn bind_state(&self, state: std::sync::Weak<AppState>) {
        let _ = self.state.set(state);
    }

    fn active_delegate_target(&self) -> Option<String> {
        let cfg = api::centers::load_asr_delegate_from_store(&self.store);
        if cfg.asr_disabled {
            return None;
        }
        cfg.target_member_id
            .filter(|s| !s.trim().is_empty())
            .filter(|_| {
                memobaton_core::centers::get_group(&self.store)
                    .ok()
                    .flatten()
                    .is_some()
            })
    }
}

impl AsrProvider for DelegatingAsrProvider {
    fn id(&self) -> &'static str {
        if self.active_delegate_target().is_some() {
            "asr.center_delegate"
        } else {
            self.inner.id()
        }
    }

    fn is_available(&self) -> bool {
        let cfg = api::centers::load_asr_delegate_from_store(&self.store);
        if cfg.asr_disabled {
            return false;
        }
        if cfg
            .target_member_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && memobaton_core::centers::get_group(&self.store)
                .ok()
                .flatten()
                .is_some()
        {
            return true;
        }
        self.inner.is_available()
    }

    fn asset_bytes(&self) -> u64 {
        self.inner.asset_bytes()
    }

    fn is_loaded(&self) -> bool {
        self.inner.is_loaded()
    }

    fn load(&self) -> Result<(), AsrError> {
        if self.active_delegate_target().is_some() {
            return Ok(());
        }
        self.inner.load()
    }

    fn unload(&self) {
        self.inner.unload();
    }

    fn transcribe(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<Vec<AsrUtterance>, AsrError> {
        if cancel.is_cancelled() {
            return Err(AsrError {
                code: AsrErrorCode::Cancelled,
                message: "transcription cancelled".into(),
            });
        }
        let cfg = api::centers::load_asr_delegate_from_store(&self.store);
        if cfg.asr_disabled {
            return Err(AsrError {
                code: AsrErrorCode::Unavailable,
                message: "asr_disabled".into(),
            });
        }
        if cfg
            .target_member_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            if let Some(state) = self.state.get().and_then(|w| w.upgrade()) {
                let handle = tokio::runtime::Handle::try_current().map_err(|_| AsrError {
                    code: AsrErrorCode::Unavailable,
                    message: "delegate_offline: async runtime unavailable".into(),
                })?;
                return handle
                    .block_on(api::centers::process_pcm_with_delegate(
                        &state,
                        req.pcm.clone(),
                        req.language.clone(),
                    ))
                    .map_err(|message| AsrError {
                        code: AsrErrorCode::Unavailable,
                        message,
                    });
            }
        }
        self.inner.transcribe(req, cancel)
    }

    fn transcribe_aligned(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<(Vec<AsrUtterance>, Vec<AsrUtterance>), AsrError> {
        if self.active_delegate_target().is_some()
            || api::centers::load_asr_delegate_from_store(&self.store).asr_disabled
        {
            return self.transcribe(req, cancel).map(|rows| (rows, Vec::new()));
        }
        self.inner.transcribe_aligned(req, cancel)
    }

    fn maybe_unload_idle(&self) -> bool {
        self.inner.maybe_unload_idle()
    }
}

pub struct AppState {
    rule_updates: rule_updates::Updates,
    pub update_state: tokio::sync::Mutex<api::updates::ServerUpdateState>,
    activity: activity::Observations,
    policy_sessions: policy::Sessions,
    oauth: std::sync::Mutex<oauth::Grants>,
    pub console_tickets: ConsoleLaunchTickets,
    pub recording_prepare_last: Mutex<Option<Instant>>,
    pub store: Arc<Store>,
    pub plugins: Arc<PluginManager>,
    pub local_asr: Arc<dyn AsrProvider>,
    pub organizer: Arc<OrganizeManager>,
    pub semantic: Arc<SemanticEngine>,
    pub voiceprint: Arc<dyn VoiceprintProvider>,
    pub jobs: SharedJobRegistry,
    pub host: HostCapabilities,
    pub instance_id: String,
    pub require_token: bool,
    pub external_access: bool,
    pub advertised_urls: Vec<String>,
    pub host_bind: String,
    pub port: u16,
    pub version: String,
    pub data_dir: std::path::PathBuf,
    pub web_dir: Option<std::path::PathBuf>,
    pub mobile_dir: Option<std::path::PathBuf>,
    pub desktop_control_url: Option<String>,
    pub desktop_control_token_file: Option<std::path::PathBuf>,
    pub capture_control_url: Option<String>,
    pub capture_control_token_file: Option<std::path::PathBuf>,
    pub center_wake: Arc<tokio::sync::Notify>,
    pub center_claim_receipts: tokio::sync::Mutex<HashMap<(String, String, String), (memobaton_core::centers::EncryptedClaimResponse, Instant)>>,
    pub center_inflight: tokio::sync::Mutex<std::collections::HashSet<String>>,
}

impl AppState {
    pub fn new(config: &ServerConfig) -> Result<Arc<Self>, memobaton_core::store::StoreError> {
        let provider: Arc<dyn AsrProvider> = Arc::new(SherpaFfiAsrProvider::new(
            None,
            Some(config.data_dir.clone()),
        ));
        Self::new_with_asr(config, provider)
    }

    pub fn new_with_asr(
        config: &ServerConfig,
        asr_provider: Arc<dyn AsrProvider>,
    ) -> Result<Arc<Self>, memobaton_core::store::StoreError> {
        let store = Arc::new(Store::open(&config.data_dir, config.read_only_db)?);
        if migrate_llm_secret(&store).is_err() {
            // Keep memory services available. Model resolution fails closed until repaired.
            tracing::warn!("模型凭据迁移失败，模型停用，请检查凭据目录或重新配置");
        }
        let instance_id = store.ensure_instance_id()?;
        let version = memobaton_core::CORE_VERSION.to_string();
        let sherpa_available = asr_provider.is_available();
        let local_asr = Arc::clone(&asr_provider);
        let delegating_asr = Arc::new(DelegatingAsrProvider::new(
            Arc::clone(&asr_provider),
            Arc::clone(&store),
        ));
        let plugins = Arc::new(PluginManager::new_with_asr(
            Arc::clone(&store),
            version.clone(),
            config.read_only_db,
            delegating_asr.clone(),
        ));
        let organizer = plugins.organizer();
        let semantic = plugins.semantic();
        let voiceprint = plugins.voiceprint();
        let saved_delay = store.get_kv(memobaton_core::guided::KV_GUIDED_SETTINGS)?
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|settings| settings.get("voice_silence_secs")?.as_u64());
        organizer.set_settle_secs(saved_delay.unwrap_or(config.organize_settle_secs));
        if config.llm_env_override.is_some() {
            organizer.set_env_llm_config(config.llm_env_override.clone());
        }
        let host = build_host_capabilities_with_asr(sherpa_available);

        let desktop_control_url = std::env::var("MEMOBATON_DESKTOP_CONTROL_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with("http://127.0.0.1:"));
        let desktop_control_token_file = std::env::var_os("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE")
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from);
        let capture_control_url = std::env::var("MEMOBATON_CAPTURE_CONTROL_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with("http://127.0.0.1:"))
            .or_else(|| desktop_control_url.clone());
        let capture_control_token_file = std::env::var_os("MEMOBATON_CAPTURE_CONTROL_TOKEN_FILE")
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| desktop_control_token_file.clone());
        let state = Arc::new(Self {
            rule_updates: Default::default(),
            update_state: tokio::sync::Mutex::new(api::updates::ServerUpdateState::new()),
            activity: Default::default(),
            policy_sessions: Default::default(),
            oauth: Default::default(),
            console_tickets: Default::default(),
            recording_prepare_last: Mutex::new(None),
            store,
            plugins,
            local_asr,
            organizer,
            semantic,
            voiceprint,
            jobs: Arc::new(ResourceJobRegistry::new()),
            host,
            instance_id,
            require_token: config.require_token || !memobaton_core::llm::is_loopback_host(&config.host),
            external_access: config.external_access,
            advertised_urls: config.advertised_urls.clone(),
            host_bind: config.host.clone(),
            port: config.port,
            version,
            data_dir: config.data_dir.clone(),
            web_dir: config.web_dir.clone(),
            mobile_dir: config.mobile_dir.clone(),
            desktop_control_url,
            desktop_control_token_file,
            capture_control_url,
            capture_control_token_file,
            center_wake: Arc::new(tokio::sync::Notify::new()),
            center_claim_receipts: tokio::sync::Mutex::new(HashMap::new()),
            center_inflight: tokio::sync::Mutex::new(std::collections::HashSet::new()),
        });
        delegating_asr.bind_state(Arc::downgrade(&state));
        state.organizer.set_coordinator(Arc::new(
            api::centers::ServerOrganizeCoordinator::new(Arc::downgrade(&state)),
        ));
        state.plugins.reconcile_workers();

        // Automatically prepare the lightweight local ONNX semantic model on startup
        // when semantic search is enabled (default ON), libonnxruntime is present,
        // and auto-downloads aren't disabled (e.g. offline tests).
        let semantic_verified_ready = {
            let status = state.semantic.status(&state.store);
            if status.installed && status.provider == "local_onnx" {
                memobaton_core::guided::verify_builtin_model_integrity(
                    &config.data_dir,
                    &memobaton_core::guided::BUILTIN_SEMANTIC_SPEC,
                )
                .is_ok()
            } else {
                status.installed
            }
        };
        if !cfg!(test)
            && !config.read_only_db
            && !memobaton_core::guided::auto_model_download_disabled()
            && state.plugins.is_enabled("semantic")
            && state.semantic.is_enabled()
            && !state.plugins.is_low_power()
            && !semantic_verified_ready
            && memobaton_core::sherpa::find_onnxruntime_library_with_data_dir(Some(&config.data_dir)).is_some()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let _ = api::spawn_builtin_semantic_job(Arc::clone(&state));
        }

        Ok(state)
    }

    /// Dynamically probe host capabilities (Sherpa ASR & voiceprint) so newly
    /// installed resource packs are reflected immediately without restarting.
    pub fn dynamic_host_capabilities(&self) -> HostCapabilities {
        let mut caps = build_host_capabilities_with_asr(self.plugins.asr_provider().is_available());
        if let Some(sp) = caps.providers.get_mut("speaker.sherpa") {
            if let Some(obj) = sp.as_object_mut() {
                obj.insert(
                    "available".to_string(),
                    serde_json::Value::Bool(self.voiceprint.is_available()),
                );
            }
        }
        caps
    }

    pub fn effective_advertised_urls(&self) -> Vec<String> {
        let mut urls = network::load_advertised_urls(&self.store, &self.advertised_urls);
        // Android registers live LAN and tsnet endpoints at each rebind. A saved
        // reverse proxy must not displace those names from the loopback Host guard.
        if cfg!(target_os = "android") {
            for url in &self.advertised_urls {
                if network::backend_url(url).is_some() && !urls.contains(url) {
                    urls.push(url.clone());
                }
            }
        }
        urls
    }

    pub fn effective_require_token(&self) -> bool {
        self.store.get_effective_require_token(self.require_token)
    }

    pub fn effective_llm_config(&self) -> Option<LlmConfig> {
        self.organizer.effective_llm_config()
    }

    pub fn is_llm_configured(&self) -> bool {
        self.organizer.has_llm()
    }
}
