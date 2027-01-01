//! Built-in capability plugin registry, lifecycle actions and persistence.

use crate::asr::AsrProvider;
use crate::host::{build_host_capabilities_with_asr, HostCapabilities};
use crate::ops::VoiceprintProvider;
use crate::voiceprint_ffi::SherpaFfiVoiceprintProvider;
use crate::organizer::{OrganizeManager, DEFAULT_ORGANIZE_SETTLE_SECS};
use crate::plugin_contract::{
    select_best_component, ComponentCandidate, ComponentSelection, DistributionKind,
    ExecutionLocality, PluginInstallState, PowerProfile, SelectionPreferences, CONTRACT_VERSION,
};
use crate::resources::{check_manifest, CheckOptions, ResourceManifest};
use crate::semantic::{
    load_embedding_config, save_embedding_config, ApiKeyUpdate, SemanticEngine,
};
use crate::sherpa::SherpaFfiAsrProvider;
use crate::store::{Store, StoreError};
use crate::transcription_worker::TranscriptionWorker;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub const KV_PLUGIN_OVERRIDES: &str = "plugins.overrides";
pub const KV_LOW_POWER: &str = "core.low_power";
pub const KV_PLUGIN_CONFIG_PREFIX: &str = "plugins.config.";

/// Exact 12 built-in plugin IDs for Memo Core.
pub const BUILTIN_PLUGIN_IDS: &[&str] = &[
    "capture_http",
    "transcription",
    "mic",
    "voiceprint",
    "devices",
    "semantic",
    "images",
    "tts",
    "insights",
    "mcp_http",
    "skill_api",
    "tailscale_tunnel",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginLifecycle {
    pub can_enable: bool,
    pub can_disable: bool,
    pub can_uninstall: bool,
    pub can_update: bool,
    pub uninstall_scope: String,
    pub update_scope: String,
    pub asset_bytes: u64,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginState {
    pub id: String,
    pub group: String,
    pub version: String,
    pub builtin: bool,
    pub requires: Vec<String>,
    pub provides: Vec<String>,
    pub permissions: Vec<String>,
    /// User/config desired state.
    pub enabled: bool,
    /// Alias of `enabled` for SDK compatibility.
    pub selected: bool,
    /// Dependency / asset readiness.
    pub installed: bool,
    /// Whether runtime resources/models are currently loaded.
    pub loaded: bool,
    /// Actual running background workers owned by this plugin.
    pub running_workers: usize,
    /// Paused solely due to dynamic low-power mode (NOT user disabled).
    pub low_power_paused: bool,
    pub restart_required: bool,
    pub last_error: Option<String>,
    pub effective_state: String,
    /// Alias of `effective_state` for SDK compatibility.
    pub state: String,
    pub install_state: String,
    pub contract_version: String,
    pub lifecycle: PluginLifecycle,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub group: String,
    pub version: String,
    pub contract_version: String,
    pub builtin: bool,
    pub requires: Vec<String>,
    pub provides: Vec<String>,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginsReport {
    pub low_power: bool,
    pub components: BTreeMap<String, PluginState>,
    pub selected: Vec<String>,
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
    pub background_tasks: Vec<String>,
    pub paused_tasks: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginActionResult {
    pub ok: bool,
    pub plugin_id: String,
    pub action: String,
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_implemented: Option<bool>,
    pub restart_required: bool,
    pub stop_failed: bool,
    pub preserves: Vec<String>,
    pub reclaimable_bytes: u64,
    pub message: String,
    pub plugin: PluginState,
    pub plugins: PluginsReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LowPowerStatus {
    pub low_power: bool,
    pub background_tasks: Vec<String>,
    pub paused_tasks: Vec<String>,
}

#[derive(Debug, Clone)]
struct PluginSpec {
    id: &'static str,
    group: &'static str,
    default_enabled: bool,
    default_installed: bool,
    requires: &'static [&'static str],
    provides: &'static [&'static str],
    permissions: &'static [&'static str],
    uninstall_scope: &'static str,
    update_scope: &'static str,
}

const SPEECH: [&str; 2] = ["transcription", "voiceprint"];

const SPECS: &[PluginSpec] = &[
    PluginSpec {
        id: "capture_http",
        group: "capture",
        default_enabled: true,
        default_installed: true,
        requires: &[],
        provides: &["audio.ingest.http"],
        permissions: &["audio:write", "network:listen"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "transcription",
        group: "recognition",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["asr.provider", "transcript.segment"],
        permissions: &["audio:read"],
        uninstall_scope: "assets_and_state",
        update_scope: "assets",
    },
    PluginSpec {
        id: "mic",
        group: "capture",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["audio.input"],
        permissions: &["audio:read"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "voiceprint",
        group: "recognition",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["speaker.identity"],
        permissions: &["audio:read"],
        uninstall_scope: "assets_and_state",
        update_scope: "assets",
    },
    PluginSpec {
        id: "devices",
        group: "capture",
        default_enabled: true,
        default_installed: true,
        requires: &[],
        provides: &["device.input"],
        permissions: &["network:listen"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "semantic",
        group: "memory",
        default_enabled: true,
        default_installed: false,
        requires: &[],
        provides: &["embedding.provider"],
        permissions: &[],
        uninstall_scope: "assets_and_state",
        update_scope: "assets",
    },
    PluginSpec {
        id: "images",
        group: "capture",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["image.input"],
        permissions: &["filesystem:read"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "tts",
        group: "output",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["tts.provider"],
        permissions: &["audio:output"],
        uninstall_scope: "assets_and_state",
        update_scope: "assets",
    },
    PluginSpec {
        id: "insights",
        group: "insight",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["memory.insights"],
        permissions: &["memory:read", "memory:write"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "mcp_http",
        group: "access",
        default_enabled: true,
        default_installed: true,
        requires: &[],
        provides: &["transport.mcp.http"],
        permissions: &["network:listen"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "skill_api",
        group: "access",
        default_enabled: true,
        default_installed: true,
        requires: &[],
        provides: &["transport.skill.http"],
        permissions: &["network:listen"],
        uninstall_scope: "state_only",
        update_scope: "host_package",
    },
    PluginSpec {
        id: "tailscale_tunnel",
        group: "access",
        default_enabled: false,
        default_installed: false,
        requires: &[],
        provides: &["network.tunnel.tailscale"],
        permissions: &["network:listen"],
        uninstall_scope: "assets_and_state",
        update_scope: "host_package",
    },
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedOverrides {
    #[serde(default)]
    enabled: BTreeMap<String, bool>,
    #[serde(default)]
    uninstalled: BTreeSet<String>,
}

struct ManagerInner {
    overrides: PersistedOverrides,
    low_power: bool,
    restart_required: BTreeSet<String>,
    last_errors: BTreeMap<String, String>,
    transcription_worker: Option<TranscriptionWorker>,
}

pub struct PluginManager {
    inner: Mutex<ManagerInner>,
    speech_stop: tokio::sync::Notify,
    semantic_stop: Arc<tokio::sync::Notify>,
    store: Arc<Store>,
    version: String,
    read_only: bool,
    asr_provider: Arc<dyn AsrProvider>,
    asr_last_error: Arc<Mutex<Option<String>>>,
    semantic: Arc<SemanticEngine>,
    voiceprint: Arc<dyn VoiceprintProvider>,
    organizer: Arc<OrganizeManager>,
}

impl PluginManager {
    pub fn new(store: Arc<Store>, version: impl Into<String>, read_only: bool) -> Self {
        let data_dir = store.db_path.parent().map(|p| p.to_path_buf());
        let provider: Arc<dyn AsrProvider> = Arc::new(SherpaFfiAsrProvider::new(None, data_dir));
        Self::new_with_asr(store, version, read_only, provider)
    }

    pub fn new_with_asr(
        store: Arc<Store>,
        version: impl Into<String>,
        read_only: bool,
        asr_provider: Arc<dyn AsrProvider>,
    ) -> Self {
        let semantic = Arc::new(SemanticEngine::new());
        let data_dir = store.db_path.parent().map(|p| p.to_path_buf());
        let voiceprint: Arc<dyn VoiceprintProvider> =
            Arc::new(SherpaFfiVoiceprintProvider::new(data_dir));
        Self::new_with_providers(store, version, read_only, asr_provider, semantic, voiceprint)
    }

    pub fn new_with_providers(
        store: Arc<Store>,
        version: impl Into<String>,
        read_only: bool,
        asr_provider: Arc<dyn AsrProvider>,
        semantic: Arc<SemanticEngine>,
        voiceprint: Arc<dyn VoiceprintProvider>,
    ) -> Self {
        let overrides = store
            .get_kv(KV_PLUGIN_OVERRIDES)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<PersistedOverrides>(&s).ok())
            .unwrap_or_default();
        let low_power = store
            .get_kv(KV_LOW_POWER)
            .ok()
            .flatten()
            .map(|s| s == "true" || s == "1")
            .unwrap_or(false);

        semantic.set_low_power(low_power);
        // Semantic search is ON by default; preserve explicit user opt-out.
        let semantic_enabled = overrides
            .enabled
            .get("semantic")
            .copied()
            .unwrap_or(true);
        if semantic_enabled && !overrides.uninstalled.contains("semantic") {
            let _ = semantic.reload_from_store(&store);
        } else {
            semantic.set_enabled(false);
        }

        let organizer = Arc::new(OrganizeManager::new(
            Arc::clone(&store),
            DEFAULT_ORGANIZE_SETTLE_SECS,
        ));
        Self {
            speech_stop: tokio::sync::Notify::new(),
            semantic_stop: Arc::new(tokio::sync::Notify::new()),
            inner: Mutex::new(ManagerInner {
                overrides,
                low_power,
                restart_required: BTreeSet::new(),
                last_errors: BTreeMap::new(),
                transcription_worker: None,
            }),
            store,
            version: version.into(),
            read_only,
            asr_provider,
            asr_last_error: Arc::new(Mutex::new(None)),
            semantic,
            voiceprint,
            organizer,
        }
    }

    pub fn organizer(&self) -> Arc<OrganizeManager> {
        Arc::clone(&self.organizer)
    }

    pub fn asr_provider(&self) -> Arc<dyn AsrProvider> {
        Arc::clone(&self.asr_provider)
    }

    pub fn semantic(&self) -> Arc<SemanticEngine> {
        Arc::clone(&self.semantic)
    }

    pub fn voiceprint(&self) -> Arc<dyn VoiceprintProvider> {
        Arc::clone(&self.voiceprint)
    }

    /// Wake the transcription queue worker immediately after new audio is committed.
    pub fn notify_transcription_queue(&self) {
        let inner = self.inner.lock().unwrap();
        if let Some(worker) = inner.transcription_worker.as_ref() {
            worker.notify();
        }
    }

    /// Reconcile background workers (must be called inside a Tokio runtime).
    pub fn reconcile_workers(&self) {
        let mut inner = self.inner.lock().unwrap();
        self.reconcile_transcription_locked(&mut inner);
        self.organizer.set_paused(inner.low_power || self.read_only);
        if !self.read_only {
            self.organizer.start_worker();
        }
    }

    /// Subscribe before spawning startup work. notify_waiters also wakes an
    /// unpolled subscription, even if the user immediately resumes the feature.
    pub fn semantic_download_pause(&self) -> tokio::sync::futures::OwnedNotified {
        Arc::clone(&self.semantic_stop).notified_owned()
    }

    /// A pending model transfer can stop without leaving a polling task.
    pub async fn wait_for_speech_pause(&self) {
        loop {
            let stopped = self.speech_stop.notified();
            if !self.is_enabled("transcription") || self.is_low_power() || self.read_only {
                return;
            }
            stopped.await;
        }
    }

    pub fn stop_all_workers(&self) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(mut worker) = inner.transcription_worker.take() {
            worker.stop();
        }
        drop(inner);
        self.organizer.stop();
        self.asr_provider.unload();
        self.semantic.unload();
        self.voiceprint.unload();
    }

    pub fn manifests(&self) -> Vec<PluginManifest> {
        SPECS
            .iter()
            .map(|s| PluginManifest {
                id: s.id.to_string(),
                group: s.group.to_string(),
                version: "builtin".to_string(),
                contract_version: CONTRACT_VERSION.to_string(),
                builtin: true,
                requires: s.requires.iter().map(|r| r.to_string()).collect(),
                provides: s.provides.iter().map(|p| p.to_string()).collect(),
                permissions: s.permissions.iter().map(|p| p.to_string()).collect(),
            })
            .collect()
    }

    pub fn is_enabled(&self, plugin_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        Self::is_enabled_locked(&inner, plugin_id)
    }

    pub fn is_explicitly_disabled_or_uninstalled(&self, plugin_id: &str) -> bool {
        let inner = self.inner.lock().unwrap();
        inner.overrides.enabled.get(plugin_id) == Some(&false)
            || inner.overrides.uninstalled.contains(plugin_id)
    }

    fn speech_opted_out(inner: &ManagerInner) -> bool {
        SPEECH.iter().any(|&id| {
            inner.overrides.enabled.get(id) == Some(&false)
                || inner.overrides.uninstalled.contains(id)
        })
    }

    /// Check opt-out and persist both parts under one lock. A delayed upload
    /// cannot undo a disable that completed after the upload was accepted.
    pub fn prepare_speech_recognition(&self, automatic: bool) -> Result<bool, PluginActionError> {
        let mut inner = self.inner.lock().unwrap();
        if automatic && Self::speech_opted_out(&inner) {
            return Ok(false);
        }
        if !SPEECH.iter().all(|&id| Self::is_enabled_locked(&inner, id)) {
            self.enable_locked(&mut inner, find_spec("transcription")?)?;
        }
        Ok(true)
    }

    /// A delayed model job must respect a disable or provider switch made
    /// while downloading. Under the plugin lock use the current preference.
    pub fn activate_downloaded_semantic(&self) -> Result<bool, String> {
        let mut inner = self.inner.lock().unwrap();
        if !Self::is_enabled_locked(&inner, "semantic") || inner.low_power
            || inner.overrides.uninstalled.contains("semantic")
        {
            return Ok(false);
        }
        let mut cfg = load_embedding_config(&self.store).map_err(|e| e.to_string())?;
        if !cfg.enabled || !matches!(cfg.normalized_provider().as_str(), "" | "local_onnx") {
            return Ok(false);
        }
        cfg.provider = "local_onnx".into();
        cfg.model = "bge-small-zh-v1.5".into();
        save_embedding_config(&self.store, &cfg, ApiKeyUpdate::Keep).map_err(|e| e.to_string())?;
        self.semantic.reload_from_store(&self.store)?;
        let status = self.semantic.status(&self.store);
        if !status.installed {
            return Err(status.last_error.unwrap_or_else(|| "语义模型尚不可用".into()));
        }
        inner.last_errors.remove("semantic");
        Ok(true)
    }

    /// The provider handles are shared with explicit enrollment. Invalidate
    /// only the changed model; the next request loads the new weights lazily.
    pub fn model_changed(&self, kind: &str) {
        let mut inner = self.inner.lock().unwrap();
        match kind {
            "asr" | "sherpa" => {
                self.asr_provider.unload();
                *self.asr_last_error.lock().unwrap() = None;
            }
            "voiceprint" => self.voiceprint.unload(),
            _ => return,
        }
        self.reconcile_transcription_locked(&mut inner);
        if let Some(worker) = inner.transcription_worker.as_ref() {
            worker.notify();
        }
    }

    pub fn is_low_power(&self) -> bool {
        self.inner.lock().unwrap().low_power
    }

    pub fn set_low_power(&self, enabled: bool) -> Result<LowPowerStatus, StoreError> {
        if !self.read_only {
            self.store
                .set_kv(KV_LOW_POWER, if enabled { "true" } else { "false" })?;
        }
        let mut inner = self.inner.lock().unwrap();
        inner.low_power = enabled;
        if enabled {
            self.semantic_stop.notify_waiters();
        }
        self.reconcile_transcription_locked(&mut inner);
        self.organizer.set_paused(enabled || self.read_only);
        self.semantic.set_low_power(enabled);
        Ok(self.low_power_status_locked(&inner))
    }

    pub fn low_power_status(&self) -> LowPowerStatus {
        let inner = self.inner.lock().unwrap();
        self.low_power_status_locked(&inner)
    }

    pub fn report(&self) -> PluginsReport {
        let inner = self.inner.lock().unwrap();
        self.build_report_locked(&inner)
    }

    pub fn enable(&self, plugin_id: &str) -> Result<PluginActionResult, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        let mut inner = self.inner.lock().unwrap();
        self.enable_locked(&mut inner, spec)?;
        let report = self.build_report_locked(&inner);
        let plugin = report.components[spec.id].clone();
        Ok(PluginActionResult {
            ok: true,
            plugin_id: spec.id.to_string(),
            action: "enable".to_string(),
            dry_run: false,
            check_only: None,
            available: None,
            updated: None,
            check_implemented: None,
            restart_required: false,
            stop_failed: false,
            preserves: preserves_list(),
            reclaimable_bytes: 0,
            message: format!("插件 {} 已启用", spec.id),
            plugin,
            plugins: report,
        })
    }

    fn enable_locked(
        &self,
        inner: &mut ManagerInner,
        spec: &PluginSpec,
    ) -> Result<(), PluginActionError> {
        // Resolve the manifest once under the same lock and commit all switches together.
        let mut pending = vec![spec.id];
        // Recognition is not a hard dependency of capture. First-use mic
        // activation may request it, but recording-only mode is persistent.
        if SPEECH.contains(&spec.id) || (spec.id == "mic" && !Self::speech_opted_out(inner)) {
            pending.extend(SPEECH);
        }
        let mut affected = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if affected.insert(id) {
                pending.extend_from_slice(find_spec(id)?.requires);
            }
        }
        // Enabling another input must not clear a running dependency's diagnostics.
        affected.retain(|&id| id == spec.id || !Self::is_enabled_locked(inner, id)
            || inner.overrides.uninstalled.contains(id));
        let previous = inner.overrides.clone();
        for &id in &affected {
            inner.overrides.enabled.insert(id.to_string(), true);
            inner.overrides.uninstalled.remove(id);
        }
        if let Err(err) = self.persist_overrides_locked(inner) {
            inner.overrides = previous;
            return Err(err.into());
        }
        for &id in &affected {
            inner.last_errors.remove(id);
            inner.restart_required.remove(id);
        }
        if affected.contains("transcription") {
            *self.asr_last_error.lock().unwrap() = None;
        }
        if spec.id == "semantic" {
            // The engine also handles auto-discovery without a named provider.
            // A second cached missing-model error here masks later successful installs.
            if let Err(err) = self.semantic.reload_from_store(&self.store) {
                self.semantic.set_enabled(false);
                inner.last_errors.insert("semantic".into(), err);
            }
        }
        self.reconcile_transcription_locked(inner);
        Ok(())
    }

    fn disable_locked(
        &self,
        inner: &mut ManagerInner,
        id: &str,
        uninstall: bool,
    ) -> Result<(), PluginActionError> {
        let previous = inner.overrides.clone();
        let affected = if SPEECH.contains(&id) { &SPEECH[..] } else { std::slice::from_ref(&id) };
        for &key in affected {
            inner.overrides.enabled.insert(key.to_string(), false);
        }
        if uninstall {
            inner.overrides.uninstalled.insert(id.to_string());
        }
        if let Err(err) = self.persist_overrides_locked(inner) {
            inner.overrides = previous;
            return Err(err.into());
        }
        for &key in affected {
            inner.restart_required.remove(key);
            inner.last_errors.remove(key);
        }
        if SPEECH.contains(&id) {
            *self.asr_last_error.lock().unwrap() = None;
        }
        if id == "semantic" {
            self.semantic_stop.notify_waiters();
            self.semantic.set_enabled(false);
            self.semantic.unload();
        }
        self.reconcile_transcription_locked(inner);
        Ok(())
    }

    pub fn disable(&self, plugin_id: &str) -> Result<PluginActionResult, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        let mut inner = self.inner.lock().unwrap();
        self.disable_locked(&mut inner, spec.id, false)?;

        let report = self.build_report_locked(&inner);
        let plugin = report.components[spec.id].clone();
        Ok(PluginActionResult {
            ok: true,
            plugin_id: spec.id.to_string(),
            action: "disable".to_string(),
            dry_run: false,
            check_only: None,
            available: None,
            updated: None,
            check_implemented: None,
            restart_required: false,
            stop_failed: false,
            preserves: preserves_list(),
            reclaimable_bytes: 0,
            message: format!("插件 {} 已停用", spec.id),
            plugin,
            plugins: report,
        })
    }

    /// Uninstall plugin state/assets ONLY — never deletes core memories, segments, or audio.
    pub fn uninstall(
        &self,
        plugin_id: &str,
        dry_run: bool,
    ) -> Result<PluginActionResult, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        let mut inner = self.inner.lock().unwrap();
        if !dry_run {
            self.disable_locked(&mut inner, spec.id, true)?;
        }

        let report = self.build_report_locked(&inner);
        let plugin = report.components[spec.id].clone();
        let message = if dry_run {
            format!("预览卸载 {}：将保留所有记忆、转写和录音数据", spec.id)
        } else {
            format!("插件 {} 已卸载，核心记忆/转写/录音均已保留", spec.id)
        };
        Ok(PluginActionResult {
            ok: true,
            plugin_id: spec.id.to_string(),
            action: "uninstall".to_string(),
            dry_run,
            check_only: None,
            available: None,
            updated: None,
            check_implemented: None,
            restart_required: false,
            stop_failed: false,
            preserves: preserves_list(),
            reclaimable_bytes: 0,
            message,
            plugin,
            plugins: report,
        })
    }

    pub fn update(
        &self,
        plugin_id: &str,
        check_only: bool,
        base_url: Option<&str>,
    ) -> Result<PluginActionResult, PluginActionError> {
        self.update_with_manifest(plugin_id, check_only, base_url, None)
    }

    pub fn update_with_manifest(
        &self,
        plugin_id: &str,
        check_only: bool,
        base_url: Option<&str>,
        manifest: Option<&ResourceManifest>,
    ) -> Result<PluginActionResult, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        let inner = self.inner.lock().unwrap();
        let report = self.build_report_locked(&inner);
        let plugin = report.components[spec.id].clone();
        if let Some(m) = manifest {
            let check = check_manifest(&self.store, m, &CheckOptions::strict());
            let message = if check.accepted {
                format!(
                    "资源包清单 {}@{} 验签与兼容性检查通过（Ed25519 已验证）",
                    m.id, m.version
                )
            } else {
                let details: Vec<&str> = check.reasons.iter().map(|r| r.message.as_str()).collect();
                format!(
                    "资源包清单 {}@{} 未通过校验: {}",
                    m.id,
                    m.version,
                    details.join("；")
                )
            };
            return Ok(PluginActionResult {
                ok: check.accepted,
                plugin_id: spec.id.to_string(),
                action: "update".to_string(),
                dry_run: check_only,
                check_only: Some(check_only),
                available: Some(check.accepted),
                updated: Some(false),
                check_implemented: Some(true),
                restart_required: false,
                stop_failed: false,
                preserves: preserves_list(),
                reclaimable_bytes: 0,
                message,
                plugin,
                plugins: report,
            });
        }
        let source_note = base_url
            .filter(|u| !u.trim().is_empty())
            .map(|u| format!("（索引 {u}）"))
            .unwrap_or_default();
        let message = if check_only {
            format!(
                "随宿主包更新，当前未实现在线版本检查（update_scope={}，内置版本 {}）{source_note}；模型资源包请使用 /api/admin/resources",
                spec.update_scope, self.version
            )
        } else {
            format!(
                "随宿主包更新，当前不支持在线更新（update_scope={}，内置版本 {}）{source_note}；模型资源包请使用 /api/admin/resources",
                spec.update_scope, self.version
            )
        };
        Ok(PluginActionResult {
            ok: true,
            plugin_id: spec.id.to_string(),
            action: "update".to_string(),
            dry_run: check_only,
            check_only: Some(check_only),
            available: Some(false),
            updated: Some(false),
            check_implemented: Some(false),
            restart_required: false,
            stop_failed: false,
            preserves: preserves_list(),
            reclaimable_bytes: 0,
            message,
            plugin,
            plugins: report,
        })
    }

    pub fn get_plugin_config(&self, plugin_id: &str) -> Result<Value, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        if spec.id == "semantic" {
            let cfg = load_embedding_config(&self.store)?;
            return Ok(cfg.sanitized_view());
        }
        let key = format!("{KV_PLUGIN_CONFIG_PREFIX}{}", spec.id);
        let raw = self.store.get_kv(&key)?;
        match raw {
            Some(s) => Ok(serde_json::from_str::<Value>(&s).unwrap_or_else(|_| json!({}))),
            None => Ok(json!({})),
        }
    }

    pub fn plugin_config_schema(plugin_id: &str) -> Result<Value, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        let schema = match spec.id {
            "semantic" => json!({
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" },
                    "provider": { "type": "string", "enum": ["", "openai_compat", "ollama", "host_injected"] },
                    "base_url": { "type": "string" },
                    "model": { "type": "string" },
                    "min_score": { "type": "number", "minimum": -1.0, "maximum": 1.0 },
                    "cloud_consent": { "type": "boolean" }
                }
            }),
            _ => json!({
                "type": "object",
                "properties": {}
            }),
        };
        Ok(schema)
    }

    pub fn set_plugin_config(
        &self,
        plugin_id: &str,
        config: Value,
    ) -> Result<Value, PluginActionError> {
        let spec = find_spec(plugin_id)?;
        if self.read_only {
            return Err(PluginActionError::Store(StoreError::ReadOnly.to_string()));
        }
        let Some(obj) = config.as_object() else {
            return Err(PluginActionError::Invalid("plugin config must be a JSON object".into()));
        };
        for key in obj.keys() {
            let lower = key.to_ascii_lowercase();
            // For semantic plugin, `api_key` and `clear_api_key` are intercepted and
            // routed strictly to the isolated `.secrets/` file store (never SQLite app_kv).
            if spec.id == "semantic" && (lower == "api_key" || lower == "clear_api_key") {
                continue;
            }
            if lower.contains("api_key")
                || lower.contains("secret")
                || lower.contains("password")
                || lower == "token"
                || lower.ends_with("_token")
            {
                return Err(PluginActionError::Invalid(format!(
                    "secret field `{key}` is not allowed in plugin config"
                )));
            }
        }
        if spec.id == "semantic" {
            let mut inner = self.inner.lock().unwrap();
            let mut cur = load_embedding_config(&self.store)?;
            if let Some(v) = obj.get("enabled").and_then(Value::as_bool) {
                cur.enabled = v;
            }
            if let Some(v) = obj.get("provider").and_then(Value::as_str) {
                cur.provider = v.trim().to_string();
            }
            if let Some(v) = obj.get("base_url").and_then(Value::as_str) {
                cur.base_url = v.trim().to_string();
            }
            if let Some(v) = obj.get("model").and_then(Value::as_str) {
                cur.model = v.trim().to_string();
            }
            if let Some(value) = obj.get("min_score") {
                let score = value.as_f64().filter(|v| (-1.0..=1.0).contains(v))
                    .ok_or_else(|| PluginActionError::Invalid("相似度阈值应为 -1 到 1 的数值".into()))?;
                cur.min_score = score as f32;
                if obj.len() == 1 {
                    // A threshold preference does not rebind or unload the current model.
                    save_embedding_config(&self.store, &cur, ApiKeyUpdate::Keep)?;
                    self.semantic.set_min_score(cur.min_score);
                    return Ok(cur.sanitized_view());
                }
            }
            if let Some(v) = obj.get("cloud_consent").and_then(Value::as_bool) {
                cur.cloud_consent = v;
            }
            let key_update = if obj.get("clear_api_key").and_then(Value::as_bool) == Some(true) {
                ApiKeyUpdate::Clear
            } else if let Some(raw_key) = obj.get("api_key").and_then(Value::as_str) {
                let trimmed = raw_key.trim();
                if trimmed.is_empty() {
                    ApiKeyUpdate::Keep
                } else {
                    cur.api_key = trimmed.to_string();
                    ApiKeyUpdate::Set(trimmed.to_string())
                }
            } else {
                ApiKeyUpdate::Keep
            };
            cur.validate().map_err(PluginActionError::Invalid)?;
            save_embedding_config(&self.store, &cur, key_update)?;
            if !cur.enabled {
                self.semantic_stop.notify_waiters();
            }
            self.semantic.set_min_score(cur.min_score);
            // Strictly honor plugin enabled state: never enable engine while plugin is disabled.
            let plugin_on = Self::is_enabled_locked(&inner, "semantic");
            if plugin_on && cur.enabled {
                if self.semantic.reload_from_store(&self.store).is_ok() {
                    inner.last_errors.remove("semantic");
                }
            } else {
                self.semantic.set_enabled(false);
            }
            return Ok(cur.sanitized_view());
        }
        let key = format!("{KV_PLUGIN_CONFIG_PREFIX}{}", spec.id);
        let raw = serde_json::to_string(&config)
            .map_err(|e| PluginActionError::Invalid(e.to_string()))?;
        self.store.set_kv(&key, &raw)?;
        Ok(config)
    }

    pub fn plan_components(
        &self,
        prefs: &SelectionPreferences,
        capability_id: Option<&str>,
    ) -> (ComponentSelection, Vec<ComponentCandidate>) {
        let host = build_host_capabilities_with_asr(self.asr_provider.is_available());
        let profile = host.to_match_profile();
        let all_candidates = self.component_candidates(&host);
        let filtered: Vec<ComponentCandidate> = match capability_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some("asr") | Some("asr.provider") => all_candidates
                .into_iter()
                .filter(|c| c.component_id.starts_with("asr."))
                .collect(),
            Some("embedding") | Some("embedding.provider") => all_candidates
                .into_iter()
                .filter(|c| c.component_id.starts_with("embedding."))
                .collect(),
            Some("speaker") | Some("speaker.identity") => all_candidates
                .into_iter()
                .filter(|c| c.component_id.starts_with("speaker."))
                .collect(),
            Some(cap) => all_candidates
                .into_iter()
                .filter(|c| c.component_id.contains(cap))
                .collect(),
            None => all_candidates,
        };
        let selection = select_best_component(&filtered, &profile, prefs);
        (selection, filtered)
    }

    fn component_candidates(&self, host: &HostCapabilities) -> Vec<ComponentCandidate> {
        let mut out = vec![
            ComponentCandidate {
                component_id: "core.memory.sqlite_fts5".to_string(),
                platforms: vec!["*".to_string()],
                architectures: vec!["*".to_string()],
                required_runtimes: vec!["rust".to_string()],
                required_host_features: Vec::new(),
                preferred_accelerators: Vec::new(),
                min_ram_mb: 32,
                execution_locality: ExecutionLocality::Local,
                distribution: DistributionKind::Builtin,
                power_profile: PowerProfile::Low,
                requires_cloud_consent: false,
                priority: 100,
            },
            ComponentCandidate {
                component_id: "capture.http.builtin".to_string(),
                platforms: vec!["*".to_string()],
                architectures: vec!["*".to_string()],
                required_runtimes: vec!["rust".to_string()],
                required_host_features: vec!["network_listener".to_string()],
                preferred_accelerators: Vec::new(),
                min_ram_mb: 16,
                execution_locality: ExecutionLocality::Local,
                distribution: DistributionKind::Builtin,
                power_profile: PowerProfile::Low,
                requires_cloud_consent: false,
                priority: 90,
            },
        ];
        if self.asr_provider.is_available() {
            out.push(ComponentCandidate {
                component_id: "asr.local_sherpa".to_string(),
                platforms: vec![host.platform.clone()],
                architectures: vec![host.architecture.clone()],
                required_runtimes: vec!["rust".to_string()],
                required_host_features: Vec::new(),
                preferred_accelerators: Vec::new(),
                min_ram_mb: 256,
                execution_locality: ExecutionLocality::Local,
                distribution: DistributionKind::HostPackage,
                power_profile: PowerProfile::Balanced,
                requires_cloud_consent: false,
                priority: 80,
            });
        }
        if self.voiceprint.is_available() {
            out.push(ComponentCandidate {
                component_id: "speaker.local_provider".to_string(),
                platforms: vec![host.platform.clone()],
                architectures: vec![host.architecture.clone()],
                required_runtimes: vec!["rust".to_string()],
                required_host_features: Vec::new(),
                preferred_accelerators: Vec::new(),
                min_ram_mb: 128,
                execution_locality: ExecutionLocality::Local,
                distribution: DistributionKind::HostPackage,
                power_profile: PowerProfile::Balanced,
                requires_cloud_consent: false,
                priority: 60,
            });
        }
        out.push(ComponentCandidate {
            component_id: "embedding.remote_openai_compat".to_string(),
            platforms: vec!["*".to_string()],
            architectures: vec!["*".to_string()],
            required_runtimes: vec!["rust".to_string()],
            required_host_features: Vec::new(),
            preferred_accelerators: Vec::new(),
            min_ram_mb: 0,
            execution_locality: ExecutionLocality::Remote,
            distribution: DistributionKind::Builtin,
            power_profile: PowerProfile::Low,
            requires_cloud_consent: true,
            priority: 40,
        });
        out.push(ComponentCandidate {
            component_id: "asr.remote_openai_compat".to_string(),
            platforms: vec!["*".to_string()],
            architectures: vec!["*".to_string()],
            required_runtimes: vec!["rust".to_string()],
            required_host_features: Vec::new(),
            preferred_accelerators: Vec::new(),
            min_ram_mb: 0,
            execution_locality: ExecutionLocality::Remote,
            distribution: DistributionKind::Builtin,
            power_profile: PowerProfile::Low,
            requires_cloud_consent: true,
            priority: 30,
        });
        out
    }

    fn persist_overrides_locked(&self, inner: &ManagerInner) -> Result<(), StoreError> {
        if self.read_only {
            return Ok(());
        }
        let json = serde_json::to_string(&inner.overrides).unwrap_or_else(|_| "{}".to_string());
        self.store.set_kv(KV_PLUGIN_OVERRIDES, &json)
    }

    fn is_enabled_locked(inner: &ManagerInner, plugin_id: &str) -> bool {
        let Some(spec) = SPECS.iter().find(|s| s.id == plugin_id) else {
            return false;
        };
        inner
            .overrides
            .enabled
            .get(spec.id)
            .copied()
            .unwrap_or(spec.default_enabled)
    }

    fn reconcile_transcription_locked(&self, inner: &mut ManagerInner) {
        let enabled = Self::is_enabled_locked(inner, "transcription");
        let uninstalled = inner.overrides.uninstalled.contains("transcription");
        let installed = !uninstalled && self.asr_provider.is_available();
        if !enabled || inner.low_power || self.read_only {
            self.speech_stop.notify_waiters();
        }
        let should_run = enabled && installed && !inner.low_power && !self.read_only;

        if should_run {
            if inner.transcription_worker.is_some() {
                return;
            }
            let err_slot = Arc::clone(&self.asr_last_error);
            let on_failure = Arc::clone(&self.organizer);
            let on_error: Arc<dyn Fn(Option<String>) + Send + Sync> = Arc::new(move |err| {
                if err.is_some() {
                    // A failed last clip must not strand the successful prefix.
                    on_failure.notify_new_segments();
                }
                *err_slot.lock().unwrap() = err;
            });
            let org = Arc::clone(&self.organizer);
            let sem = Arc::clone(&self.semantic);
            let store_for_cb = Arc::clone(&self.store);
            let on_complete: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                org.notify_new_segments();
                sem.spawn_background_index(Arc::clone(&store_for_cb), 16);
            });
            let worker = TranscriptionWorker::spawn_with_voiceprint(
                Arc::clone(&self.store),
                Arc::clone(&self.asr_provider),
                // An unavailable provider is a retryable stage, not a request
                // to silently transcribe without identifying speakers.
                Some(Arc::clone(&self.voiceprint)),
                on_error,
                on_complete,
            );
            inner.transcription_worker = Some(worker);
        } else {
            if let Some(mut worker) = inner.transcription_worker.take() {
                worker.stop();
            }
            self.asr_provider.unload();
            self.voiceprint.unload();
        }
    }

    fn low_power_status_locked(&self, inner: &ManagerInner) -> LowPowerStatus {
        let transcription_enabled = Self::is_enabled_locked(inner, "transcription");
        let transcription_installed = !inner.overrides.uninstalled.contains("transcription")
            && self.asr_provider.is_available();
        let mut background_tasks = Vec::new();
        let mut paused_tasks = Vec::new();
        if inner.transcription_worker.is_some() {
            background_tasks.push("transcription-queue".to_string());
        } else if transcription_enabled && transcription_installed && inner.low_power {
            paused_tasks.push("transcription-queue".to_string());
        }
        if self.organizer.is_worker_running() && self.organizer.has_llm() {
            if inner.low_power {
                paused_tasks.push("memory-organize".to_string());
            } else {
                background_tasks.push("memory-organize".to_string());
            }
        }
        LowPowerStatus {
            low_power: inner.low_power,
            background_tasks,
            paused_tasks,
        }
    }

    fn build_report_locked(&self, inner: &ManagerInner) -> PluginsReport {
        let mut components = BTreeMap::new();
        let mut selected = Vec::new();
        let mut enabled_list = Vec::new();
        let mut disabled_list = Vec::new();

        let semantic_status = self.semantic.status(&self.store);
        let host_tsnet_active = crate::network::host_tsnet_status().is_some();
        for spec in SPECS {
            let is_host_tsnet = spec.id == "tailscale_tunnel" && host_tsnet_active;
            let enabled = is_host_tsnet || Self::is_enabled_locked(inner, spec.id);
            let uninstalled = inner.overrides.uninstalled.contains(spec.id);
            let installed = match spec.id {
                "tailscale_tunnel" if host_tsnet_active => true,
                "transcription" => !uninstalled && self.asr_provider.is_available(),
                "semantic" => !uninstalled && semantic_status.installed,
                "voiceprint" => !uninstalled && self.voiceprint.is_available(),
                _ => !uninstalled && spec.default_installed,
            };
            let low_power_paused = matches!(spec.id, "insights" | "transcription" | "voiceprint" | "semantic")
                && enabled
                && installed
                && inner.low_power;
            let running_workers = if spec.id == "transcription" && inner.transcription_worker.is_some() {
                1
            } else if is_host_tsnet {
                1
            } else if matches!(spec.id, "capture_http" | "mcp_http" | "skill_api") && enabled {
                1
            } else {
                0
            };
            let loaded = match spec.id {
                "transcription" => self.asr_provider.is_loaded(),
                "semantic" => semantic_status.loaded,
                "voiceprint" => self.voiceprint.is_loaded(),
                _ => enabled && installed,
            };
            let asset_bytes = match spec.id {
                "transcription" if installed => self.asr_provider.asset_bytes(),
                "semantic" if installed => semantic_status.asset_bytes,
                "voiceprint" if installed => self.voiceprint.asset_bytes(),
                _ => 0,
            };
            let restart_required = inner.restart_required.contains(spec.id);
            let last_error = match spec.id {
                "transcription" => inner
                    .last_errors
                    .get(spec.id)
                    .cloned()
                    .or_else(|| self.asr_last_error.lock().unwrap().clone()),
                "semantic" => inner
                    .last_errors
                    .get(spec.id)
                    .cloned()
                    .or_else(|| semantic_status.last_error.clone()),
                _ => inner.last_errors.get(spec.id).cloned(),
            };

            let effective_state = if !enabled {
                "disabled"
            } else if last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("missing_model"))
            {
                "missing_model"
            } else if last_error.is_some() {
                "error"
            } else if low_power_paused {
                "low_power_paused"
            } else if restart_required {
                "restart_required"
            } else if running_workers > 0 {
                "running"
            } else if installed {
                "ready"
            } else if matches!(spec.id, "semantic" | "transcription") {
                "missing_model"
            } else {
                "missing_dependency"
            };

            let install_state = if uninstalled {
                PluginInstallState::NotInstalled
            } else if last_error.is_some() {
                PluginInstallState::Error
            } else if low_power_paused {
                PluginInstallState::Paused
            } else if running_workers > 0 {
                PluginInstallState::Running
            } else if !installed {
                PluginInstallState::MissingDependency
            } else if enabled {
                PluginInstallState::Ready
            } else {
                PluginInstallState::Installed
            };

            if enabled {
                selected.push(spec.id.to_string());
                enabled_list.push(spec.id.to_string());
            } else {
                disabled_list.push(spec.id.to_string());
            }

            components.insert(
                spec.id.to_string(),
                PluginState {
                    id: spec.id.to_string(),
                    group: spec.group.to_string(),
                    version: "builtin".to_string(),
                    builtin: true,
                    requires: spec.requires.iter().map(|s| s.to_string()).collect(),
                    provides: spec.provides.iter().map(|s| s.to_string()).collect(),
                    permissions: spec.permissions.iter().map(|s| s.to_string()).collect(),
                    enabled,
                    selected: enabled,
                    installed,
                    loaded,
                    running_workers,
                    low_power_paused,
                    restart_required,
                    last_error,
                    effective_state: effective_state.to_string(),
                    state: effective_state.to_string(),
                    install_state: install_state.as_str().to_string(),
                    contract_version: CONTRACT_VERSION.to_string(),
                    lifecycle: PluginLifecycle {
                        can_enable: !enabled,
                        can_disable: enabled,
                        can_uninstall: !uninstalled,
                        can_update: true,
                        uninstall_scope: spec.uninstall_scope.to_string(),
                        update_scope: spec.update_scope.to_string(),
                        asset_bytes,
                        version: self.version.clone(),
                    },
                },
            );
        }

        let lp = self.low_power_status_locked(inner);
        PluginsReport {
            low_power: lp.low_power,
            components,
            selected,
            enabled: enabled_list,
            disabled: disabled_list,
            background_tasks: lp.background_tasks,
            paused_tasks: lp.paused_tasks,
        }
    }
}

impl Drop for PluginManager {
    fn drop(&mut self) {
        self.stop_all_workers();
    }
}

#[derive(Debug, Clone)]
pub enum PluginActionError {
    NotFound(String),
    Invalid(String),
    Store(String),
}

impl std::fmt::Display for PluginActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PluginActionError::NotFound(id) => write!(f, "unknown plugin: {id}"),
            PluginActionError::Invalid(msg) => write!(f, "invalid input: {msg}"),
            PluginActionError::Store(e) => write!(f, "store error: {e}"),
        }
    }
}

impl From<StoreError> for PluginActionError {
    fn from(value: StoreError) -> Self {
        PluginActionError::Store(value.to_string())
    }
}

/// Verify `not_installed` invariants: zero workers, zero asset bytes,
/// not loaded, and zero active permission requests.
pub fn verify_not_installed_invariants(
    state: &PluginState,
    active_permission_requests: usize,
) -> Result<(), Vec<String>> {
    if state.install_state != PluginInstallState::NotInstalled.as_str() {
        return Ok(());
    }
    let mut violations = Vec::new();
    if state.running_workers != 0 {
        violations.push(format!(
            "running_workers must be 0, got {}",
            state.running_workers
        ));
    }
    if state.lifecycle.asset_bytes != 0 {
        violations.push(format!(
            "asset_bytes must be 0, got {}",
            state.lifecycle.asset_bytes
        ));
    }
    if state.loaded {
        violations.push("loaded must be false".to_string());
    }
    if active_permission_requests != 0 {
        violations.push(format!(
            "active_permission_requests must be 0, got {active_permission_requests}"
        ));
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

fn find_spec(plugin_id: &str) -> Result<&'static PluginSpec, PluginActionError> {
    SPECS
        .iter()
        .find(|s| s.id == plugin_id)
        .ok_or_else(|| PluginActionError::NotFound(plugin_id.to_string()))
}

fn preserves_list() -> Vec<String> {
    vec![
        "memories".to_string(),
        "segments".to_string(),
        "recordings".to_string(),
        "database".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn temp_store(label: &str) -> Arc<Store> {
        let dir = std::env::temp_dir().join(format!(
            "memophin-core-plugins-test-{}-{}-{}",
            label,
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        Arc::new(Store::open(&dir, false).unwrap())
    }

    #[test]
    fn unbound_semantic_threshold_persists_without_activating_a_provider() {
        let store = temp_store("threshold");
        let dir = store.db_path.parent().unwrap().to_path_buf();
        let mgr = PluginManager::new(store.clone(), "0.1.0", false);
        mgr.disable("semantic").unwrap();
        for bad in [json!(1.2), json!("0.65"), json!(null)] {
            assert!(mgr.set_plugin_config("semantic", json!({"min_score":bad})).is_err());
        }
        mgr.set_plugin_config("semantic", json!({"min_score":0.65})).unwrap();
        assert!(!mgr.semantic().is_enabled());
        drop(mgr);
        drop(store);
        let reopened = Arc::new(Store::open(&dir, false).unwrap());
        let mgr = PluginManager::new(reopened.clone(), "0.1.0", false);
        assert_eq!(load_embedding_config(&reopened).unwrap().min_score, 0.65);
        assert!(!mgr.is_enabled("semantic"));
        assert!(!mgr.activate_downloaded_semantic().unwrap());
        assert!(!mgr.semantic().is_enabled());
        mgr.enable("semantic").unwrap();
        assert_eq!(mgr.semantic().min_score(), 0.65);
        drop(mgr);
        drop(reopened);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn recording_inputs_default_on_and_respect_saved_opt_out() {
        let store = temp_store("recording-inputs");
        let dir = store.db_path.parent().unwrap().to_path_buf();
        let mgr = PluginManager::new(store, "0.1.0", false);
        assert!(!mgr.is_enabled("mic"));
        for id in ["devices", "capture_http"] {
            assert!(mgr.is_enabled(id));
            mgr.disable(id).unwrap();
        }
        drop(mgr);
        let reopened = Arc::new(Store::open(&dir, false).unwrap());
        let mgr = PluginManager::new(reopened, "0.1.0", false);
        for id in ["devices", "capture_http", "mic"] {
            assert!(!mgr.is_enabled(id));
        }
        drop(mgr);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn first_mic_start_enables_recognition_but_never_overrides_opt_out() {
        let store = temp_store("required-plugins");
        let mgr = PluginManager::new(Arc::clone(&store), "0.1.0", false);
        assert!(SPEECH.iter().all(|id| !mgr.is_enabled(id)));
        mgr.enable("mic").unwrap();
        assert!(SPEECH.iter().all(|id| mgr.is_enabled(id)));
        mgr.disable("transcription").unwrap();
        for target in ["mic", "devices", "capture_http"] {
            mgr.disable(target).unwrap();
            let report = mgr.enable(target).unwrap().plugins;
            assert!(report.components[target].enabled);
            assert!(SPEECH.iter().all(|id| !mgr.is_enabled(id)));
        }
        drop(mgr);
        let restarted = PluginManager::new(store, "0.1.0", false);
        assert!(!restarted.prepare_speech_recognition(true).unwrap());
        assert!(SPEECH.iter().all(|id| !restarted.is_enabled(id)));
        assert!(restarted.prepare_speech_recognition(false).unwrap());
        assert!(SPEECH.iter().all(|id| restarted.is_enabled(id)));
    }

    #[derive(Default)]
    struct TestVoice(std::sync::atomic::AtomicBool);

    impl VoiceprintProvider for TestVoice {
        fn name(&self) -> &str { "test" }
        fn is_available(&self) -> bool { true }
        fn is_loaded(&self) -> bool { self.0.load(std::sync::atomic::Ordering::SeqCst) }
        fn unload(&self) { self.0.store(false, std::sync::atomic::Ordering::SeqCst); }
        fn asset_bytes(&self) -> u64 { 0 }
        fn enroll_pcm(&self, _: &[u8]) -> Result<Vec<f32>, String> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![1.0])
        }
        fn identify_pcm(&self, _: &[u8], _: &[(String, Vec<f32>)]) -> Result<Option<(String, f32)>, String> {
            Ok(None)
        }
    }

    #[tokio::test]
    async fn recognition_is_lazy_and_releases_models_on_switch_pause_and_stop() {
        let mgr = PluginManager::new_with_providers(
            temp_store("speech-life"), "test", false,
            Arc::new(crate::asr::MockAsrProvider::new("hello")),
            Arc::new(SemanticEngine::new()), Arc::new(TestVoice::default()),
        );
        let asr = mgr.asr_provider();
        let voice = mgr.voiceprint();
        mgr.reconcile_workers();
        assert_eq!(mgr.report().components["transcription"].running_workers, 0);
        mgr.enable("transcription").unwrap();
        assert_eq!(mgr.report().components["transcription"].running_workers, 1);
        assert!(!mgr.is_enabled("mic"));
        assert!(!asr.is_loaded() && !voice.is_loaded());
        asr.load().unwrap();
        voice.enroll_pcm(&[]).unwrap();
        mgr.model_changed("voiceprint");
        assert!(asr.is_loaded() && !voice.is_loaded());
        voice.enroll_pcm(&[]).unwrap();
        mgr.model_changed("asr");
        assert!(!asr.is_loaded() && voice.is_loaded());
        asr.load().unwrap();
        let pause = mgr.wait_for_speech_pause();
        tokio::pin!(pause);
        tokio::select! {
            biased;
            _ = &mut pause => panic!("active recognition must retain its transfer"),
            _ = tokio::task::yield_now() => {}
        }
        mgr.set_low_power(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), pause).await.unwrap();
        assert!(!asr.is_loaded() && !voice.is_loaded());
        assert!(SPEECH.iter().all(|id| mgr.report().components[*id].low_power_paused));
        assert_eq!(mgr.report().components["transcription"].running_workers, 0);
        mgr.set_low_power(false).unwrap();
        assert_eq!(mgr.report().components["transcription"].running_workers, 1);
        asr.load().unwrap();
        voice.enroll_pcm(&[]).unwrap();
        mgr.disable("transcription").unwrap();
        assert!(!asr.is_loaded() && !voice.is_loaded());
        assert_eq!(mgr.report().components["transcription"].running_workers, 0);
    }

    #[tokio::test]
    async fn all_12_plugins_and_insights_worker_lifecycle() {
        let store = temp_store("lifecycle");
        let dir = store.db_path.parent().unwrap().to_path_buf();
        let mgr = PluginManager::new(Arc::clone(&store), "0.1.0", false);
        mgr.reconcile_workers();

        let report = mgr.report();
        assert_eq!(report.components.len(), 12);
        for id in BUILTIN_PLUGIN_IDS {
            assert!(report.components.contains_key(*id), "missing plugin {id}");
        }
        let ins = &report.components["insights"];
        assert!(!ins.enabled);
        assert_eq!(ins.running_workers, 0);
        assert!(!ins.low_power_paused);
        assert_eq!(ins.effective_state, "disabled");

        let lp = mgr.set_low_power(true).unwrap();
        assert!(lp.low_power);
        assert!(lp.background_tasks.is_empty());
        assert!(!lp.paused_tasks.contains(&"proactive-insights".to_string()));
        assert_eq!(lp.paused_tasks.contains(&"memory-organize".to_string()), mgr.organizer.has_llm());
        let report2 = mgr.report();
        let ins2 = &report2.components["insights"];
        assert!(!ins2.enabled);
        assert_eq!(ins2.running_workers, 0);
        assert!(!ins2.low_power_paused);
        assert_eq!(ins2.effective_state, "disabled");

        // Restart recovery: new manager reads persisted state from app_kv
        drop(mgr);
        let mgr_restarted = PluginManager::new(Arc::clone(&store), "0.1.0", false);
        mgr_restarted.reconcile_workers();
        assert!(mgr_restarted.is_low_power());
        assert!(!mgr_restarted.report().components["insights"].low_power_paused);

        let lp_off = mgr_restarted.set_low_power(false).unwrap();
        assert!(!lp_off.low_power);
        assert_eq!(mgr_restarted.report().components["insights"].running_workers, 0);

        let en = mgr_restarted.enable("insights").unwrap();
        assert!(en.plugin.enabled);
        assert_eq!(en.plugin.effective_state, "missing_dependency");

        let res = mgr_restarted.disable("insights").unwrap();
        assert!(!res.plugin.enabled);
        assert_eq!(res.plugin.running_workers, 0);
        assert!(!res.plugin.low_power_paused);
        assert_eq!(res.plugin.effective_state, "disabled");

        // Uninstall dry_run preserves state, real uninstall preserves memories
        store
            .insert_memory("s", "system", "summary", "keep me", None, Utc::now())
            .unwrap();
        mgr_restarted.enable("transcription").unwrap();
        let dry = mgr_restarted.uninstall("transcription", true).unwrap();
        assert!(dry.dry_run);
        assert!(dry.preserves.contains(&"memories".to_string()));
        assert!(mgr_restarted.is_enabled("transcription"));
        let real = mgr_restarted.uninstall("transcription", false).unwrap();
        assert!(!real.dry_run);
        assert!(!mgr_restarted.is_enabled("transcription"));
        assert_eq!(store.counts().unwrap().memories, 1);
        assert_eq!(
            real.plugin.install_state,
            PluginInstallState::NotInstalled.as_str()
        );
        assert_eq!(verify_not_installed_invariants(&real.plugin, 0), Ok(()));

        mgr_restarted.stop_all_workers();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn install_state_mapping_and_not_installed_invariants() {
        let store = temp_store("install-state");
        let dir = store.db_path.parent().unwrap().to_path_buf();
        let mgr = PluginManager::new(Arc::clone(&store), "0.1.0", false);
        mgr.reconcile_workers();

        for manifest in mgr.manifests() {
            assert_eq!(manifest.contract_version, CONTRACT_VERSION);
        }

        let report = mgr.report();
        assert_eq!(report.components["insights"].install_state, "missing_dependency");
        assert!(!report.components["insights"].enabled);
        assert_eq!(report.components["insights"].effective_state, "disabled");
        assert_eq!(report.components["insights"].contract_version, CONTRACT_VERSION);
        assert_eq!(
            report.components["transcription"].install_state,
            "missing_dependency"
        );
        assert!(report.components["transcription"].requires.is_empty());
        assert_eq!(report.components["capture_http"].provides, vec!["audio.ingest.http"]);
        assert_eq!(report.components["devices"].install_state, "ready");

        let mcp_toggle = mgr.disable("mcp_http").unwrap();
        assert!(!mcp_toggle.restart_required);
        let mcp_on = mgr.enable("mcp_http").unwrap();
        assert!(!mcp_on.restart_required);

        let lp = mgr.set_low_power(true).unwrap();
        assert!(lp.low_power);
        assert_eq!(mgr.report().components["insights"].install_state, "missing_dependency");

        let uninstalled = mgr.uninstall("insights", false).unwrap();
        assert_eq!(uninstalled.plugin.install_state, "not_installed");
        assert_eq!(
            verify_not_installed_invariants(&uninstalled.plugin, 0),
            Ok(())
        );

        let mut broken = uninstalled.plugin.clone();
        broken.running_workers = 1;
        broken.lifecycle.asset_bytes = 512;
        broken.loaded = true;
        let errs = verify_not_installed_invariants(&broken, 2).unwrap_err();
        assert_eq!(errs.len(), 4);

        mgr.stop_all_workers();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn explicitly_disabled_or_uninstalled_distinguishes_defaults() {
        let store = temp_store("explicit-opt-out");
        let dir = store.db_path.parent().unwrap().to_path_buf();
        let mgr = PluginManager::new(Arc::clone(&store), "0.1.0", false);

        // Fresh default DB: voiceprint defaults to disabled, which is NOT an explicit opt-out.
        assert!(!mgr.is_enabled("voiceprint"));
        assert!(!mgr.is_explicitly_disabled_or_uninstalled("voiceprint"));
        assert!(!mgr.is_enabled("transcription"));
        assert!(!mgr.is_explicitly_disabled_or_uninstalled("transcription"));

        mgr.disable("voiceprint").unwrap();
        assert!(mgr.is_explicitly_disabled_or_uninstalled("voiceprint"));
        mgr.disable("transcription").unwrap();
        assert!(mgr.is_explicitly_disabled_or_uninstalled("transcription"));

        mgr.enable("voiceprint").unwrap();
        assert!(!mgr.is_explicitly_disabled_or_uninstalled("voiceprint"));
        mgr.enable("transcription").unwrap();
        assert!(!mgr.is_explicitly_disabled_or_uninstalled("transcription"));

        mgr.uninstall("voiceprint", false).unwrap();
        assert!(mgr.is_explicitly_disabled_or_uninstalled("voiceprint"));
        mgr.enable("voiceprint").unwrap();
        assert!(!mgr.is_explicitly_disabled_or_uninstalled("voiceprint"));

        mgr.stop_all_workers();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
