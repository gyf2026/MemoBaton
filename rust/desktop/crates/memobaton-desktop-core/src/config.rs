//! Configuration, URL validation, target binding, and secret-safe status views.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("invalid server URL: {0}")]
    InvalidUrl(String),
    #[error("invalid device name: {0}")]
    InvalidDeviceName(String),
    #[error("config I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("config JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetMode {
    Local,
    Remote,
}

/// High-level operating mode combining local server & microphone toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopMode {
    /// Local Memo Core server running, microphone stopped.
    LocalServerOnly,
    /// Local Memo Core server stopped, microphone capturing to an authorized remote server.
    RemoteRecordingOnly,
    /// Local Memo Core server running AND microphone capturing (to local or chosen remote).
    LocalServerAndRecording,
    /// Local Memo Core server stopped AND microphone stopped (browse/connect remote UI only).
    BrowseOnly,
}

/// Active target server binding (never contains raw secret tokens!).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetBinding {
    pub mode: TargetMode,
    /// Canonical origin URL, e.g. `http://127.0.0.1:18781` or `https://mem.example.com`.
    pub server_url: String,
    /// Server-verified `instance_id` discovered from `GET /api/instance`.
    pub instance_id: String,
    /// Safe SHA-256 prefix fingerprint of the recording credential (never the token itself).
    pub credential_fingerprint: String,
    /// Logical device/source name.
    pub device_name: String,
    /// Reference key in `SecretStore` for the recording bearer token.
    pub recording_secret_ref: String,
    /// Optional reference key in `SecretStore` for the local console/owner token.
    pub console_secret_ref: Option<String>,
    /// Whether this target represents the managed local server on this machine.
    pub managed_local: bool,
    /// Human-friendly name reported by the remote hub (`hub_name`), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_name: Option<String>,
}

impl TargetBinding {
    pub fn credential_is_paired(&self) -> bool {
        !self.credential_fingerprint.is_empty() && !self.recording_secret_ref.is_empty()
    }
}

/// Secret-safe status view safe to print to logs, CLI, or tray tooltips.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetStatus {
    pub mode: TargetMode,
    pub server_url: String,
    pub instance_id: String,
    pub credential_fingerprint: String,
    pub device_name: String,
    pub paired: bool,
    pub managed_local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_name: Option<String>,
}

impl From<&TargetBinding> for TargetStatus {
    fn from(b: &TargetBinding) -> Self {
        Self {
            mode: b.mode,
            server_url: b.server_url.clone(),
            instance_id: b.instance_id.clone(),
            credential_fingerprint: b.credential_fingerprint.clone(),
            device_name: b.device_name.clone(),
            paired: b.credential_is_paired(),
            managed_local: b.managed_local,
            hub_name: b.hub_name.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingPolicy {
    pub chunk_seconds: u32,
    pub max_queue_bytes: u64,
    pub auto_upload: bool,
    pub preferred_mic_device: Option<String>,
}

impl Default for RecordingPolicy {
    fn default() -> Self {
        Self {
            chunk_seconds: 30,
            max_queue_bytes: 60 * 60 * 32_000, // 1 hour PCM16 mono 16kHz (~115 MiB)
            auto_upload: true,
            preferred_mic_device: None,
        }
    }
}

fn default_setup_completed() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopConfig {
    pub format: u32,
    pub local_server_enabled: bool,
    #[serde(default)]
    pub local_server_lan_enabled: bool,
    #[serde(default = "default_setup_completed")]
    pub setup_completed: bool,
    pub local_server_port: u16,
    pub local_data_dir: PathBuf,
    pub recording_enabled: bool,
    pub autostart_enabled: bool,
    pub active_target: Option<TargetBinding>,
    #[serde(default)]
    pub last_remote: Option<TargetBinding>,
    #[serde(default)]
    pub saved_remotes: Vec<TargetBinding>,
    pub recording: RecordingPolicy,
}

impl DesktopConfig {
    pub fn new(base_dir: PathBuf, local_server_port: u16) -> Self {
        Self {
            format: 1,
            local_server_enabled: true,
            local_server_lan_enabled: false,
            setup_completed: false,
            local_server_port,
            local_data_dir: base_dir.join("server-data"),
            recording_enabled: false,
            autostart_enabled: false,
            active_target: None,
            last_remote: None,
            saved_remotes: Vec::new(),
            recording: RecordingPolicy::default(),
        }
    }

    pub fn all_saved_remotes(&self) -> Vec<TargetBinding> {
        let mut out: Vec<TargetBinding> = Vec::new();
        let mut push_unique = |t: &TargetBinding| {
            if t.managed_local {
                return;
            }
            if !out
                .iter()
                .any(|x| x.instance_id == t.instance_id && x.server_url == t.server_url)
            {
                out.push(t.clone());
            }
        };
        for r in &self.saved_remotes {
            push_unique(r);
        }
        if let Some(ref r) = self.last_remote {
            push_unique(r);
        }
        if let Some(ref a) = self.active_target {
            push_unique(a);
        }
        out
    }

    pub fn upsert_saved_remote(&mut self, target: TargetBinding) {
        if target.managed_local {
            return;
        }
        if let Some(existing) = self
            .saved_remotes
            .iter_mut()
            .find(|x| x.instance_id == target.instance_id && x.server_url == target.server_url)
        {
            *existing = target.clone();
        } else {
            self.saved_remotes.push(target.clone());
        }
        self.last_remote = Some(target);
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn mode(&self) -> DesktopMode {
        match (self.local_server_enabled, self.recording_enabled) {
            (true, false) => DesktopMode::LocalServerOnly,
            (false, true) => DesktopMode::RemoteRecordingOnly,
            (true, true) => DesktopMode::LocalServerAndRecording,
            (false, false) => DesktopMode::BrowseOnly,
        }
    }
}

/// Compute a non-reversible fingerprint (`sha256:<first 16 hex>`) for binding queues to credentials.
pub fn credential_fingerprint(secret: &str) -> String {
    if secret.is_empty() {
        return "none".to_string();
    }
    let digest = Sha256::digest(secret.as_bytes());
    format!("sha256:{}", hex::encode(&digest[..8]))
}

pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h == "127.0.0.1" || h == "::1" {
        return true;
    }
    if let Ok(IpAddr::V4(v4)) = h.parse::<IpAddr>() {
        return v4.is_loopback();
    }
    if let Ok(IpAddr::V6(v6)) = h.parse::<IpAddr>() {
        return v6.is_loopback();
    }
    false
}

fn invalid_destination(host: &str) -> bool {
    let host = host.trim_end_matches('.').trim_matches(['[', ']']);
    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(ip) => ip.is_unspecified() || ip.is_multicast() || ip == IpAddr::V4(std::net::Ipv4Addr::BROADCAST),
        Err(_) => host.is_empty() || host.contains('*'),
    }
}

pub fn is_private_lan_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h.ends_with(".local") {
        return true;
    }
    match h.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let [a, b, _, _] = v4.octets();
            a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 169 && b == 254)
        }
        _ => false,
    }
}

pub fn is_loopback_url(raw: &str) -> bool {
    Url::parse(raw)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(is_loopback_host))
}

/// Build a `reqwest::ClientBuilder` that disables system proxies ONLY for loopback URLs.
/// Remote URLs continue to respect the user's system/environment proxy settings.
pub fn http_client_builder_for_url(raw_url: &str) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if is_loopback_url(raw_url) {
        builder.no_proxy()
    } else {
        builder
    }
}

/// Validate a target server URL strictly:
/// - `http:` allowed ONLY for loopback or private LAN hosts (no plaintext credentials over public internet).
/// - `https:` allowed for any valid host.
/// - No username, password, query, or fragment allowed.
pub fn validate_server_url(raw: &str, mode: TargetMode) -> Result<String, ConfigError> {
    let url = Url::parse(raw.trim()).map_err(|e| ConfigError::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ConfigError::InvalidUrl(
            "only http and https schemes are allowed".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::InvalidUrl(
            "credentials in URL are not allowed".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ConfigError::InvalidUrl(
            "query and fragment are not allowed in server URL".into(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| ConfigError::InvalidUrl("missing host".into()))?;
    if invalid_destination(host) || url.port() == Some(0) {
        return Err(ConfigError::InvalidUrl("invalid server destination".into()));
    }
    let loopback = is_loopback_host(host);
    if mode == TargetMode::Local && !loopback {
        return Err(ConfigError::InvalidUrl(
            "local mode only accepts loopback addresses".into(),
        ));
    }
    if url.scheme() == "http" && !loopback && !is_private_lan_host(host) {
        return Err(ConfigError::InvalidUrl(
            "public server URLs must use https".into(),
        ));
    }
    Ok(url.origin().ascii_serialization())
}

pub fn normalize_server_origin(raw: &str) -> Result<String, ConfigError> {
    let url = Url::parse(raw.trim()).map_err(|e| ConfigError::InvalidUrl(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ConfigError::InvalidUrl("unsupported scheme".into()));
    }
    Ok(url.origin().ascii_serialization())
}

pub fn validate_device_name(raw: &str) -> Result<String, ConfigError> {
    let name = raw.trim();
    if name.is_empty() || name.len() > 40 {
        return Err(ConfigError::InvalidDeviceName(
            "device name must be 1..=40 ASCII characters".into(),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(ConfigError::InvalidDeviceName(
            "device name may only contain A-Z, a-z, 0-9, _, ., -".into(),
        ));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(url: &str, instance: &str, fp: &str, name: &str) -> TargetBinding {
        TargetBinding {
            mode: TargetMode::Remote,
            server_url: url.into(),
            instance_id: instance.into(),
            credential_fingerprint: fp.into(),
            device_name: name.into(),
            recording_secret_ref: format!("remote:{fp}:recording"),
            console_secret_ref: None,
            managed_local: false,
            hub_name: None,
        }
    }

    #[test]
    fn saved_remotes_round_trip_dedup_and_backcompat() {
        let mut cfg = DesktopConfig::new(PathBuf::from("/tmp/mb"), 8766);
        let r1 = remote("https://a.example", "inst-1", "sha256:1111", "hub-a");
        let r2 = remote("https://b.example", "inst-2", "sha256:2222", "hub-b");
        let r1_new = remote("https://a.example", "inst-1", "sha256:3333", "hub-a2");
        cfg.upsert_saved_remote(r1.clone());
        cfg.upsert_saved_remote(r2.clone());
        cfg.upsert_saved_remote(r1_new.clone());

        let all = cfg.all_saved_remotes();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].credential_fingerprint, "sha256:3333");
        assert_eq!(all[1].instance_id, "inst-2");
        assert_eq!(cfg.last_remote.as_ref(), Some(&r1_new));

        // Config without saved_remotes deserializes and includes last_remote.
        let legacy = serde_json::json!({
            "format": 1,
            "local_server_enabled": false,
            "local_server_port": 8766,
            "local_data_dir": "/tmp/mb/server-data",
            "recording_enabled": false,
            "autostart_enabled": false,
            "active_target": r1,
            "last_remote": r2,
            "recording": {
                "chunk_seconds": 30,
                "max_queue_bytes": 1024,
                "auto_upload": true,
                "preferred_mic_device": null
            }
        });
        let loaded: DesktopConfig = serde_json::from_value(legacy).unwrap();
        assert!(!loaded.local_server_lan_enabled);
        let remotes = loaded.all_saved_remotes();
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].instance_id, "inst-2");
        assert_eq!(remotes[1].instance_id, "inst-1");

        let lan_cfg = crate::server::LocalServerConfig {
            binary_path: PathBuf::from("memobaton-server"),
            data_dir: PathBuf::from("/tmp/mb"),
            host: "0.0.0.0".into(),
            port: 8766,
            require_token: true,
            web_dir: None,
            desktop_control_url: None,
            desktop_control_token_file: None,
        };
        assert_eq!(lan_cfg.url(), "http://127.0.0.1:8766");
    }

    #[test]
    fn setup_completed_lifecycle_defaults_and_persists() {
        // Fresh installs start uncompleted.
        let mut fresh = DesktopConfig::new(PathBuf::from("/tmp/mb-fresh"), 8766);
        assert!(!fresh.setup_completed);

        // Existing upgraded desktop.json without setup_completed defaults to true.
        let legacy = serde_json::json!({
            "format": 1,
            "local_server_enabled": true,
            "local_server_port": 8766,
            "local_data_dir": "/tmp/mb-old/server-data",
            "recording_enabled": false,
            "autostart_enabled": false,
            "active_target": null,
            "recording": {
                "chunk_seconds": 30,
                "max_queue_bytes": 1024,
                "auto_upload": true,
                "preferred_mic_device": null
            }
        });
        let upgraded: DesktopConfig = serde_json::from_value(legacy).unwrap();
        assert!(upgraded.setup_completed);

        // Remote-only selection persists across save/load.
        let r = remote("https://hub.example", "inst-r", "sha256:abcd", "hub-r");
        fresh.setup_completed = true;
        fresh.local_server_enabled = false;
        fresh.active_target = Some(r.clone());
        fresh.upsert_saved_remote(r);
        let dir = std::env::temp_dir().join(format!("memobaton-cfg-test-{}", std::process::id()));
        let path = dir.join("desktop.json");
        fresh.save(&path).unwrap();
        let reloaded = DesktopConfig::load(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(reloaded.setup_completed);
        assert!(!reloaded.local_server_enabled);
        assert_eq!(reloaded.active_target.as_ref().map(|t| t.instance_id.as_str()), Some("inst-r"));
    }
}
