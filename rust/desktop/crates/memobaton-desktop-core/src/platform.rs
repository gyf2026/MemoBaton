//! Cross-platform host adapter traits and safe test/fallback implementations.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("secret store error: {0}")]
    SecretStore(String),
    #[error("autostart error: {0}")]
    Autostart(String),
    #[error("tray error: {0}")]
    Tray(String),
    #[error("permission error: {0}")]
    Permission(String),
    #[error("device monitor error: {0}")]
    DeviceMonitor(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MicPermission {
    Granted,
    Denied,
    NotDetermined,
    Restricted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum DeviceEvent {
    MicChanged { device_name: Option<String> },
    MicDisconnected { device_name: String },
    SystemSleeping,
    SystemResumed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuState {
    pub local_server_running: bool,
    pub recording_active: bool,
    pub recording_paused: bool,
    pub voice_active: bool,
    pub autostart: bool,
    pub pending_uploads: usize,
    pub total_uploads: usize,
    pub paused_reason: Option<String>,
    pub target_summary: String,
    pub tooltip: String,
}

/// Secure OS credential store (macOS Keychain / Windows Credential Manager / test store).
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, PlatformError>;
    fn set(&self, key: &str, secret: &str) -> Result<(), PlatformError>;
    fn delete(&self, key: &str) -> Result<(), PlatformError>;
}

/// Launch-at-login adapter (macOS LaunchAgent plist / Windows HKCU Run registry).
pub trait AutostartAdapter: Send + Sync {
    fn is_enabled(&self) -> Result<bool, PlatformError>;
    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayAction {
    ToggleRecording,
    PauseResume,
    VoiceSample,
    Microphone,
    PairRemote,
    LastRemote,
    Autostart,
    Connection,
    ManageQueue,

    SwitchToLocal,
    SwitchToRemote,
    OpenWeb,
    ShowPanel,
    FlushQueue,
    Quit,
}

/// Native menu bar / system tray adapter.
pub trait TrayAdapter: Send + Sync {
    fn update(&self, state: &TrayMenuState) -> Result<(), PlatformError>;
    /// Drain any pending user menu actions triggered from the native OS tray.
    fn poll_actions(&self) -> Vec<TrayAction> {
        Vec::new()
    }
    /// Pump native OS UI/tray events on the calling thread (if required by the OS).
    fn pump_events(&self) {}
    /// Tear down any native OS tray icon cleanly before exit.
    fn shutdown(&self) {}
}

/// OS microphone change & sleep/wake event monitor.
pub trait DeviceMonitor: Send + Sync {
    fn current_default_mic(&self) -> Result<Option<String>, PlatformError>;
    fn poll_events(&self) -> Result<Vec<DeviceEvent>, PlatformError>;
}

/// OS microphone permission probe & prompt adapter.
pub trait PermissionsAdapter: Send + Sync {
    fn microphone_status(&self) -> Result<MicPermission, PlatformError>;
    fn request_microphone(&self) -> Result<MicPermission, PlatformError>;
}

/// In-memory secret store for tests (never writes secrets to disk).
#[derive(Debug, Default, Clone)]
pub struct InMemorySecretStore {
    inner: Arc<Mutex<HashMap<String, String>>>,
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, PlatformError> {
        Ok(self.inner.lock().unwrap().get(key).cloned())
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), PlatformError> {
        self.inner
            .lock()
            .unwrap()
            .insert(key.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), PlatformError> {
        self.inner.lock().unwrap().remove(key);
        Ok(())
    }
}

/// File-backed `0o600` secret store fallback for headless tests or environments without OS keyring.
#[derive(Debug, Clone)]
pub struct FileSecretStore {
    dir: PathBuf,
}

impl FileSecretStore {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }

    fn path_for(&self, key: &str) -> Result<PathBuf, PlatformError> {
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
        {
            return Err(PlatformError::SecretStore("invalid secret key".into()));
        }
        let safe = key.replace(':', "_");
        Ok(self.dir.join(format!("{safe}.secret")))
    }
}

impl SecretStore for FileSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>, PlatformError> {
        let p = self.path_for(key)?;
        match std::fs::read_to_string(&p) {
            Ok(s) => Ok(Some(s.trim_end_matches('\n').to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PlatformError::Io(e)),
        }
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), PlatformError> {
        std::fs::create_dir_all(&self.dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        }
        let p = self.path_for(key)?;
        let tmp = p.with_extension("secret.tmp");
        std::fs::write(&tmp, secret.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &p)?;
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), PlatformError> {
        let p = self.path_for(key)?;
        match std::fs::remove_file(&p) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(PlatformError::Io(e)),
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct InMemoryAutostart {
    enabled: Arc<Mutex<bool>>,
}

impl AutostartAdapter for InMemoryAutostart {
    fn is_enabled(&self) -> Result<bool, PlatformError> {
        Ok(*self.enabled.lock().unwrap())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError> {
        *self.enabled.lock().unwrap() = enabled;
        Ok(())
    }
}

#[derive(Debug, Default, Clone)]
pub struct InMemoryTray {
    last: Arc<Mutex<Option<TrayMenuState>>>,
}

impl InMemoryTray {
    pub fn last_state(&self) -> Option<TrayMenuState> {
        self.last.lock().unwrap().clone()
    }
}

impl TrayAdapter for InMemoryTray {
    fn update(&self, state: &TrayMenuState) -> Result<(), PlatformError> {
        *self.last.lock().unwrap() = Some(state.clone());
        Ok(())
    }
}

#[derive(Debug, Default, Clone)]
pub struct InMemoryDeviceMonitor {
    current_mic: Arc<Mutex<Option<String>>>,
    events: Arc<Mutex<Vec<DeviceEvent>>>,
}

impl InMemoryDeviceMonitor {
    pub fn push_event(&self, event: DeviceEvent) {
        if let DeviceEvent::MicChanged { device_name } = &event {
            *self.current_mic.lock().unwrap() = device_name.clone();
        }
        self.events.lock().unwrap().push(event);
    }
}

impl DeviceMonitor for InMemoryDeviceMonitor {
    fn current_default_mic(&self) -> Result<Option<String>, PlatformError> {
        Ok(self.current_mic.lock().unwrap().clone())
    }

    fn poll_events(&self) -> Result<Vec<DeviceEvent>, PlatformError> {
        let mut guard = self.events.lock().unwrap();
        Ok(std::mem::take(&mut *guard))
    }
}

#[derive(Debug, Clone)]
pub struct InMemoryPermissions {
    status: Arc<Mutex<MicPermission>>,
}

impl Default for InMemoryPermissions {
    fn default() -> Self {
        Self {
            status: Arc::new(Mutex::new(MicPermission::Granted)),
        }
    }
}

impl InMemoryPermissions {
    pub fn with_status(status: MicPermission) -> Self {
        Self {
            status: Arc::new(Mutex::new(status)),
        }
    }
}

impl PermissionsAdapter for InMemoryPermissions {
    fn microphone_status(&self) -> Result<MicPermission, PlatformError> {
        Ok(*self.status.lock().unwrap())
    }

    fn request_microphone(&self) -> Result<MicPermission, PlatformError> {
        Ok(*self.status.lock().unwrap())
    }
}
