//! Host capability report for Memo Core.

use crate::plugin_contract::{DistributionKind, HostMatchProfile};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::env;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostFeatures {
    pub microphone: bool,
    pub background_service: bool,
    pub network_listener: bool,
    pub native_audio: bool,
    pub subprocess_python: bool,
}

fn default_supported_distributions() -> Vec<DistributionKind> {
    vec![DistributionKind::Builtin, DistributionKind::HostPackage]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub kind: String,
    pub platform: String,
    pub architecture: String,
    pub runtime: String,
    pub runtime_version: String,
    pub features: HostFeatures,
    pub providers: BTreeMap<String, Value>,
    pub executables: BTreeMap<String, bool>,
    #[serde(default)]
    pub accelerators: Vec<String>,
    #[serde(default = "default_supported_distributions")]
    pub supported_distributions: Vec<DistributionKind>,
}

impl HostCapabilities {
    /// Convert this host capability report into a contract matching profile.
    pub fn to_match_profile(&self) -> HostMatchProfile {
        let mut features = BTreeMap::new();
        features.insert("microphone".to_string(), self.features.microphone);
        features.insert(
            "background_service".to_string(),
            self.features.background_service,
        );
        features.insert(
            "network_listener".to_string(),
            self.features.network_listener,
        );
        features.insert("native_audio".to_string(), self.features.native_audio);
        features.insert(
            "subprocess_python".to_string(),
            self.features.subprocess_python,
        );

        HostMatchProfile {
            execution_host_id: format!("{}-{}-{}", self.runtime, self.platform, self.architecture),
            platform: self.platform.clone(),
            architecture: self.architecture.clone(),
            runtime: self.runtime.clone(),
            features,
            accelerators: self.accelerators.clone(),
            available_ram_mb: None,
            permissions_state: BTreeMap::new(),
            supported_distributions: self.supported_distributions.clone(),
        }
    }
}

pub fn host_kind() -> String {
    if cfg!(target_os = "android")
        || env::var_os("ANDROID_ARGUMENT").is_some()
        || env::var_os("ANDROID_ROOT").is_some()
    {
        return "android".to_string();
    }
    if cfg!(target_os = "macos") {
        return "macos".to_string();
    }
    if cfg!(target_os = "windows") {
        return "windows".to_string();
    }
    if crate::env_var_os_compat("MEMOBATON_IN_CONTAINER", "MEMOPHIN_IN_CONTAINER").is_some()
        || Path::new("/.dockerenv").exists()
    {
        return "docker".to_string();
    }
    "linux".to_string()
}

pub fn host_architecture() -> String {
    match env::consts::ARCH {
        "aarch64" => "arm64".to_string(),
        "x86_64" => "x86_64".to_string(),
        other => other.to_lowercase(),
    }
}

fn find_executable(name: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return true;
            }
        }
    }
    false
}

/// Build the JSON-compatible host capability report for Memo Core.
pub fn build_host_capabilities() -> HostCapabilities {
    build_host_capabilities_with_asr(
        crate::sherpa::find_sherpa_library().is_some()
            && crate::sherpa::discover_asr_model(None, None).is_some(),
    )
}

/// Build host capabilities with an explicit local Sherpa-ONNX availability flag.
pub fn build_host_capabilities_with_asr(sherpa_available: bool) -> HostCapabilities {
    let kind = host_kind();
    let background_service = matches!(kind.as_str(), "linux" | "docker" | "macos" | "windows");

    let mut providers = BTreeMap::new();
    providers.insert(
        "audio.input".to_string(),
        json!({
            "available": false,
            "managed_by": "rust_runtime"
        }),
    );
    providers.insert(
        "asr.local_sherpa".to_string(),
        json!({
            "available": sherpa_available,
            "managed_by": "rust_runtime",
            "supports_catalog": true,
            "show_hardware_metrics": true
        }),
    );
    providers.insert(
        "asr.remote".to_string(),
        json!({
            "available": true,
            "managed_by": "remote_api"
        }),
    );
    providers.insert(
        "speaker.sherpa".to_string(),
        json!({
            "available": crate::voiceprint_ffi::SherpaFfiVoiceprintProvider::new(None).is_available_now(),
            "managed_by": "rust_runtime",
            "supports_catalog": true
        }),
    );
    providers.insert(
        "embedding.native_onnx".to_string(),
        json!({
            "available": false,
            "managed_by": "rust_runtime"
        }),
    );
    providers.insert(
        "tts.sherpa".to_string(),
        json!({
            "available": false,
            "managed_by": "rust_runtime",
            "supports_catalog": true
        }),
    );

    let mut executables = BTreeMap::new();
    executables.insert("ffmpeg".to_string(), find_executable("ffmpeg"));

    HostCapabilities {
        kind: kind.clone(),
        platform: kind,
        architecture: host_architecture(),
        runtime: "rust".to_string(),
        runtime_version: env!("CARGO_PKG_VERSION").to_string(),
        features: HostFeatures {
            microphone: false,
            background_service,
            network_listener: true,
            native_audio: false,
            subprocess_python: false,
        },
        providers,
        executables,
        accelerators: Vec::new(),
        supported_distributions: default_supported_distributions(),
    }
}

pub fn host_capabilities_value(caps: &HostCapabilities) -> Value {
    let mut map = Map::new();
    map.insert("kind".to_string(), Value::String(caps.kind.clone()));
    map.insert("platform".to_string(), Value::String(caps.platform.clone()));
    map.insert(
        "architecture".to_string(),
        Value::String(caps.architecture.clone()),
    );
    map.insert("runtime".to_string(), Value::String(caps.runtime.clone()));
    map.insert(
        "runtime_version".to_string(),
        Value::String(caps.runtime_version.clone()),
    );
    map.insert(
        "features".to_string(),
        serde_json::to_value(&caps.features).unwrap_or(Value::Null),
    );
    map.insert(
        "providers".to_string(),
        serde_json::to_value(&caps.providers).unwrap_or(Value::Null),
    );
    map.insert(
        "executables".to_string(),
        serde_json::to_value(&caps.executables).unwrap_or(Value::Null),
    );
    map.insert(
        "accelerators".to_string(),
        serde_json::to_value(&caps.accelerators).unwrap_or(Value::Null),
    );
    map.insert(
        "supported_distributions".to_string(),
        serde_json::to_value(&caps.supported_distributions).unwrap_or(Value::Null),
    );
    Value::Object(map)
}
